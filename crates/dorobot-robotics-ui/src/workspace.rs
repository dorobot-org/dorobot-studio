mod assembly;
#[cfg(test)]
pub(crate) use assembly::format_sequence_receipt_line;
mod curation_ui;
mod scene_editor_ui;
mod sim_vr;
mod task_ui;

use crate::presets::ExampleProfile;
use crate::style;
use crate::viewport::RoboticsViewportWidgetRefExt;
mod training;
use dorobot_studio_core::api::{robotics::*, Backend, Intent};
use dorobot_studio_plugin::*;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

const WORKSPACE_REARM_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const WORKSPACE_REARM_WAIT_ZH: &str = "已向后端请求复位确认，等待确认后解除急停…";
const WORKSPACE_REARM_WAIT_EN: &str = "Rearm requested; waiting for backend confirmation…";
const WORKSPACE_REARM_TIMEOUT_ZH: &str = "等待后端复位确认超时，请确认设备状态后重试。";
const WORKSPACE_REARM_TIMEOUT_EN: &str =
    "Timed out waiting for backend rearm confirmation; verify robot state and retry.";

struct PendingWorkspaceRearm {
    epoch: u64,
    ticket: crate::HostRearmTicket,
    since: Instant,
    timed_out: bool,
    notice_epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lab {
    Training,
    Scene,
    Assembly,
}

pub(crate) fn localize_backend_notice(
    raw: &str,
    en: bool,
    dsim_live: bool,
    suppress_missing_task: bool,
) -> String {
    if dsim_live && raw.contains("Simulation worker unavailable") {
        return String::new();
    }
    if suppress_missing_task
        && (raw.contains("请选择已保存的任务版本") || raw.contains("Select a saved task version"))
    {
        return String::new();
    }
    if !en {
        if raw.contains("Simulation worker unavailable") {
            return "本地仿真进程未启动（已使用 DSIM 实时通道时可忽略）".to_owned();
        }
        if raw == "Studio simulation worker configured" {
            return "仿真工作进程已就绪".to_owned();
        }
        if raw == "Resource version saved" {
            return "资源版本已保存".to_owned();
        }
        if raw.starts_with("Studio robotics resource snapshot refreshed") {
            return "机器人资源快照已刷新".to_owned();
        }
        if raw == "Control request sent; waiting for runtime observation" {
            return "控制请求已发送，等待运行时观测".to_owned();
        }
        if raw == "Loading Studio robotics resources" {
            return "正在加载机器人资源…".to_owned();
        }
        if raw == "Studio robotics service stopped" {
            return "机器人业务服务已停止".to_owned();
        }
        if raw.contains("Kinematic sample scene prepared (no native physics)") {
            return "已加载运动学采样预览场景（未启动原生刚体物理 · physics_started=false）".to_owned();
        }
        if let Some(rest) = raw.strip_prefix("Version ") {
            if let Some(key) = rest.strip_suffix(" is immutable; create a new version") {
                return format!("版本 {key} 不可直接覆盖，请将版本号递增后派生新版本");
            }
        }
    }
    raw.to_owned()
}

pub(crate) fn localize_job_operation(op: JobOperation, en: bool) -> &'static str {
    match op {
        JobOperation::LoadScene => if en { "Load scene" } else { "加载场景" },
        JobOperation::LoadModel => if en { "Load model" } else { "加载模型" },
        JobOperation::UnloadModel => if en { "Unload model" } else { "卸载模型" },
        JobOperation::LoadSkill => if en { "Load skill" } else { "加载技能" },
        JobOperation::UnloadSkill => if en { "Unload skill" } else { "卸载技能" },
        JobOperation::Collect => if en { "Capture" } else { "数据采集" },
        JobOperation::ValidateDataset => if en { "Validate dataset" } else { "校验数据集" },
        JobOperation::CleanDataset => if en { "Clean dataset" } else { "清理数据集" },
        JobOperation::PublishDataset => if en { "Publish dataset" } else { "发布数据集" },
        JobOperation::TrainRl => if en { "RL training" } else { "强化学习训练" },
        JobOperation::TrainAct => if en { "Policy training" } else { "策略训练" },
        JobOperation::TestModel => if en { "Test model" } else { "测试模型" },
        JobOperation::RunModel => if en { "Run model" } else { "运行模型" },
        JobOperation::InvokeSkill => if en { "Invoke skill" } else { "调用技能" },
        JobOperation::TestAgent => if en { "Agent test" } else { "智能体测试" },
        JobOperation::ValidateAgent => if en { "Validate agent" } else { "校验智能体" },
        JobOperation::ValidateOrchestration => if en { "Validate sequence" } else { "校验编排" },
        JobOperation::RunOrchestration => if en { "Run sequence" } else { "执行编排" },
        JobOperation::NativeOperation => if en { "Native operation" } else { "原生操作" },
    }
}

pub(crate) fn localize_job_phase(phase: JobPhase, en: bool) -> &'static str {
    match phase {
        JobPhase::Queued => if en { "Queued" } else { "排队中" },
        JobPhase::Starting => if en { "Starting" } else { "启动中" },
        JobPhase::Running => if en { "Running" } else { "运行中" },
        JobPhase::Cancelling => if en { "Cancelling" } else { "取消中" },
        JobPhase::Completed => if en { "Completed" } else { "已完成" },
        JobPhase::Failed => if en { "Failed" } else { "已失败" },
        JobPhase::Cancelled => if en { "Cancelled" } else { "已取消" },
        JobPhase::Unavailable => if en { "Unavailable" } else { "不可用" },
    }
}

pub(crate) fn localize_training_phase(
    phase: &crate::closed_loop::TrainingJobPhase,
    en: bool,
) -> String {
    use crate::closed_loop::TrainingJobPhase;
    match phase {
        TrainingJobPhase::Idle => if en { "Idle".into() } else { "空闲".into() },
        TrainingJobPhase::Queued => if en { "Queued".into() } else { "排队中".into() },
        TrainingJobPhase::Preparing => if en { "Preparing".into() } else { "准备中".into() },
        TrainingJobPhase::Running { epoch, total_epochs, loss } => if en {
            format!("Running {epoch}/{total_epochs} (loss {loss:.4})")
        } else {
            format!("训练中 {epoch}/{total_epochs}（损失 {loss:.4}）")
        },
        TrainingJobPhase::Evaluating => if en { "Evaluating".into() } else { "评估中".into() },
        TrainingJobPhase::Succeeded { .. } => if en { "Succeeded".into() } else { "已完成".into() },
        TrainingJobPhase::Failed { reason } => if en {
            format!("Failed: {reason}")
        } else {
            format!("失败：{reason}")
        },
        TrainingJobPhase::Cancelled => if en { "Cancelled".into() } else { "已取消".into() },
    }
}
#[derive(Clone)]
pub(crate) struct ReturnRoute {
    lab: Lab,
    section: Section,
    selections: BTreeMap<Kind, ResourceRef>,
    local_return: Option<Section>,
}
struct EditorTransfer {
    lab: Lab,
    section: Section,
    selections: BTreeMap<Kind, ResourceRef>,
    return_route: Option<ReturnRoute>,
    local_return: Option<Section>,
}
thread_local! {static EDITOR_TRANSFER:RefCell<Option<EditorTransfer>>=const{RefCell::new(None)};}
/// Explicit robot-manager handoff. A task binds one scene and its single principal device.
pub fn select_robot_scene(lab: Lab, scene: ResourceRef, device: ResourceRef) {
    EDITOR_TRANSFER.with(|slot| {
        *slot.borrow_mut() = Some(EditorTransfer {
            lab,
            section: Section::Task,
            selections: BTreeMap::from([(Kind::Scene, scene), (Kind::Device, device)]),
            return_route: None,
            local_return: None,
        })
    });
}
/// Direct entry from Robot Manager cold-start CTA into Zero-CLI G1 Sim Capture.
pub fn open_training_capture() {
    EDITOR_TRANSFER.with(|slot| {
        *slot.borrow_mut() = Some(EditorTransfer {
            lab: Lab::Training,
            section: Section::Capture,
            selections: BTreeMap::new(),
            return_route: None,
            local_return: None,
        })
    });
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Section {
    Rl,
    Capture,
    Data,
    Train,
    Models,
    Task,
    Device,
    Scene,
    Skill,
    Agent,
    Orchestration,
}
impl Section {
    fn title(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Rl, false) => "强化学习",
            (Self::Rl, true) => "Reinforcement learning",
            (Self::Capture, false) => "机械臂采集",
            (Self::Capture, true) => "Arm capture",
            (Self::Data, false) => "数据",
            (Self::Data, true) => "Data",
            (Self::Train, false) => "策略训练",
            (Self::Train, true) => "Policy training",
            (Self::Models, false) => "模型 / 测试 / 运行",
            (Self::Models, true) => "Models / test / run",
            (Self::Task, false) => "任务",
            (Self::Task, true) => "Tasks",
            (Self::Device, false) => "设备模板",
            (Self::Device, true) => "Device templates",
            (Self::Scene, false) => "场景实例",
            (Self::Scene, true) => "Scene instances",
            (Self::Skill, false) => "机器人能力",
            (Self::Skill, true) => "Robot skills",
            (Self::Agent, false) => "智能体",
            (Self::Agent, true) => "Agent test",
            (Self::Orchestration, false) => "编排",
            (Self::Orchestration, true) => "Orchestration",
        }
    }
    fn resource(self) -> Kind {
        match self {
            Self::Device => Kind::Device,
            Self::Scene => Kind::Scene,
            Self::Skill => Kind::Skill,
            Self::Agent => Kind::Agent,
            Self::Orchestration => Kind::Orchestration,
            Self::Data | Self::Capture => Kind::Dataset,
            Self::Models => Kind::Model,
            _ => Kind::Task,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Scene,
    Task,
    Device,
    Model,
    Dataset,
    Skill,
    Orchestration,
    Agent,
}
impl Kind {
    const ALL: [Self; 8] = [
        Self::Scene,
        Self::Task,
        Self::Device,
        Self::Model,
        Self::Dataset,
        Self::Skill,
        Self::Orchestration,
        Self::Agent,
    ];
    fn title(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Scene, false) => "场景版本",
            (Self::Scene, true) => "Scene version",
            (Self::Task, false) => "任务版本",
            (Self::Task, true) => "Task version",
            (Self::Device, false) => "主机器人 / 设备",
            (Self::Device, true) => "Principal robot / device",
            (Self::Model, false) => "固定模型版本",
            (Self::Model, true) => "Fixed model version",
            (Self::Dataset, false) => "数据版本",
            (Self::Dataset, true) => "Dataset version",
            (Self::Skill, false) => "能力实例",
            (Self::Skill, true) => "Skill instance",
            (Self::Orchestration, false) => "编排版本",
            (Self::Orchestration, true) => "Orchestration version",
            (Self::Agent, false) => "Agent 配置版本",
            (Self::Agent, true) => "Agent configuration version",
        }
    }
    fn records(self, s: &RoboticsSnapshot) -> Vec<ResourceMeta> {
        match self {
            Self::Scene => s
                .resources
                .scenes
                .values()
                .map(|v| v.meta.clone())
                .collect(),
            Self::Task => s.resources.tasks.values().map(|v| v.meta.clone()).collect(),
            Self::Device => s
                .resources
                .devices
                .values()
                .map(|v| v.meta.clone())
                .collect(),
            Self::Model => s
                .resources
                .models
                .values()
                .map(|v| v.meta.clone())
                .collect(),
            Self::Dataset => s
                .resources
                .datasets
                .values()
                .map(|v| v.meta.clone())
                .collect(),
            Self::Skill => s
                .resources
                .skill_instances
                .values()
                .filter(|v| !s.resources.removed_skill_ids.contains(&v.meta.reference.id))
                .map(|v| v.meta.clone())
                .collect(),
            Self::Orchestration => s
                .resources
                .orchestrations
                .values()
                .map(|v| v.meta.clone())
                .collect(),
            Self::Agent => s
                .resources
                .agents
                .values()
                .map(|v| v.meta.clone())
                .collect(),
        }
    }
}
#[derive(Clone, Debug)]
enum Command {
    Assembly(assembly::AssemblyAction),
    SetExecutionHorizon(u64),
    SeekFrame(i64),
    CurateEpisode(bool),
    New,
    Save,
    LoadScene,
    Job(JobOperation),
    Capture(&'static str),
    Skill(&'static str),
    Native(&'static str),
    PrepareFixedExample,
    PrepareTaskInitialState,
    CalibratePhysics,
    ExportEdgeOnnx,
    RegisterWalkSkill,
    Template(&'static str),
    DevicePreset(ExampleProfile),
    Example(ExampleProfile),
    ApplyTransform,
    AddBox,
    CompileCondition,
    AdoptCondition,
    ValidateAgent,
    ValidateOrchestration,
    EditTask,
    EditScene,
    Return,
}
struct Action {
    widget: WidgetRef,
    command: Command,
}
struct TrackedSubmission {
    request: JobRequest,
    context: BTreeMap<Kind, ResourceRef>,
    generation_floor: u64,
    job_id: Option<String>,
    notice_epoch: u64,
    last_feedback: Option<(String, bool)>,
    cancel_requested: bool,
}

fn policy_provider_badge(provider: Option<&str>) -> Option<&'static str> {
    match provider.map(|p| p.trim().to_ascii_lowercase()).as_deref() {
        Some("act" | "lerobot-act") => Some("ACT"),
        Some("diffusion") => Some("Diffusion"),
        Some("vqbet") => Some("VQ-BET"),
        Some("hil_serl") => Some("HIL-SERL"),
        Some("smolvla") => Some("SmolVLA"),
        Some("native" | "rl" | "ppo") => Some("RL"),
        _ => None,
    }
}

fn submitted_operation_title(request: &JobRequest, en: bool) -> String {
    if request.operation == JobOperation::TrainAct {
        if let Some(badge) = policy_provider_badge(request.parameters["provider"].as_str()) {
            return if en {
                format!("{badge} training")
            } else {
                format!("{badge} 训练")
            };
        }
        return if en { "Policy training" } else { "策略训练" }.into();
    }
    let (zh, english) = match request.operation {
        JobOperation::LoadModel => ("加载模型", "Load model"),
        JobOperation::UnloadModel => ("卸载模型", "Unload model"),
        JobOperation::LoadScene => ("加载场景", "Load scene"),
        JobOperation::Collect => ("采集", "Capture"),
        JobOperation::TrainAct => ("策略训练", "Policy training"),
        JobOperation::TrainRl => ("RL训练", "RL training"),
        JobOperation::RunModel => ("运行模型", "Run model"),
        JobOperation::TestModel => ("测试模型", "Test model"),
        JobOperation::LoadSkill => ("加载技能", "Load skill"),
        JobOperation::UnloadSkill => ("卸载技能", "Unload skill"),
        JobOperation::InvokeSkill => ("调用技能", "Invoke skill"),
        JobOperation::TestAgent => ("智能体测试", "Agent test"),
        JobOperation::RunOrchestration => ("执行编排", "Run sequence"),
        other => return localize_job_operation(other, en).into(),
    };
    if en { english } else { zh }.into()
}

fn submitted_job_feedback(job: &JobRecord, s: &RoboticsSnapshot, en: bool) -> (String, bool) {
    let tr = |zh: &'static str, english: &'static str| if en { english } else { zh };
    let mut error = false;
    let status = match job.phase {
        JobPhase::Failed | JobPhase::Unavailable => {
            error = true;
            tr("失败", "Failed")
        }
        JobPhase::Cancelled => tr("已取消 · 结果未评估", "Cancelled · outcome unassessed"),
        JobPhase::Cancelling => tr(
            "已请求取消 · 等待终态",
            "Cancellation requested · awaiting terminal state",
        ),
        JobPhase::Queued => tr("已排队", "Queued"),
        JobPhase::Starting => tr("启动中", "Starting"),
        JobPhase::Running => tr("运行中", "Running"),
        JobPhase::Completed => match job.request.operation {
            JobOperation::LoadModel
                if job
                    .request
                    .model
                    .as_ref()
                    .is_some_and(|r| s.loaded_models.contains(r)) =>
            {
                tr("模型已加载", "Model loaded")
            }
            JobOperation::UnloadModel
                if job
                    .request
                    .model
                    .as_ref()
                    .is_some_and(|r| !s.loaded_models.contains(r)) =>
            {
                tr("模型已卸载", "Model unloaded")
            }
            JobOperation::LoadSkill
                if job
                    .request
                    .skill
                    .as_ref()
                    .is_some_and(|r| s.loaded_skills.contains_key(&r.key())) =>
            {
                tr("能力资源已加载", "Skill resources loaded")
            }
            JobOperation::UnloadSkill
                if job
                    .request
                    .skill
                    .as_ref()
                    .is_some_and(|r| !s.loaded_skills.contains_key(&r.key())) =>
            {
                tr("能力资源已卸载", "Skill resources unloaded")
            }
            JobOperation::LoadScene if job.request.scene == s.loaded_scene => {
                tr("场景已加载", "Scene loaded")
            }
            JobOperation::LoadModel
            | JobOperation::UnloadModel
            | JobOperation::LoadSkill
            | JobOperation::UnloadSkill
            | JobOperation::LoadScene => tr(
                "作业结束 · 资源状态尚未确认",
                "Job finished · resource state unconfirmed",
            ),
            JobOperation::TrainAct | JobOperation::TrainRl => tr(
                "训练结束 · 技能质量未评估",
                "Training finished · skill quality unassessed",
            ),
            JobOperation::RunModel
            | JobOperation::TestModel
            | JobOperation::InvokeSkill
            | JobOperation::TestAgent
            | JobOperation::RunOrchestration => match job.success {
                Some(true) => tr("实测成功", "Measured success"),
                Some(false) => {
                    error = true;
                    tr("已结束 · 实测未达标", "Finished · measured outcome unmet")
                }
                None => tr(
                    "已结束 · 业务结果未评估",
                    "Finished · business outcome unassessed",
                ),
            },
            _ => tr("作业已结束", "Job finished"),
        },
    };
    (
        format!(
            "{} · {} · {}\n{}",
            submitted_operation_title(&job.request, en),
            status,
            short_id(&job.id),
            job.message
        ),
        error,
    )
}
struct Picker {
    widget: WidgetRef,
    records: Vec<ResourceMeta>,
}
struct ActModelDraft {
    model: Option<ResourceRef>,
    horizon: String,
    device: String,
    fixed_example_mode: bool,
    diagnostic_episode: Option<String>,
}

fn asset_preview(frame: &FrameDescriptor) -> bool {
    let snapshot = frame.scene.get("snapshot").unwrap_or(&frame.scene);
    snapshot["mode"] == "asset-preview" && snapshot["physics_started"] == false
}

fn short_id(id: &str) -> String {
    let chars: Vec<_> = id.chars().collect();
    if chars.len() <= 16 {
        return id.into();
    }
    format!(
        "{}…{}",
        chars[..8].iter().collect::<String>(),
        chars[chars.len() - 6..].iter().collect::<String>()
    )
}

fn resource_picker_labels(records: &[ResourceMeta]) -> Vec<String> {
    let mut counts = BTreeMap::new();
    for meta in records {
        *counts
            .entry((meta.name.clone(), meta.reference.version))
            .or_insert(0usize) += 1;
    }
    records
        .iter()
        .map(|meta| {
            let label = format!("{} · v{}", meta.name, meta.reference.version);
            if counts[&(meta.name.clone(), meta.reference.version)] < 2 {
                return label;
            }
            let short = short_id(&meta.reference.id);
            let collision = records
                .iter()
                .filter(|other| {
                    other.name == meta.name
                        && other.reference.version == meta.reference.version
                        && short_id(&other.reference.id) == short
                })
                .count()
                > 1;
            format!(
                "{label} · {}",
                if collision {
                    meta.reference.id.clone()
                } else {
                    short
                }
            )
        })
        .collect()
}

fn agent_measurement_summary(job: &JobRecord, en: bool) -> String {
    let missing = if en { "not provided" } else { "未提供" };
    let assessment = &job.evidence["observations"]["task_observation"]["assessment"];
    let number = |value: &Value, scale: f64| {
        value
            .as_f64()
            .filter(|v| v.is_finite())
            .map(|v| format!("{:.2}", v * scale))
            .unwrap_or_else(|| missing.into())
    };
    let calls = job.evidence["trace"]
        .as_array()
        .map(|trace| trace.len().to_string())
        .unwrap_or_else(|| missing.into());
    format!(
        "{} {} · {} {} s\nXY {} mm · {} {} s\n{} {} mm",
        if en { "Calls" } else { "调用" },
        calls,
        if en {
            "Job sim time"
        } else {
            "作业模拟时间"
        },
        number(&assessment["sim_time"], 1.),
        number(&assessment["distance_m"], 1000.),
        if en { "Stable" } else { "稳定" },
        number(&assessment["held_seconds"], 1.),
        if en {
            "Observed penetration"
        } else {
            "实测穿透"
        },
        number(
            &assessment["geometry_quality"]["max_observed_penetration_m"],
            1000.
        )
    )
}

fn frame_caption(frame: &FrameDescriptor, en: bool) -> String {
    if asset_preview(frame) {
        format!(
            "{} · {}",
            if en {
                "Model preview · not running"
            } else {
                "模型预览 · 未运行"
            },
            short_id(&frame.job_id)
        )
    } else {
        format!(
            "{} · {} · frame {} · {:.2} sim s",
            if en {
                "Live observation"
            } else {
                "实况观测"
            },
            short_id(&frame.job_id),
            frame.frame_index,
            frame.simulated_s
        )
    }
}

/// These are the maintained locomotion adapters, not a rule about all RL tasks.
fn locomotion_task(task: &TaskDefinition) -> bool {
    matches!(
        task.configuration["profile"]
            .as_str()
            .unwrap_or(&task.contract.robot_profile),
        "zealot-g1-stand23" | "zealot-g1-walk23" | "zealot-g1-walk23-straight"
    )
}

/// Read the same versioned specifications used by the native runner.
fn native_specification(profile: &str) -> Option<(Value, Value)> {
    let walk: Value =
        serde_json::from_str(include_str!("../../../data/zealot_walk23/profile.json")).ok()?;
    let spec: Value = match profile {
        "zealot-g1-stand23" => {
            serde_json::from_str(include_str!("../../../data/zealot_stand23/profile.json")).ok()?
        }
        "zealot-g1-walk23" => walk.clone(),
        "zealot-g1-walk23-straight" => {
            serde_json::from_str(include_str!("../../../data/zealot_straight23/profile.json"))
                .ok()?
        }
        _ => return None,
    };
    Some((spec, walk))
}

/// Image area excludes the fixed single-line title; cards never divide Fill height.
fn camera_dimensions(
    width: f64,
    height: f64,
    count: usize,
    compare: bool,
    single: bool,
) -> (f64, f64, bool) {
    let width = width.max(1.);
    let height = height.max(1.);
    let count = count.max(1) as f64;
    let horizontal = compare && width >= 560.;
    let image_width = if single {
        width.min((height - 20.).max(1.) * 4. / 3.)
    } else if horizontal {
        ((width - (count - 1.) * 4.) / count).min((height - 20.).max(1.) * 4. / 3.)
    } else {
        let available = ((height - (count - 1.) * 4.) / count - 20.).max(1.) * 4. / 3.;
        width.min(available).min(if compare {
            width
        } else {
            (width * 0.28).clamp(112., 192.)
        })
    }
    .max(1.);
    (image_width, image_width * 0.75 + 20., horizontal)
}

fn camera_comparison_dimensions(width: f64, height: f64) -> (f64, f64, f64, f64, bool) {
    if width >= 560. {
        let small = ((width - 36.) / 3.).min((height - 44.) / 1.5).max(1.);
        let large = small * 2. + 32.;
        (large, small, large + small + 4., large * 0.75 + 20., true)
    } else {
        let large = width.min((height - 42.5) / 1.125).max(6.);
        let small = (large - 4.) / 2.;
        (
            large,
            small,
            large,
            large * 0.75 + 20. + small * 0.75 + 20. + 4.,
            false,
        )
    }
}
#[derive(Clone)]
struct Field {
    key: &'static str,
    zh: &'static str,
    en: &'static str,
    initial: String,
    multiline: bool,
}
fn field(key: &'static str, zh: &'static str, en: &'static str, initial: impl ToString) -> Field {
    Field {
        key,
        zh,
        en,
        initial: initial.to_string(),
        multiline: false,
    }
}
fn document(key: &'static str, zh: &'static str, en: &'static str, value: Value) -> Field {
    Field {
        key,
        zh,
        en,
        initial: serde_json::to_string_pretty(&value).unwrap_or_default(),
        multiline: true,
    }
}

pub struct RoboticsPanel {
    pub(crate) root: WidgetRef,
    pub(crate) lab: Lab,
    pub(crate) section: Section,
    pub(crate) en: bool,
    pub(crate) selections: BTreeMap<Kind, ResourceRef>,
    pickers: BTreeMap<Kind, Picker>,
    fields: BTreeMap<String, WidgetRef>,
    drafts: BTreeMap<Section, BTreeMap<String, String>>,
    actions: Vec<Action>,
    rows: Vec<(WidgetRef, ResourceRef)>,
    row_signature: String,
    history: Vec<(WidgetRef, String)>,
    history_signature: String,
    selected_job: Option<String>,
    active_ids: Vec<String>,
    active_id: Option<String>,
    return_section: Option<Section>,
    return_route: Option<ReturnRoute>,
    navigation: Option<String>,
    theme: Option<(bool, u64)>,
    frame_key: Option<crate::cameras::FrameKey>,
    pub(crate) notice: String,
    built: bool,
    pub(crate) notice_error: bool,
    cameras: Option<crate::cameras::CameraFrames>,
    camera_channels: [bool; 3],
    camera_identity: Option<(u64, u64)>,
    pending_selection: Option<(Kind, ResourceRef, Value)>,
    reset_before_test: bool,
    capture_method: &'static str,
    policy_provider: &'static str,
    full_resume_source: Option<(ResourceRef, PathBuf)>,
    rl_source: Option<(ModelRecord, Value)>,
    fixed_example_mode: bool,
    diagnostic_episode: Option<String>,
    diagnostic_episodes: Vec<String>,
    diagnostic_model: Option<ResourceRef>,
    act_model_draft: Option<ActModelDraft>,
    native_rl_model_context: Option<(ResourceRef, ResourceRef)>,
    tool_rows: Vec<(WidgetRef, ResourceRef)>,
    tool_signature: String,
    confirmation: Option<(Command, WidgetRef)>,
    confirmation_focus: bool,
    module_commands: Vec<Command>,
    module_labels: Vec<String>,
    scene_rows: Vec<(WidgetRef, Value)>,
    scene_signature: String,
    toast_until: Option<Instant>,
    last_toast: String,
    episode_rows: Vec<(WidgetRef, Value)>,
    episode_signature: String,
    selected_episode: Option<Value>,
    data_generation: u64,
    steps: Vec<(WidgetRef, Section)>,
    training_top_tabs: Vec<(WidgetRef, u8)>,
    task_breadcrumb_back_btn: Option<WidgetRef>,
    pub(super) task_scoped_mode: bool,
    pub(super) local_task_modal_open: bool,
    local_task_modal_opened: bool,
    local_task_modal_editing_ref: Option<ResourceRef>,
    local_task_modal_scene_refs: Vec<ResourceRef>,
    assembly_primary_tabs: Vec<(WidgetRef, u8)>,
    folds: BTreeMap<Section, [bool; 3]>,
    fold_widgets: Vec<(WidgetRef, WidgetRef)>,
    camera_return: usize,
    camera_geometry: Option<(u64, u64, u64, usize, usize, [bool; 3], Section, bool)>,
    workflow_native: bool,
    workflow_selections: BTreeMap<bool, BTreeMap<Kind, ResourceRef>>,
    task_selections: BTreeMap<String, BTreeMap<Kind, ResourceRef>>,
    task_drafts: BTreeMap<(Section, String), BTreeMap<String, String>>,
    toolbar_narrow: Option<bool>,
    layouts: BTreeMap<Section, (usize, usize)>,
    host_english: Option<bool>,
    sequence_nodes: Vec<(WidgetRef, usize)>,
    sequence_node_signature: String,
    selected_step: usize,
    workflow_panel_open: bool,
    layout_section: Option<Section>,
    recent_submissions: BTreeMap<Section, TrackedSubmission>,
    notice_epoch: u64,
    pub(crate) sim_vr_ui: sim_vr::SimVrUi,
    curation_ui: curation_ui::CurationUi,
    scene_editor_ui: scene_editor_ui::SceneEditorUi,
    pub(crate) task_ui: task_ui::TaskUi,
    pub(crate) real_capture_ui: crate::real_teleop_ui::real_capture_panel::RealCaptureUi,
    pub(crate) model_registry_ui: crate::model_registry_ui::ModelRegistryUi,
    assembly_visual: assembly::AssemblyVisualState,
    last_ledger_sig: String,
    dsim_camera_seqs: [u64; 3],
    prev_estopped: bool,
    help_open: bool,
    help_topic: crate::help_cards::HelpTopic,
    legacy_footer_open: bool,
    legacy_form_open: bool,
    debug_vr_open: bool,
    pico4_diag_open: bool,
    cloud_record_open: bool,
    last_dsim_endpoint: String,
    legacy_footer_toggle: Option<WidgetRef>,
    legacy_form_toggle: Option<WidgetRef>,
    legacy_form_children: Vec<WidgetRef>,
    inspector_width: Option<f64>,
    dsim_live_cached: bool,
    draft_stable_id: BTreeMap<Section, String>,
    scene_picker_open: bool,
    scene_picker_modal_opened: bool,
    scene_picker_search: String,
    scene_picker_rows: Vec<(WidgetRef, ResourceRef)>,
    #[cfg(test)]
    pub(super) scene_picker_submitted_thumbs: BTreeMap<String, std::sync::Arc<Vec<u8>>>,
    cond_help_btns: Vec<(WidgetRef, String)>,
    param_help_override: Option<(String, String)>,
    global_settings_open: bool,
    global_settings_modal_opened: bool,
    cloud_subform_modal_opened: bool,
    pub(crate) exec_target_index: usize,
    pub(crate) arp_rollout_supervisor: crate::policy_rollout::ArpLiveRolloutSupervisor,
    pub(crate) cloud_session: crate::cloud_settings::CloudSessionManager,
    pub(crate) assembly_env_mode: crate::closed_loop::EnvironmentMode,
    pub(crate) assembly_enable_readonly_sensors: bool,
    pub(crate) last_host_estop_epoch: u64,
    pub(crate) last_host_estop_clear_epoch: u64,
    pending_rearm_wait: Option<PendingWorkspaceRearm>,
    pub(crate) runtime: crate::plugin_runtime::PluginRuntimeHandle,
    pub(crate) nexus_view: dorobot_studio_core::ui::nexus::NexusView,
    pub(crate) pending_nexus_intents: Vec<dorobot_studio_core::api::nexus::NexusIntent>,
    pub(crate) pending_backend_intents: Vec<dorobot_studio_core::api::Intent>,
    pub(crate) nexus_rollout_replaying: bool,
    pub(crate) nexus_rollout_video: Option<std::path::PathBuf>,
    pub(crate) nexus_rollout_playback_start: Option<std::time::Instant>,
    pub(crate) nexus_rollout_playback_frame: u64,
    pub(crate) nexus_rollout_video_err: Option<String>,
    pending_leave_section: Option<Section>,
    pending_leave_assembly_list: bool,
    pending_leave_assembly_tab: Option<u8>,
    pending_stop_confirmed_leave: Option<(PendingLeaveAction, std::time::Instant)>,
    pending_resource_delete: Option<PendingResourceDelete>,
    pub(crate) capture_mode_needs_reconcile: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PendingResourceDelete {
    Scene(ResourceRef),
    AssemblyProject(ResourceRef),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingLeaveAction {
    Section(Section),
    AssemblyList,
    AssemblyTab(u8),
}
impl RoboticsPanel {
    fn template(vm: &mut ScriptVm) -> ScriptValue {
        script_eval!(vm,{
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Page{flow:Down spacing:0
                robotics_steps := mod.widgets.robotics.PillRail{width:Fill height:Fit flow:Right{wrap:true} spacing:4 margin:Inset{left:12 right:12 top:8 bottom:0} padding:4.0}
                robotics_substeps := mod.widgets.robotics.SubFeatureBar{width:Fill height:Fit visible:false flow:Right{wrap:true} spacing:6 margin:Inset{left:12 right:12 top:6 bottom:0} padding:Inset{left:10 right:10 top:5 bottom:5}}
                robotics_toolbar := View{width:Fill height:Fit min_height:36 flow:Right spacing:8 padding:Inset{left:12 right:12 top:8 bottom:6} align:Align{y:0.5}
                    robotics_sections := mod.widgets.robotics.Pick{visible:false width:0 height:0}
                    robotics_toolbar_left := View{width:Fill height:36 flow:Right spacing:8 align:Align{y:0.5}
                        robotics_resources := mod.widgets.robotics.Action{text:"资源"}
                    robotics_layout := mod.widgets.robotics.Pick{width:Fit labels:["停靠四视图","三摄在左","三摄比较","单视图","右侧浮条"]}
                    robotics_single_camera := mod.widgets.robotics.Pick{width:Fit visible:false labels:["总览","头部","左腕","右腕"]}
                    }
                    robotics_toolbar_right := View{width:Fit height:36 flow:Right spacing:8 align:Align{x:1.0 y:0.5}
                        robotics_module_menu := mod.widgets.robotics.Action{width:Fit text:"更多操作"}
                        robotics_language := mod.widgets.robotics.Action{text:"EN" visible:false width:0 height:0}
                        robotics_appearance := mod.widgets.robotics.Action{text:"日 / 夜" visible:false width:0 height:0}
                        robotics_refresh := mod.widgets.robotics.Action{text:"刷新"}
                        robotics_help_btn := mod.widgets.robotics.Action{width:Fit text:"帮助 F1"}
                        View{width:8 height:1}
                        robotics_global_estop := mod.widgets.robotics.Danger{width:Fit height:28 min_width:96 visible:false text:"■ 急停"}
                        robotics_estop_badge := mod.widgets.robotics.StatusChip{visible:false}
                        robotics_help_estop := mod.widgets.robotics.HelpBtn{width:0 height:0 visible:false}
                        View{width:8 height:1}
                        robotics_global_rearm := mod.widgets.robotics.Action{width:Fit height:28 visible:false text:"恢复待命" enabled:false}
                    }
                }
                robotics_real_estop_bar := mod.widgets.robotics.Card{width:Fill height:Fit visible:false flow:Down margin:Inset{left:12 right:12 top:2 bottom:4} padding:Inset{left:10 right:10 top:6 bottom:6} spacing:4
                    View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                        real_estop_btn := mod.widgets.robotics.Danger{width:Fit height:28 min_width:96 visible:true text:"■ 急停"}
                        real_safety_line := mod.widgets.robotics.Body{width:Fill max_lines:2 text:""}
                    }
                    real_release_stop_line := mod.widgets.robotics.Caption{width:Fill visible:false max_lines:2 text:""}
                    real_control_status := mod.widgets.robotics.Caption{width:Fill max_lines:2 text:""}
                    real_recover_hint := mod.widgets.robotics.RecoverHint{
                        real_recover_hint_text := mod.widgets.robotics.Body{width:Fill max_lines:2 text:""}
                    }
                }
                robotics_principal_robot := mod.widgets.robotics.Caption{width:Fill padding:Inset{left:14 right:14 top:2 bottom:8} max_lines:2 text:""}
                View{width:Fill height:Fill flow:Right spacing:0
                    robotics_master_list := mod.widgets.robotics.Page{
                        width:Fill height:Fill visible:false flow:Down padding:14 spacing:10
                        robotics_master_list_body := View{width:Fill height:Fill flow:Down spacing:8}
                    }
                    robotics_drawer := mod.widgets.robotics.Page{width:224 height:Fill visible:false padding:8 spacing:8
                        robotics_resource_title := mod.widgets.robotics.Title{text:"资源"}
                        robotics_search := mod.widgets.robotics.Input{empty_text:"搜索 / Search"}
                        ScrollYView{width:Fill height:Fill flow:Down
                            robotics_resource_rows := View{width:Fill height:Fit flow:Down}
                        }
                        robotics_list_hint := mod.widgets.robotics.Caption{text:"选行仅查看，不加载或执行。"}
                    }
                    robotics_viewport := mod.widgets.robotics.Page{width:Fill height:Fill flow:Overlay padding:0
                        robotics_scene_view := View{width:Fill height:Fill flow:Overlay
                            robotics_overview := mod.widgets.robotics.Viewport{}
                            nexus_stage_view := mod.widgets.NexusStage{visible:false}
                            scene_editor_viewport := mod.widgets.RobotView{
                                width:Fill height:Fill visible:false
                                keyboard_controls:false
                                keep_grid_with_external:true
                                sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B
                            }
                            curation_split_view := View{width:Fill height:Fill flow:Down visible:false spacing:0
                                curation_robot_viewport := mod.widgets.RobotView{
                                    width:Fill height:Fill
                                    keyboard_controls:false
                                    keep_grid_with_external:false
                                    sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B
                                }
                                mod.widgets.web.Hairline{}
                                curation_curves_strip := View{width:Fill height:132 flow:Overlay show_bg:true draw_bg+:{color:#xF6F8FB}
                                    curation_curves_image := Image{width:Fill height:Fill fit:ImageFit.Stretch}
                                }
                                mod.widgets.web.Hairline{}
                                curation_timeline := mod.widgets.AnimTimelineBar{width:Fill height:92 visible:false}
                            }
                            View{width:Fill height:Fill align:Align{x:0.5 y:0.5} padding:16
                                robotics_observation_hint := mod.widgets.robotics.Caption{width:Fill max_lines:6 text:""}
                            }
                        }
                        robotics_camera_layer := View{width:Fill height:Fill flow:Overlay align:Align{x:1.0 y:0.0} padding:Inset{left:8 right:8 top:76 bottom:52}
                            robotics_camera_dock := View{width:Fit height:Fit flow:Down spacing:4 align:Align{x:0.5 y:0.0}
                                robotics_camera_strip := mod.widgets.robotics.FloatSurface{width:144 height:Fit flow:Down spacing:4 padding:4
                                    robotics_head_view := View{width:136 height:122 flow:Down spacing:0
                                        robotics_head_title := mod.widgets.robotics.Caption{height:20 max_lines:1 text:"头部 RGB"}
                                        View{width:Fill height:Fill flow:Overlay
                                            robotics_head := Image{width:Fill height:Fill fit:ImageFit.Smallest}
                                            robotics_head_focus := mod.widgets.robotics.CameraFocus{text:"头部"}
                                        }
                                    }
                                    robotics_wrist_views := View{width:Fit height:Fit flow:Down spacing:4
                                    robotics_left_view := View{width:136 height:122 flow:Down spacing:0
                                        robotics_left_title := mod.widgets.robotics.Caption{height:20 max_lines:1 text:"左腕 RGB"}
                                        View{width:Fill height:Fill flow:Overlay
                                            robotics_left := Image{width:Fill height:Fill fit:ImageFit.Smallest}
                                            robotics_left_focus := mod.widgets.robotics.CameraFocus{text:"左腕"}
                                        }
                                    }
                                    robotics_right_view := View{width:136 height:122 flow:Down spacing:0
                                        robotics_right_title := mod.widgets.robotics.Caption{height:20 max_lines:1 text:"右腕 RGB"}
                                        View{width:Fill height:Fill flow:Overlay
                                            robotics_right := Image{width:Fill height:Fill fit:ImageFit.Smallest}
                                            robotics_right_focus := mod.widgets.robotics.CameraFocus{text:"右腕"}
                                        }
                                    }
                                    }
                                }
                                robotics_dock_status_wrap := mod.widgets.robotics.FloatSurface{width:Fit height:Fit padding:Inset{left:10 right:10 top:3 bottom:3} visible:false
                                    robotics_dock_status := mod.widgets.robotics.Caption{width:Fill max_lines:1 text_overflow:Ellipsis text:""}
                                }
                            }
                        }
                        View{width:Fill height:Fill flow:Overlay padding:12 align:Align{x:0.0 y:0.0}
                            View{width:Fit height:Fit flow:Down spacing:8
                                robotics_scene_tools := mod.widgets.robotics.FloatSurface{width:312 height:Fit flow:Down padding:10 spacing:6
                                    View{width:Fill height:Fit flow:Right{wrap:true} spacing:6
                                        robotics_camera_back := mod.widgets.robotics.Action{text:"返回场景" visible:false}
                                        robotics_fit := mod.widgets.robotics.Action{text:"聚焦 F"}
                                        robotics_reset_view := mod.widgets.robotics.Action{text:"重置视角 R"}
                                        robotics_load_scene := mod.widgets.robotics.Action{text:"加载所选场景" enabled:false}
                                    }
                                    robotics_view_heading := mod.widgets.robotics.Caption{width:292 max_lines:2 text:"未加载场景"}
                                }
                                robotics_workflow_panel := mod.widgets.robotics.FloatSurface{visible:false width:280 height:Fit flow:Down
                                    robotics_workflow_toggle := mod.widgets.robotics.Disclosure{width:Fill text:"顺序步骤"}
                                    robotics_workflow_body := View{width:Fill height:Fit flow:Down spacing:4
                                        robotics_workflow_summary := mod.widgets.robotics.Caption{max_lines:7 text:""}
                                        robotics_agent_trace_receipts := mod.widgets.robotics.Caption{visible:false max_lines:12 text:""}
                                        robotics_assembly_cancel_btn := mod.widgets.robotics.Action{visible:false width:Fill text:"取消运行"}
                                        robotics_sequence_nodes := View{width:Fill height:Fit flow:Down spacing:4}
                                    }
                                }
                            }
                        }
                        robotics_frame_caption_layer := View{width:Fill height:Fill flow:Overlay padding:8 align:Align{x:0.0 y:1.0}
                            robotics_frame_caption_float := mod.widgets.robotics.FloatSurface{width:Fit height:Fit flow:Down
                                robotics_frame_caption := mod.widgets.robotics.Caption{width:280 max_lines:2 text:"无观测 · 未运行"}
                                robotics_timeline := View{width:Fit height:Fit min_height:36 flow:Right spacing:4 visible:false}
                            }
                        }
                        View{width:Fill height:Fill flow:Overlay padding:Inset{top:44 right:12 left:12 bottom:12} align:Align{x:1.0 y:0.0}
                            robotics_help_popover := mod.widgets.robotics.FloatSurface{visible:false width:388 height:Fit flow:Down spacing:6 padding:14
                                View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                                    robotics_help_title := mod.widgets.robotics.Title{width:Fill text:"操作速查"}
                                    robotics_help_close := mod.widgets.robotics.HelpBtn{text:"✕"}
                                }
                                View{width:Fill height:Fit flow:Right{wrap:true} spacing:4 align:Align{y:0.5}
                                    robotics_help_tab_0 := mod.widgets.robotics.Action{width:Fit height:24 min_height:24 padding:Inset{left:6 right:6 top:0 bottom:0} text:"配对"}
                                    robotics_help_tab_1 := mod.widgets.robotics.Action{width:Fit height:24 min_height:24 padding:Inset{left:6 right:6 top:0 bottom:0} text:"手柄"}
                                    robotics_help_tab_2 := mod.widgets.robotics.Action{width:Fit height:24 min_height:24 padding:Inset{left:6 right:6 top:0 bottom:0} text:"10cm门禁"}
                                    robotics_help_tab_3 := mod.widgets.robotics.Action{width:Fit height:24 min_height:24 padding:Inset{left:6 right:6 top:0 bottom:0} text:"录制"}
                                    robotics_help_tab_4 := mod.widgets.robotics.Action{width:Fit height:24 min_height:24 padding:Inset{left:6 right:6 top:0 bottom:0} text:"锁定发布版"}
                                    robotics_help_tab_5 := mod.widgets.robotics.Action{width:Fit height:24 min_height:24 padding:Inset{left:6 right:6 top:0 bottom:0} text:"C3签核"}
                                    robotics_help_tab_6 := mod.widgets.robotics.Action{width:Fit height:24 min_height:24 padding:Inset{left:6 right:6 top:0 bottom:0} text:"急停"}
                                }
                                robotics_help_body := mod.widgets.robotics.Body{width:352 max_lines:24 text:""}
                            }
                        }
                    }
                    robotics_inspector := mod.widgets.robotics.Page{width:360 height:Fill padding:Inset{left:14 right:14 top:12 bottom:10} spacing:10
                        robotics_section_heading := mod.widgets.robotics.Title{text:"训练"}
                        robotics_form_scroll := ScrollYView{width:Fill height:Fill flow:Down
                            robotics_form := View{width:Fill height:Fit flow:Down spacing:10 padding:Inset{left:0 right:4 top:0 bottom:18}}
                        }
                        robotics_notice := mod.widgets.robotics.Notice{max_lines:3 text_overflow:Ellipsis text:""}
                        robotics_legacy_footer_toggle := mod.widgets.robotics.Disclosure{visible:false width:Fill text:"▸ 旧版资源作业 / Legacy Resource Workflow"}
                        robotics_legacy_footer := View{width:Fill height:Fit flow:Down spacing:6
                            robotics_primary_row := View{width:Fill height:Fit flow:Right align:Align{x:1.0 y:0.5}
                                robotics_primary := mod.widgets.robotics.Primary{width:Fill text:"保存"}
                            }
                            robotics_active := mod.widgets.robotics.Pick{width:Fill labels:["无活动作业"]}
                            robotics_active_status := mod.widgets.robotics.Caption{max_lines:2 text:"空闲"}
                            robotics_stop := mod.widgets.robotics.Action{width:Fill text:"停止 / 取消活动作业" enabled:false}
                        }
                    }
                }
                View{width:0 height:0 flow:Overlay
                    robotics_toast := Tooltip{content+:{padding:12 draw_bg+:{color:#x323740 border_color:#x4779B8} tooltip_label+:{width:Fill max_lines:5 draw_text+:{color:#xECEFF4 text_style:mod.widgets.robotics.Text{font_size:10.5}}}}}
                    robotics_menu_host := OverlayLayers{robotics_actions_menu := mod.widgets.robotics.Menu{}}
                    robotics_confirm := Modal{fade_ms:100
                        content+:{width:440 height:Fit flow:Down padding:20 spacing:16 show_bg:true
                            draw_bg+:{color:uniform(#xF0F1F3) border_color:uniform(#xAAB0B8) pixel:fn(){let sdf=Sdf2d.viewport(self.pos*self.rect_size) sdf.box(0.5,0.5,self.rect_size.x-1.,self.rect_size.y-1.,8.) sdf.fill_keep(self.color) sdf.stroke(self.border_color,1.) return sdf.result}}
                            robotics_confirm_title := mod.widgets.robotics.Section{text:"确认操作"}
                            robotics_confirm_message := mod.widgets.robotics.Body{width:Fill max_lines:14}
                            View{width:Fill height:32 flow:Right spacing:8
                                robotics_confirm_cancel := mod.widgets.robotics.Action{width:Fill text:"取消"}
                                robotics_confirm_accept := mod.widgets.robotics.Primary{width:Fill text:"确认"}
                            }
                        }
                    }
                    scene_picker_modal := Modal{fade_ms:100
                        content+:{width:640 height:Fit max_height:560 flow:Down padding:16 spacing:10 show_bg:true
                            draw_bg+:{color:uniform(#xF0F1F3) border_color:uniform(#xAAB0B8) pixel:fn(){let sdf=Sdf2d.viewport(self.pos*self.rect_size) sdf.box(0.5,0.5,self.rect_size.x-1.,self.rect_size.y-1.,8.) sdf.fill_keep(self.color) sdf.stroke(self.border_color,1.) return sdf.result}}
                            View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                scene_picker_title := mod.widgets.robotics.Title{width:Fill text:"选择标准场景"}
                                scene_picker_close := mod.widgets.robotics.HelpBtn{text:"✕"}
                            }
                            scene_picker_search := mod.widgets.robotics.Input{width:Fill height:30 empty_text:"按场景名 / 唯一 ID / 机器人搜索..."}
                            ScrollYView{width:Fill height:380 flow:Down
                                scene_picker_grid := View{width:Fill height:Fit flow:Down spacing:8 padding:Inset{right:6}}
                            }
                        }
                    }
                    local_task_editor_modal := Modal{fade_ms:100
                        content+:{width:560 height:Fit max_height:600 flow:Down padding:20 spacing:12 show_bg:true
                            draw_bg+:{color:uniform(#xFFFFFF) border_color:uniform(#xD3DBE6) pixel:fn(){let sdf=Sdf2d.viewport(self.pos*self.rect_size) sdf.box(0.5,0.5,self.rect_size.x-1.,self.rect_size.y-1.,8.) sdf.fill_keep(self.color) sdf.stroke(self.border_color,1.) return sdf.result}}
                            View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                local_task_modal_title := mod.widgets.robotics.Title{width:Fill text:"新建 / 编辑本地任务"}
                                local_task_modal_close := mod.widgets.robotics.HelpBtn{text:"✕"}
                            }
                            mod.widgets.web.Hairline{}
                            local_task_modal_id_lbl := mod.widgets.robotics.Caption{width:Fill max_lines:1 text:""}
                            mod.widgets.robotics.FieldLabel{text:"任务名称 / Task Name"}
                            local_task_modal_name := mod.widgets.robotics.Input{width:Fill height:34 empty_text:"例如：G1 桌面木块抓取"}
                            mod.widgets.robotics.FieldLabel{text:"绑定标准场景 / Bound Scene"}
                            local_task_modal_scene_pick := mod.widgets.robotics.Pick{width:Fill}
                            mod.widgets.robotics.FieldLabel{text:"任务说明 / Description"}
                            local_task_modal_desc := mod.widgets.robotics.Input{width:Fill height:34 empty_text:"简述任务目标、初始摆放与成功标准"}
                            mod.widgets.robotics.FieldLabel{text:"目标回合数 / Target Episodes"}
                            local_task_modal_episodes_input := mod.widgets.robotics.Input{width:160 height:34 empty_text:"20"}
                            local_task_modal_err := mod.widgets.robotics.Notice{width:Fill max_lines:3 text:""}
                            View{width:Fill height:32 flow:Right spacing:8 align:Align{x:1.0 y:0.5}
                                local_task_modal_cancel := mod.widgets.robotics.Action{width:Fit text:"取消"}
                                local_task_modal_derive := mod.widgets.robotics.Action{width:Fit visible:false text:"派生新草稿版本"}
                                local_task_modal_save := mod.widgets.robotics.Primary{width:Fit text:"保存任务版本"}
                            }
                        }
                    }
                    cloud_subform_modal := Modal{fade_ms:100
                        content+:{width:540 height:Fit max_height:560 flow:Down padding:20 spacing:12 show_bg:true
                            draw_bg+:{color:uniform(#xF0F1F3) border_color:uniform(#xAAB0B8) pixel:fn(){let sdf=Sdf2d.viewport(self.pos*self.rect_size) sdf.box(0.5,0.5,self.rect_size.x-1.,self.rect_size.y-1.,8.) sdf.fill_keep(self.color) sdf.stroke(self.border_color,1.) return sdf.result}}
                            View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                cloud_subform_title := mod.widgets.robotics.Title{width:Fill text:"云端操作"}
                                cloud_subform_close := mod.widgets.robotics.HelpBtn{text:"✕"}
                            }
                            mod.widgets.web.Hairline{}
                            ScrollYView{width:Fill height:Fit max_height:440 flow:Down
                                cloud_subform_host := View{width:Fill height:Fit flow:Down spacing:8 padding:Inset{right:6}}
                            }
                        }
                    }
                    global_settings_modal := Modal{fade_ms:100
                        content+:{width:560 height:Fit flow:Down padding:20 spacing:10 show_bg:true
                            draw_bg+:{color:uniform(#xF0F1F3) border_color:uniform(#xAAB0B8) pixel:fn(){let sdf=Sdf2d.viewport(self.pos*self.rect_size) sdf.box(0.5,0.5,self.rect_size.x-1.,self.rect_size.y-1.,8.) sdf.fill_keep(self.color) sdf.stroke(self.border_color,1.) return sdf.result}}
                            View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                gs_modal_title := mod.widgets.robotics.Title{width:Fill text:"全局设置 · 云端与账号"}
                                gs_close := mod.widgets.robotics.HelpBtn{text:"✕"}
                            }
                            mod.widgets.web.Hairline{}
                            gs_status_banner := mod.widgets.robotics.StatusBanner{width:Fill height:Fit padding:Inset{left:8 right:8 top:4 bottom:4} visible:false}
                            View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}
                                gs_preset_local := mod.widgets.robotics.Action{width:Fit text:"本机测试"}
                                gs_preset_lan := mod.widgets.robotics.Action{width:Fit text:"局域网"}
                                gs_preset_https := mod.widgets.robotics.Action{width:Fit text:"公网 HTTPS"}
                            }
                            View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                                gs_url_lbl := mod.widgets.robotics.FieldLabel{width:124 max_lines:1 text:"Cloud URL"}
                                gs_cloud_url_input := mod.widgets.robotics.Input{width:Fill height:34 empty_text:"https://cloud.example.com"}
                            }
                            View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                                gs_local_server_switch := mod.widgets.robotics.Action{width:Fit text:"⚡ 本机测试 Cloud: 关"}
                                gs_btn_test_connection := mod.widgets.robotics.Action{width:Fit text:"测试连接"}
                            }
                            View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                                gs_account_lbl := mod.widgets.robotics.FieldLabel{width:124 max_lines:1 text:"切换账号"}
                                gs_account_pick := mod.widgets.robotics.Pick{width:Fill labels:["选择演示账号…","dora（发布者）","bob（协作者）"]}
                            }
                            gs_privacy_caption := mod.widgets.robotics.Caption{width:Fill max_lines:2 text:"账号密码仅用于换取会话令牌，自定义密码绝不落盘。"}
                            View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                                gs_user_lbl := mod.widgets.robotics.FieldLabel{width:124 max_lines:1 text:"用户名"}
                                gs_username_input := mod.widgets.robotics.Input{width:Fill height:34 empty_text:"dora"}
                            }
                            View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                                gs_pass_lbl := mod.widgets.robotics.FieldLabel{width:124 max_lines:1 text:"密码"}
                                gs_password_input := mod.widgets.robotics.Input{width:Fill height:34 is_password:true empty_text:"密码（仅内存）"}
                            }
                            gs_preset_hint_lbl := mod.widgets.robotics.Caption{width:Fill max_lines:2 text:"默认演示账号：dora / dora123"}
                            View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                gs_btn_login := mod.widgets.robotics.Primary{width:Fill text:"登录"}
                                gs_btn_logout := mod.widgets.robotics.Action{width:Fit text:"退出登录"}
                                gs_btn_reset_session := mod.widgets.robotics.Action{width:Fit text:"重置会话"}
                            }
                        }
                    }
                }
            }
        })
    }
    pub fn create(vm: &mut ScriptVm, lab: Lab) -> Self {
        let value = Self::template(vm);
        Self {
            root: WidgetRef::script_from_value(vm, value),
            lab,
            section: match lab {
                Lab::Training => Section::Task,
                Lab::Scene => Section::Scene,
                Lab::Assembly => Section::Device,
            },
            en: false,
            selections: BTreeMap::new(),
            pickers: BTreeMap::new(),
            fields: BTreeMap::new(),
            drafts: BTreeMap::new(),
            actions: Vec::new(),
            rows: Vec::new(),
            row_signature: String::new(),
            history: Vec::new(),
            history_signature: String::new(),
            selected_job: None,
            active_ids: Vec::new(),
            active_id: None,
            return_section: None,
            return_route: None,
            navigation: None,
            theme: None,
            frame_key: None,
            notice: String::new(),
            built: false,
            notice_error: false,
            cameras: None,
            camera_channels: [true; 3],
            camera_identity: None,
            pending_selection: None,
            reset_before_test: false,
            capture_method: "agent",
            policy_provider: "act",
            full_resume_source: None,
            rl_source: None,
            fixed_example_mode: false,
            diagnostic_episode: None,
            diagnostic_episodes: Vec::new(),
            diagnostic_model: None,
            act_model_draft: None,
            native_rl_model_context: None,
            tool_rows: Vec::new(),
            tool_signature: String::new(),
            confirmation: None,
            confirmation_focus: false,
            module_commands: Vec::new(),
            module_labels: Vec::new(),
            scene_rows: Vec::new(),
            scene_signature: String::new(),
            toast_until: None,
            last_toast: String::new(),
            episode_rows: Vec::new(),
            episode_signature: String::new(),
            selected_episode: None,
            data_generation: 0,
            steps: Vec::new(),
            training_top_tabs: Vec::new(),
            task_breadcrumb_back_btn: None,
            task_scoped_mode: false,
            local_task_modal_open: false,
            local_task_modal_opened: false,
            local_task_modal_editing_ref: None,
            local_task_modal_scene_refs: Vec::new(),
            assembly_primary_tabs: Vec::new(),
            folds: BTreeMap::new(),
            fold_widgets: Vec::new(),
            camera_return: 0,
            camera_geometry: None,
            workflow_native: false,
            workflow_selections: BTreeMap::new(),
            task_selections: BTreeMap::new(),
            task_drafts: BTreeMap::new(),
            toolbar_narrow: None,
            layouts: BTreeMap::new(),
            host_english: None,
            sequence_nodes: Vec::new(),
            sequence_node_signature: String::new(),
            selected_step: 0,
            workflow_panel_open: true,
            layout_section: None,
            recent_submissions: BTreeMap::new(),
            notice_epoch: 0,
            sim_vr_ui: sim_vr::SimVrUi::default(),
            curation_ui: curation_ui::CurationUi::default(),
            scene_editor_ui: scene_editor_ui::SceneEditorUi::default(),
            task_ui: task_ui::TaskUi::default(),
            real_capture_ui: crate::real_teleop_ui::real_capture_panel::RealCaptureUi::default(),
            model_registry_ui: crate::model_registry_ui::ModelRegistryUi::default(),
            assembly_visual: assembly::AssemblyVisualState::default(),
            last_ledger_sig: String::new(),
            dsim_camera_seqs: [0; 3],
            prev_estopped: false,
            help_open: false,
            help_topic: crate::help_cards::HelpTopic::Pico4Pair,
            legacy_footer_open: false,
            legacy_form_open: false,
            debug_vr_open: false,
            pico4_diag_open: false,
            cloud_record_open: false,
            last_dsim_endpoint: "127.0.0.1:18510,18511".into(),
            legacy_footer_toggle: None,
            legacy_form_toggle: None,
            legacy_form_children: Vec::new(),
            inspector_width: None,
            dsim_live_cached: false,
            draft_stable_id: BTreeMap::new(),
            scene_picker_open: false,
            scene_picker_modal_opened: false,
            scene_picker_search: String::new(),
            scene_picker_rows: Vec::new(),
            #[cfg(test)]
            scene_picker_submitted_thumbs: BTreeMap::new(),
            cond_help_btns: Vec::new(),
            param_help_override: None,
            global_settings_open: false,
            global_settings_modal_opened: false,
            cloud_subform_modal_opened: false,
            exec_target_index: 0,
            arp_rollout_supervisor: crate::policy_rollout::ArpLiveRolloutSupervisor::default(),
            cloud_session: crate::cloud_settings::CloudSessionManager::load_default(),
            assembly_env_mode: crate::closed_loop::EnvironmentMode::Sim,
            assembly_enable_readonly_sensors: true,
            last_host_estop_epoch: dorobot_studio_core::whole_body::host_estop_epoch(),
            last_host_estop_clear_epoch: dorobot_studio_core::whole_body::host_estop_clear_epoch(),
            pending_rearm_wait: None,
            runtime: crate::plugin_runtime::PluginRuntimeHandle::shared_live(),
            nexus_view: dorobot_studio_core::ui::nexus::NexusView::default(),
            pending_nexus_intents: Vec::new(),
            pending_backend_intents: Vec::new(),
            nexus_rollout_replaying: false,
            nexus_rollout_video: None,
            nexus_rollout_playback_start: None,
            nexus_rollout_playback_frame: 0,
            nexus_rollout_video_err: None,
            pending_leave_section: None,
            pending_leave_assembly_list: false,
            pending_leave_assembly_tab: None,
            pending_stop_confirmed_leave: None,
            pending_resource_delete: None,
            capture_mode_needs_reconcile: false,
        }
    }
    #[cfg(test)]
    pub(crate) fn set_runtime(&mut self, runtime: crate::plugin_runtime::PluginRuntimeHandle) {
        self.runtime = runtime;
    }
    pub(crate) fn tr<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        if self.en {
            en
        } else {
            zh
        }
    }
    fn sections(&self) -> &'static [Section] {
        match self.lab {
            Lab::Scene => &[Section::Scene],
            Lab::Training => &[
                Section::Task,
                Section::Capture,
                Section::Data,
                Section::Train,
                Section::Models,
                Section::Rl,
            ],
            Lab::Assembly => &[
                Section::Device,
                Section::Scene,
                Section::Task,
                Section::Skill,
                Section::Agent,
                Section::Orchestration,
                Section::Models,
            ],
        }
    }
    pub(crate) fn selected(&self, kind: Kind) -> Option<ResourceRef> {
        self.selections.get(&kind).cloned()
    }
    fn model_section(&self) -> bool {
        self.section == Section::Models
            || (self.lab == Lab::Assembly && self.section == Section::Skill)
    }
    pub(crate) fn column(&self, cx: &mut Cx) -> WidgetRef {
        cx.with_vm(|vm| {
            let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down spacing:6}});
            WidgetRef::script_from_value(vm,value)
        })
    }
    fn clear_feedback(&mut self, cx: &mut Cx) {
        self.notice_epoch = self.notice_epoch.wrapping_add(1);
        self.notice.clear();
        self.notice_error = false;
        self.toast_until = None;
        self.last_toast.clear();
        self.root.label(cx, ids!(robotics_notice)).set_text(cx, "");
        self.root.widget(cx, ids!(robotics_notice)).set_visible(cx, false);
        self.root.tooltip(cx, ids!(robotics_toast)).hide(cx);
    }
    fn submit_job(&mut self, backend: &mut dyn Backend, s: &RoboticsSnapshot, request: JobRequest) {
        self.recent_submissions.insert(
            self.section,
            TrackedSubmission {
                request: request.clone(),
                context: self.selections.clone(),
                generation_floor: s.jobs.values().map(|job| job.generation).max().unwrap_or(0),
                job_id: None,
                notice_epoch: self.notice_epoch,
                last_feedback: None,
                cancel_requested: false,
            },
        );
        backend.dispatch(Intent::Robotics(RoboticsIntent::SubmitJob(request)));
    }
    fn track_existing_job(&mut self, job: &JobRecord) {
        self.recent_submissions.insert(
            self.section,
            TrackedSubmission {
                request: job.request.clone(),
                context: self.selections.clone(),
                generation_floor: job.generation.saturating_sub(1),
                job_id: Some(job.id.clone()),
                notice_epoch: self.notice_epoch,
                last_feedback: None,
                cancel_requested: true,
            },
        );
    }
    fn sync_submission_feedback(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let Some(submission) = self.recent_submissions.get_mut(&self.section) else {
            return;
        };
        if submission.context != self.selections {
            return;
        }
        if submission.job_id.is_none() {
            let expected = serde_json::to_value(&submission.request).ok();
            submission.job_id = s
                .jobs
                .values()
                .filter(|job| {
                    job.generation > submission.generation_floor
                        && serde_json::to_value(&job.request).ok() == expected
                })
                .min_by_key(|job| job.generation)
                .map(|job| job.id.clone());
        }
        let feedback = submission
            .job_id
            .as_ref()
            .and_then(|id| s.jobs.get(id))
            .map(|job| {
                if submission.cancel_requested && !job.phase.terminal() {
                    (
                        format!(
                            "{} · {}\n{}",
                            submitted_operation_title(&job.request, self.en),
                            if self.en {
                                "Cancellation requested · awaiting runtime terminal confirmation"
                            } else {
                                "取消已请求 · 等待运行端确认终态"
                            },
                            short_id(&job.id)
                        ),
                        false,
                    )
                } else {
                    submitted_job_feedback(job, s, self.en)
                }
            })
            .unwrap_or_else(|| {
                (
                    format!(
                        "{} · {}",
                        submitted_operation_title(&submission.request, self.en),
                        if self.en {
                            "Awaiting a matching job receipt; outcome unconfirmed"
                        } else {
                            "等待匹配作业回执 · 结果尚未确认"
                        }
                    ),
                    false,
                )
            });
        if self.notice_epoch != submission.notice_epoch && !self.notice.is_empty() {
            return;
        }
        if submission.last_feedback.as_ref() != Some(&feedback) || self.notice.is_empty() {
            submission.last_feedback = Some(feedback.clone());
            self.notice = feedback.0;
            self.notice_error = feedback.1;
            self.toast_until = None;
            self.last_toast.clear();
            self.root.tooltip(cx, ids!(robotics_toast)).hide(cx);
        }
    }
    fn close_compact_drawer(&self, cx: &mut Cx) {
        if self.root.area().clipped_rect(cx).size.x < 1152. {
            self.root
                .widget(cx, ids!(robotics_drawer))
                .set_visible(cx, false);
        }
    }
    fn sync_field_groups(&self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if !matches!(
            self.section,
            Section::Task
                | Section::Skill
                | Section::Agent
                | Section::Orchestration
                | Section::Device
                | Section::Scene
        ) {
            return;
        }
        let existing = self.selected_record(s).is_some();
        let form = self.root.widget(cx, ids!(robotics_form));
        let edit_card = self.root.widget(cx, ids!(assembly_ledger_edit_body));
        let base_parent = if !edit_card.is_empty() {
            &edit_card
        } else {
            &form
        };
        let advanced = self.root.widget(cx, ids!(robotics_advanced));
        for key in ["id", "name", "description"] {
            let id = LiveId::from_str(&format!("robotics_field_row_{key}"));
            let target = if existing { &advanced } else { base_parent };
            if target
                .borrow::<View>()
                .is_some_and(|view| view.children.iter().any(|(child, _)| *child == id))
            {
                continue;
            }
            let row = self.root.widget(cx, &[id]);
            if row.is_empty() {
                continue;
            }
            for parent in [&form, &edit_card, &advanced] {
                if parent.is_empty() {
                    continue;
                }
                if let Some(mut view) = parent.borrow_mut::<View>() {
                    view.children.retain(|(child, _)| *child != id);
                }
            }
            if let Some(mut view) = target.borrow_mut::<View>() {
                let at = if existing {
                    view.children.len()
                } else {
                    view.children
                        .iter()
                        .position(|(id, _)| {
                            *id == live_id!(robotics_field_row_device)
                                || *id == live_id!(robotics_advanced_toggle)
                        })
                        .unwrap_or(view.children.len())
                };
                view.children.insert(at, (id, row));
            }
            cx.widget_tree_mark_dirty(target.widget_uid());
        }
        if self.section == Section::Skill {
            if let Some(skill) = self
                .selected(Kind::Skill)
                .and_then(|r| s.resources.skill_instances.get(&r.key()))
            {
                let status = format!(
                    "{} · v{} · {}",
                    skill.meta.name,
                    skill.meta.reference.version,
                    if s.loaded_skills.contains_key(&skill.meta.reference.key()) {
                        self.tr("资源已加载", "Resources loaded")
                    } else if s.resources.skill_is_enabled(&skill.meta.reference) {
                        self.tr("已启用 · 待加载", "Enabled · awaiting resources")
                    } else {
                        self.tr("未启用", "Disabled")
                    }
                );
                self.root
                    .label(cx, ids!(robotics_assembly_status))
                    .set_text(cx, &status);
            }
        }
        if self.section == Section::Orchestration {
            let id = live_id!(robotics_assembly_sequence_help);
            let details = self.root.widget(cx, ids!(robotics_details_group));
            if !details
                .borrow::<View>()
                .is_some_and(|view| view.children.iter().any(|(child, _)| *child == id))
            {
                let help = self.root.widget(cx, &[id]);
                if !help.is_empty() {
                    for parent in [&form, &edit_card] {
                        if !parent.is_empty() {
                            if let Some(mut view) = parent.borrow_mut::<View>() {
                                view.children.retain(|(child, _)| *child != id);
                            }
                        }
                    }
                    Self::append(cx, &details, "robotics_assembly_sequence_help", help);
                }
            }
        }
    }
    fn business_job<'a>(&self, s: &'a RoboticsSnapshot) -> Option<&'a JobRecord> {
        s.jobs
            .values()
            .filter(|job| {
                job.request.scene == self.selected(Kind::Scene)
                    && match self.section {
                        Section::Agent => {
                            matches!(
                                job.request.operation,
                                JobOperation::TestAgent | JobOperation::ValidateAgent
                            ) && job.request.agent.is_some()
                                && job.request.agent == self.selected(Kind::Agent)
                                && job.request.task == self.selected(Kind::Task)
                        }
                        Section::Orchestration => {
                            matches!(
                                job.request.operation,
                                JobOperation::RunOrchestration
                                    | JobOperation::ValidateOrchestration
                            ) && job.request.orchestration.is_some()
                                && job.request.orchestration == self.selected(Kind::Orchestration)
                        }
                        _ => false,
                    }
            })
            .max_by_key(|job| job.generation)
    }
    fn sync_business_panel(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let job = self.business_job(s);
        let hide_empty_dsim = self.dsim_live_cached && job.is_none() && self.sequence_nodes.is_empty();
        let visible = self.lab == Lab::Assembly
            && matches!(self.section, Section::Agent | Section::Orchestration)
            && !hide_empty_dsim;
        self.root
            .widget(cx, ids!(robotics_workflow_panel))
            .set_visible(cx, visible);
        if !visible {
            return;
        }
        self.root
            .widget(cx, ids!(robotics_workflow_body))
            .set_visible(cx, self.workflow_panel_open);
        self.root
            .button(cx, ids!(robotics_workflow_toggle))
            .set_text(
                cx,
                if job.is_some_and(|job| !job.phase.terminal()) {
                    self.tr("本次执行", "Current execution")
                } else {
                    self.tr("最近执行 / 实测结果", "Latest execution / measurements")
                },
            );
        let summary = job
            .map(|job| {
                format!(
                    "{} · {}\n{}",
                    short_id(&job.id),
                    if matches!(
                        job.request.operation,
                        JobOperation::ValidateAgent | JobOperation::ValidateOrchestration
                    ) {
                        self.tr(
                            "配置校验 · 业务尚未执行",
                            "Configuration validation · business not executed",
                        )
                    } else {
                        assembly::outcome(job, self.en)
                    },
                    if job.request.operation == JobOperation::TestAgent {
                        format!(
                            "{}\n{}",
                            if job.phase.terminal() {
                                self.tr(
                                    "该作业结果 · 不改变当前现场",
                                    "Job result · current scene unchanged",
                                )
                            } else {
                                self.tr("该作业观测", "Job observations")
                            },
                            agent_measurement_summary(job, self.en)
                        )
                    } else {
                        self.tr(
                            "该作业结果 · 不改变当前现场",
                            "Job result · current scene unchanged",
                        )
                        .into()
                    }
                )
            })
            .unwrap_or_else(|| {
                self.tr(
                    "当前配置尚无调用或测量结果。",
                    "No call or measurement for this configuration yet.",
                )
                .into()
            });
        self.root
            .label(cx, ids!(robotics_workflow_summary))
            .set_text(cx, &summary);
        self.root
            .label(cx, ids!(robotics_assembly_report))
            .set_text(cx, &summary);
        let trace_text = if self.section == Section::Agent {
            job.map(|j| assembly::format_agent_trace_receipts(j, self.en))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let trace_lbl = self.root.label(cx, ids!(robotics_agent_trace_receipts));
        trace_lbl.set_text(cx, &trace_text);
        trace_lbl.set_visible(cx, !trace_text.is_empty());
        let cancel_btn = self.root.button(cx, ids!(robotics_assembly_cancel_btn));
        cancel_btn.set_text(cx, self.tr("取消运行", "Cancel run"));
        cancel_btn.set_visible(cx, job.is_some_and(|j| !j.phase.terminal()));
        if self.section != Section::Orchestration {
            self.root
                .widget(cx, ids!(robotics_sequence_nodes))
                .set_visible(cx, false);
            return;
        }
        self.root
            .widget(cx, ids!(robotics_sequence_nodes))
            .set_visible(cx, true);
        let steps: Vec<OrchestrationStep> = self.parse("steps").unwrap_or_default();
        self.selected_step = self.selected_step.min(steps.len().saturating_sub(1));
        for index in 0..steps.len() {
            self.root
                .widget(
                    cx,
                    &[LiveId::from_str(&format!("assembly_step_editor_{index}"))],
                )
                .set_visible(cx, index == self.selected_step);
        }
        let signature = format!(
            "{}|{:?}|{}|{}",
            self.input("steps"),
            job.map(|job| (&job.id, &job.phase, &job.evidence)),
            self.selected_step,
            self.en
        );
        if signature == self.sequence_node_signature {
            return;
        }
        self.sequence_node_signature = signature;
        self.sequence_nodes.clear();
        let parent = self.root.widget(cx, ids!(robotics_sequence_nodes));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear();
        }
        for (index, step) in steps.iter().enumerate() {
            let name = s
                .resources
                .skill_instances
                .get(&step.skill.key())
                .map(|skill| skill.meta.name.as_str())
                .unwrap_or("Missing skill");
            let measured = job
                .and_then(|job| job.evidence["steps"].as_array())
                .and_then(|rows| rows.get(index));
            let state = match measured
                .and_then(|row| row["evidence"]["assessment"]["success"].as_bool())
            {
                Some(true) => self.tr("实测成功", "Measured success"),
                Some(false) => self.tr("实测未达标", "Measured unmet"),
                None if measured.is_some() => self.tr("已有回执 · 未评估", "Receipt · unassessed"),
                _ => self.tr("待执行", "Pending"),
            };
            let node=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Disclosure{width:Fill}});WidgetRef::script_from_value(vm,value)});
            node.set_text(cx, &format!("{} → {} · {}", index + 1, name, state));
            Self::append(
                cx,
                &parent,
                &format!("robotics_sequence_node_{index}"),
                node.clone(),
            );
            self.sequence_nodes.push((node, index));
        }
        self.theme = None;
    }
    fn apply_toolbar(&mut self, cx: &mut Cx, width: f64) {
        let narrow = width > 0. && width < 740.;
        if self.toolbar_narrow == Some(narrow) {
            return;
        }
        self.toolbar_narrow = Some(narrow);
        let mut toolbar = self.root.widget(cx, ids!(robotics_toolbar));
        let mut right = self.root.widget(cx, ids!(robotics_toolbar_right));
        let flow = if narrow { Flow::Down } else { Flow::right() };
        script_apply_eval!(cx,toolbar,{flow:#(flow)});
        if narrow {
            script_apply_eval!(cx,right,{width:mod.prelude.widgets.Fill});
        } else {
            script_apply_eval!(cx,right,{width:mod.prelude.widgets.Fit});
        }
    }
    fn assembly_primary_tab_index(&self) -> u8 {
        if self.assembly_visual.legacy_advanced_mode {
            2
        } else if matches!(
            self.assembly_visual.project_view_mode,
            assembly::AssemblyViewMode::ProjectWorkspace { .. }
        ) {
            1
        } else {
            0
        }
    }
    fn assembly_ledger_content_sig(s: &RoboticsSnapshot, section: Section) -> String {
        let mut out = format!("{section:?}:");
        match section {
            Section::Skill => {
                for (k, v) in &s.resources.skill_instances {
                    out.push_str(k);
                    out.push('=');
                    out.push_str(&v.meta.name);
                    out.push(';');
                }
            }
            Section::Orchestration => {
                for (k, v) in &s.resources.orchestrations {
                    out.push_str(k);
                    out.push('=');
                    out.push_str(&v.meta.name);
                    out.push(';');
                }
            }
            _ => {
                for (k, v) in &s.resources.agents {
                    out.push_str(k);
                    out.push('=');
                    out.push_str(&v.meta.name);
                    out.push(';');
                }
            }
        }
        out
    }
    fn apply_assembly_primary_tab(&mut self, cx: &mut Cx, s: &RoboticsSnapshot, tab: u8) {
        self.assembly_visual.invalidate_activation();
        match tab {
            0 => {
                self.assembly_visual.legacy_advanced_mode = false;
                self.section = Section::Device;
                self.assembly_visual.project_view_mode = assembly::AssemblyViewMode::ProjectList;
                self.assembly_visual.proj_list_sig.clear();
                self.build(cx, s);
            }
            1 => {
                let target = self
                    .assembly_visual
                    .editing_project_ref()
                    .filter(|r| s.resources.assembly_projects.contains_key(&r.key()))
                    .or_else(|| {
                        s.resources
                            .assembly_projects
                            .get("g1-wholebody-warehouse-octos@1")
                            .map(|p| p.meta.reference.clone())
                    })
                    .or_else(|| {
                        s.resources
                            .assembly_projects
                            .values()
                            .next()
                            .map(|p| p.meta.reference.clone())
                    });
                if let Some(project) = target {
                    self.assembly_visual.legacy_advanced_mode = false;
                    self.section = Section::Device;
                    self.assembly_visual.project_view_mode =
                        assembly::AssemblyViewMode::ProjectWorkspace { project };
                    self.build(cx, s);
                } else {
                    self.notice = self
                        .tr(
                            "请先新建或选择一个装配项目。",
                            "Create or select an assembly project first.",
                        )
                        .into();
                    self.notice_error = false;
                    self.restore_control_selection(cx);
                }
            }
            _ => {
                self.assembly_visual.legacy_advanced_mode = true;
                if self.section == Section::Device {
                    self.section = Section::Skill;
                }
                self.build(cx, s);
            }
        }
    }
    fn restore_control_selection(&self, cx: &mut Cx) {
        if self.lab == Lab::Assembly {
            let active_tab = self.assembly_primary_tab_index();
            for (button, idx) in &self.assembly_primary_tabs {
                let mut button = button.clone();
                let on = if *idx == active_tab { 1. } else { 0. };
                script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
            }
        }
        for (button, section) in &self.steps {
            let mut button = button.clone();
            let on = if *section == self.section { 1. } else { 0. };
            script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
        for (index, (button, _)) in self.fold_widgets.iter().enumerate() {
            let mut button = button.clone();
            let on = if self
                .folds
                .get(&self.section)
                .is_some_and(|state| state[index])
            {
                1.
            } else {
                0.
            };
            script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
        for (button, reference) in &self.rows {
            let mut button = button.clone();
            let on = if self.selected(self.section.resource()).as_ref() == Some(reference) {
                1.
            } else {
                0.
            };
            script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
        for (button, index) in &self.sequence_nodes {
            let mut button = button.clone();
            let on = if *index == self.selected_step { 1. } else { 0. };
            script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
    }
    fn advanced_field(section: Section, key: &str) -> bool {
        matches!(
            key,
            "id" | "release_id"
                | "instance_id"
                | "call_schema"
                | "contract"
                | "configuration"
                | "layout"
                | "props"
                | "preconditions"
                | "observables"
                | "timeout_sim_s"
                | "xy_tolerance_mm"
                | "minimum_lift_mm"
                | "continuous_stable_s"
                | "maximum_penetration_mm"
                | "recipe"
                | "episode_selection"
                | "tools"
                | "rules"
                | "bindings"
                | "template"
                | "native_operation"
                | "microbatch_size"
                | "seed"
                | "credential_env"
                | "provider"
                | "system_prompt"
                | "command"
        ) || (key == "path" && section != Section::Data)
            || (key == "steps" && section == Section::Orchestration)
    }
    fn id_prefix_for_section(section: Section) -> Option<crate::stable_id::ResourceIdPrefix> {
        use crate::stable_id::ResourceIdPrefix;
        match section {
            Section::Device => Some(ResourceIdPrefix::Robot),
            Section::Scene => Some(ResourceIdPrefix::Scene),
            Section::Task => Some(ResourceIdPrefix::Task),
            Section::Data => Some(ResourceIdPrefix::Dataset),
            Section::Models => Some(ResourceIdPrefix::Model),
            Section::Skill => Some(ResourceIdPrefix::Skill),
            _ => None,
        }
    }
    fn active_or_minted_stable_id(&mut self, name_hint: &str) -> Option<String> {
        let prefix = Self::id_prefix_for_section(self.section)?;
        if let Some(sel) = self.selected(self.section.resource()) {
            return Some(sel.id.clone());
        }
        let id = self
            .draft_stable_id
            .entry(self.section)
            .or_insert_with(|| crate::stable_id::generate_stable_id(prefix, name_hint))
            .clone();
        Some(id)
    }
    pub(crate) fn refresh_stable_id_badge(&mut self, cx: &mut Cx) {
        let badge = self.root.widget(cx, ids!(robotics_stable_id_badge));
        if badge.is_empty() {
            return;
        }
        if let Some(stable_id) = self.active_or_minted_stable_id("") {
            let ver_tag = self
                .selected(self.section.resource())
                .map(|r| format!("{stable_id}@{}", r.version))
                .unwrap_or_else(|| format!("{stable_id} {}", self.tr("(草稿)", "(Draft)")));
            let badge_txt = if self.en {
                format!("ID: {ver_tag}")
            } else {
                format!("唯一 ID: {ver_tag}")
            };
            badge.as_label().set_text(cx, &badge_txt);
        }
    }
    /// Wave 3 (T02–T07): Reorganize already-built `Section::Rl` form widgets into a
    /// `1280px` centered `7:5` dual-card layout without changing any `LiveId`, field,
    /// picker, command wiring, or hidden `robotics_field_rl_mode` state.
    fn arrange_rl_dual_cards(&self, cx: &mut Cx, parent: &WidgetRef) {
        let mut items: Vec<(LiveId, WidgetRef)> = if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.drain(..).collect()
        } else {
            return;
        };
        let mut take_id = |target: LiveId| -> Option<WidgetRef> {
            let pos = items.iter().position(|(id, _)| *id == target)?;
            Some(items.remove(pos).1)
        };
        let make_row = |cx: &mut Cx, spacing: f64| -> WidgetRef {
            cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:#(spacing) align:Align{y:0.0}}
                });
                WidgetRef::script_from_value(vm, v)
            })
        };
        let make_col = |cx: &mut Cx, spacing: f64| -> WidgetRef {
            cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Down spacing:#(spacing)}
                });
                WidgetRef::script_from_value(vm, v)
            })
        };

        let light = style::theme_key(cx, &self.root).0;
        let (outer, inner) = crate::web_kit::make_centered_frame(cx, 1280.0, 24.0);
        let split = make_row(cx, 20.0);
        let left_card = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Card{
                    width:Fill{weight:7.0} height:Fit flow:Down
                    padding:Inset{left:20.0 right:20.0 top:20.0 bottom:20.0} spacing:12.0
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        let right_card = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Card{
                    width:Fill{weight:5.0} height:Fit flow:Down
                    padding:Inset{left:20.0 right:20.0 top:20.0 bottom:20.0} spacing:12.0
                }
            });
            WidgetRef::script_from_value(vm, v)
        });

        // 2×2 picker grid (Scene + Task, Device + Model).
        for (row_idx, pair) in [(Kind::Scene, Kind::Task), (Kind::Device, Kind::Model)].iter().enumerate() {
            let row = make_row(cx, 12.0);
            for kind in [pair.0, pair.1] {
                let cell = make_col(cx, 4.0);
                let lbl_id = LiveId::from_str(&format!("robotics_pick_label_{kind:?}"));
                let pick_id = LiveId::from_str(&format!("robotics_pick_{kind:?}"));
                if let Some(w) = take_id(lbl_id) {
                    Self::append(cx, &cell, &format!("robotics_pick_label_{kind:?}"), w);
                }
                if let Some(w) = take_id(pick_id) {
                    Self::append(cx, &cell, &format!("robotics_pick_{kind:?}"), w);
                }
                Self::append(cx, &row, &format!("rl_pick_cell_{kind:?}"), cell);
            }
            Self::append(cx, &left_card, &format!("rl_pick_row_{row_idx}"), row);
        }

        // Task conditions wrapped in a subtle strip.
        if let Some(cond) = take_id(live_id!(robotics_task_conditions)) {
            let strip = style::make_web_subcard(cx, light);
            Self::append(cx, &strip, "robotics_task_conditions", cond);
            Self::append(cx, &left_card, "rl_conditions_card", strip);
        }

        // Iterations & schedule horizon side-by-side.
        let param_row = make_row(cx, 12.0);
        for (name, id) in [
            ("robotics_field_row_iterations", live_id!(robotics_field_row_iterations)),
            ("robotics_field_row_schedule_horizon", live_id!(robotics_field_row_schedule_horizon)),
        ] {
            if let Some(w) = take_id(id) {
                Self::append(cx, &param_row, name, w);
            }
        }
        Self::append(cx, &left_card, "rl_param_row", param_row);

        // Initialization mode (keeps hidden `robotics_field_rl_mode` intact inside row).
        if let Some(w) = take_id(live_id!(robotics_field_row_rl_mode)) {
            Self::append(cx, &left_card, "robotics_field_row_rl_mode", w);
        }
        if let Some(w) = take_id(live_id!(robotics_reset_before_test)) {
            Self::append(cx, &left_card, "robotics_reset_before_test", w);
        }
        if let Some(seeds) = take_id(live_id!(robotics_field_row_seeds)) {
            if let Some(mut field_w) = self.fields.get("seeds").cloned() {
                script_apply_eval!(cx, field_w, { height: 108 });
            }
            Self::append(cx, &left_card, "robotics_field_row_seeds", seeds);
        }
        if let Some(w) = take_id(live_id!(robotics_field_row_device)) {
            Self::append(cx, &left_card, "robotics_field_row_device", w);
        }

        // Right card: native device status strip + non-primary commands + fold groups.
        if let Some(status) = take_id(live_id!(robotics_native_device_status)) {
            let strip = style::make_web_subcard(cx, light);
            Self::append(cx, &strip, "robotics_native_device_status", status);
            Self::append(cx, &right_card, "rl_device_status_card", strip);
        }
        let mut right_items = Vec::new();
        let mut fold_ids = Vec::new();
        for name in [
            "robotics_advanced_toggle",
            "robotics_advanced",
            "robotics_more_toggle",
            "robotics_more",
            "robotics_details_group_toggle",
            "robotics_details_group",
        ] {
            if let Some(w) = take_id(LiveId::from_str(name)) {
                fold_ids.push((name, w));
            }
        }
        let leftover = std::mem::take(&mut items);
        for (id, w) in leftover {
            let s = format!("{id}");
            if s.starts_with("robotics_command_") || s == "robotics_return" {
                right_items.push((id, w));
            } else {
                // Keep any other RL field (e.g. command doc) safely in left card.
                style::append_web_child(cx, &left_card, id, w);
            }
        }
        for (id, w) in right_items {
            style::append_web_child(cx, &right_card, id, w);
        }
        for (name, w) in fold_ids {
            Self::append(cx, &right_card, name, w);
        }

        Self::append(cx, &split, "rl_config_card", left_card);
        Self::append(cx, &split, "rl_side_card", right_card);
        Self::append(cx, &inner, "rl_main_split", split);
        style::append_web_child(cx, parent, live_id!(rl_centered_frame), outer);
    }

    /// Wave 4 (A04/A05): Wrap ledger edit controls (`children[2..]`) in a centered
    /// `1280px` embedded `Card` while preserving `assembly_ledger_hdr` (`[0]`) and
    /// `assembly_ledger_table` (`[1]`) as the first two direct children of `robotics_form`.
    fn arrange_assembly_ledger_edit_card(&self, cx: &mut Cx, parent: &WidgetRef) {
        let mut items: Vec<(LiveId, WidgetRef)> = if let Some(mut view) = parent.borrow_mut::<View>() {
            if view.children.len() <= 2
                || view.children[0].0 != live_id!(assembly_ledger_hdr)
                || view.children[1].0 != live_id!(assembly_ledger_table)
            {
                return;
            }
            view.children.drain(2..).collect()
        } else {
            return;
        };
        let light = style::theme_key(cx, &self.root).0;
        let edit_card = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Card{
                    width:Fill{max:1280.0} height:Fit flow:Down
                    padding:Inset{left:20.0 right:20.0 top:18.0 bottom:18.0} spacing:0.0
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        let edit_body = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Down spacing:10.0}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let make_row = |cx: &mut Cx, spacing: f64| -> WidgetRef {
            cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:#(spacing) align:Align{y:0.0}}
                });
                WidgetRef::script_from_value(vm, v)
            })
        };
        let make_col = |cx: &mut Cx, spacing: f64| -> WidgetRef {
            cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Down spacing:#(spacing)}
                });
                WidgetRef::script_from_value(vm, v)
            })
        };
        if let Some(pos) = items.iter().position(|(id, _)| *id == live_id!(robotics_stable_id_row)) {
            let (id, w) = items.remove(pos);
            style::append_web_child(cx, &edit_body, id, w);
            let hl = crate::web_kit::make_web_hairline(cx, light);
            Self::append(cx, &edit_body, "assembly_ledger_edit_hl", hl);
        }
        let mut picker_pairs: Vec<(LiveId, WidgetRef, Option<(LiveId, WidgetRef)>)> = Vec::new();
        let mut remaining: Vec<(LiveId, WidgetRef)> = Vec::new();
        for (id, w) in items {
            let id_str = format!("{id}");
            if let Some(suffix) = id_str.strip_prefix("robotics_pick_label_") {
                let pick_id = LiveId::from_str(&format!("robotics_pick_{suffix}"));
                picker_pairs.push((id, w, Some((pick_id, WidgetRef::empty()))));
            } else if id_str.starts_with("robotics_pick_") {
                if let Some(slot) = picker_pairs
                    .iter_mut()
                    .find(|(_, _, p)| p.as_ref().is_some_and(|(pid, pw)| *pid == id && pw.is_empty()))
                {
                    slot.2 = Some((id, w));
                } else {
                    remaining.push((id, w));
                }
            } else {
                remaining.push((id, w));
            }
        }
        if !picker_pairs.is_empty() {
            for (row_idx, chunk) in picker_pairs.chunks(2).enumerate() {
                let row = make_row(cx, 12.0);
                for (cell_idx, (lbl_id, lbl_w, pick_opt)) in chunk.iter().enumerate() {
                    let cell = make_col(cx, 4.0);
                    style::append_web_child(cx, &cell, *lbl_id, lbl_w.clone());
                    if let Some((pid, pw)) = pick_opt {
                        if !pw.is_empty() {
                            style::append_web_child(cx, &cell, *pid, pw.clone());
                        }
                    }
                    Self::append(cx, &row, &format!("ledger_pick_cell_{row_idx}_{cell_idx}"), cell);
                }
                Self::append(cx, &edit_body, &format!("ledger_pick_row_{row_idx}"), row);
            }
        }
        for (id, w) in remaining {
            style::append_web_child(cx, &edit_body, id, w);
        }
        Self::append(cx, &edit_card, "assembly_ledger_edit_body", edit_body);
        Self::append(cx, parent, "assembly_ledger_edit_card", edit_card);
    }

    fn sync_primary_footer_layout(&self, cx: &mut Cx) {
        let compact_primary = self.section == Section::Rl
            || (self.lab == Lab::Assembly && self.assembly_visual.legacy_advanced_mode);
        let mut primary = self.root.widget(cx, ids!(robotics_primary));
        let mut footer = self.root.widget(cx, ids!(robotics_legacy_footer));
        let mut notice = self.root.widget(cx, ids!(robotics_notice));
        let is_fit = matches!(
            primary.borrow_mut::<Button>().map(|mut b| b.walk(cx).width),
            Some(Size::Fit { .. })
        );
        if !primary.is_empty() && !footer.is_empty() && (compact_primary != is_fit) {
            let w = if compact_primary {
                Size::fit()
            } else {
                Size::fill()
            };
            if compact_primary {
                script_apply_eval!(cx, primary, { width: #(w) min_width: 148 height: 34 min_height: 34 padding: mod.turtle.Inset{left: 18 right: 18 top: 0 bottom: 0} });
                script_apply_eval!(cx, footer, { padding: mod.turtle.Inset{left: 24 right: 24 top: 4 bottom: 4} });
                if !notice.is_empty() {
                    script_apply_eval!(cx, notice, { padding: mod.turtle.Inset{left: 24 right: 24 top: 0 bottom: 0} });
                }
            } else {
                script_apply_eval!(cx, primary, { width: #(w) min_width: 32 height: 32 min_height: 32 padding: mod.turtle.Inset{left: 12 right: 12 top: 0 bottom: 0} });
                script_apply_eval!(cx, footer, { padding: mod.turtle.Inset{left: 0 right: 0 top: 0 bottom: 0} });
                if !notice.is_empty() {
                    script_apply_eval!(cx, notice, { padding: mod.turtle.Inset{left: 0 right: 0 top: 0 bottom: 0} });
                }
            }
        }
    }

    fn mount_fold(
        &mut self,
        cx: &mut Cx,
        parent: &WidgetRef,
        index: usize,
        id: &str,
        title: &str,
        content: WidgetRef,
    ) {
        let button=cx.with_vm(|vm| {
            let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Disclosure{width:Fill}});
            WidgetRef::script_from_value(vm,value)
        });
        let open = self
            .folds
            .get(&self.section)
            .is_some_and(|state| state[index]);
        button.set_text(cx, &format!("{} {title}", if open { "▾" } else { "▸" }));
        Self::append(cx, parent, &format!("{id}_toggle"), button.clone());
        content.set_visible(cx, open);
        Self::append(cx, parent, id, content.clone());
        self.fold_widgets.push((button, content));
    }
    fn build_steps(&mut self, cx: &mut Cx) {
        let primary_parent = self.root.widget(cx, ids!(robotics_steps));
        style::clear_web_children(cx, &primary_parent);
        let sub_parent = self.root.widget(cx, ids!(robotics_substeps));
        style::clear_web_children(cx, &sub_parent);
        self.steps.clear();
        self.training_top_tabs.clear();
        self.task_breadcrumb_back_btn = None;
        self.assembly_primary_tabs.clear();
        let is_assembly = self.lab == Lab::Assembly;
        let is_training = self.lab == Lab::Training;
        let show_substeps = (is_assembly && self.assembly_visual.legacy_advanced_mode)
            || (is_training && self.task_scoped_mode);
        sub_parent.set_visible(cx, show_substeps);
        let compact_training_rail = is_training && !self.task_scoped_mode;
        {
            let mut steps_w = primary_parent.clone();
            if compact_training_rail {
                script_apply_eval!(cx, steps_w, { width: mod.prelude.widgets.Fit });
            } else {
                script_apply_eval!(cx, steps_w, { width: mod.prelude.widgets.Fill });
            }
        }
        if is_training {
            if !self.task_scoped_mode {
                let active_top = if self.section == Section::Rl { 1u8 } else { 0u8 };
                for (idx, (zh, en)) in [("任务列表", "Tasks"), ("强化学习", "RL")]
                    .iter()
                    .enumerate()
                {
                    let tab_idx = idx as u8;
                    let widget = cx.with_vm(|vm| {
                        let value = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            mod.widgets.robotics.PluginPrimaryTab{width:Fit height:32 min_height:32 padding:Inset{left:12 right:12 top:0 bottom:0}}
                        });
                        WidgetRef::script_from_value(vm, value)
                    });
                    widget.set_text(cx, self.tr(zh, en));
                    let on = if tab_idx == active_top { 1. } else { 0. };
                    let mut styled = widget.clone();
                    script_apply_eval!(cx, styled, {draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
                    Self::append(
                        cx,
                        &primary_parent,
                        &format!("robotics_training_tab_{tab_idx}"),
                        widget.clone(),
                    );
                    self.training_top_tabs.push((widget, tab_idx));
                }
            } else {
                let light = style::theme_key(cx, &self.root).0;
                let bar = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.ContextBreadcrumbBar{}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let back = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.Action{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                back.set_text(cx, self.tr("← 返回任务列表", "← Back to Tasks"));
                Self::append(cx, &bar, "task_breadcrumb_back", back.clone());
                self.task_breadcrumb_back_btn = Some(back);
                let div = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.GroupDivider{}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                Self::append(cx, &bar, "task_breadcrumb_div", div);
                let task_label = self
                    .selected(Kind::Task)
                    .map(|r| {
                        format!(
                            "{} {}",
                            self.tr("当前任务：", "Current Task: "),
                            r.key()
                        )
                    })
                    .unwrap_or_else(|| self.tr("当前任务：未选择", "Current Task: None").into());
                let title = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.Title{width:Fit max_lines:1 text:""}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                title.set_text(cx, &task_label);
                Self::append(cx, &bar, "task_breadcrumb_title", title);
                if let Some(tref) = self.selected(Kind::Task) {
                    let chip = cx.with_vm(|vm| {
                        let v = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            mod.widgets.robotics.StatusChip{}
                        });
                        WidgetRef::script_from_value(vm, v)
                    });
                    let mode_tag = if tref.id.contains("_real") || tref.id.contains("-real") {
                        self.tr("实机", "Real")
                    } else {
                        self.tr("仿真", "Sim")
                    };
                    style::set_chip_tone(
                        cx,
                        &chip,
                        &format!("{mode_tag} · v{}", tref.version),
                        light,
                        0,
                    );
                    Self::append(cx, &bar, "task_breadcrumb_chip", chip);
                }
                Self::append(cx, &primary_parent, "task_breadcrumb_bar", bar);
            }
        }
        if is_assembly {
            let active_tab = self.assembly_primary_tab_index();
            for (idx, (zh, en)) in [
                ("装配项目", "Projects"),
                ("全身工作台与 Octos", "Octos Workspace"),
                ("高级资源表单", "Advanced Forms"),
            ]
            .iter()
            .enumerate()
            {
                let tab_idx = idx as u8;
                let widget = cx.with_vm(|vm| {
                    let value = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.PluginPrimaryTab{width:Fit height:30 min_height:30 padding:Inset{left:12 right:12 top:0 bottom:0}}
                    });
                    WidgetRef::script_from_value(vm, value)
                });
                widget.set_text(cx, self.tr(zh, en));
                let on = if tab_idx == active_tab { 1. } else { 0. };
                let mut styled = widget.clone();
                script_apply_eval!(cx,styled,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
                Self::append(
                    cx,
                    &primary_parent,
                    &format!("robotics_assembly_tab_{tab_idx}"),
                    widget.clone(),
                );
                self.assembly_primary_tabs.push((widget, tab_idx));
            }
        }
        let step_parent = if is_assembly || is_training {
            &sub_parent
        } else {
            &primary_parent
        };
        for (index, section) in self.sections().iter().copied().enumerate() {
            let widget = cx.with_vm(|vm| {
                let value = if is_assembly {
                    script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.WorkspaceTab{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}})
                } else {
                    script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.WorkspaceTab{width:Fit padding:Inset{left:6 right:6 top:0 bottom:0}}})
                };
                WidgetRef::script_from_value(vm, value)
            });
            let label = match section {
                Section::Task => self.tr("任务", "Task setup"),
                Section::Capture => self.tr("采集", "Capture"),
                Section::Train => self.tr("策略训练", "Policy"),
                Section::Rl => self.tr("强化学习", "RL"),
                Section::Data => self.tr("数据", "Data"),
                Section::Models => self.tr("模型 / 测试", "Models / test"),
                Section::Device => self.tr("本体", "Body"),
                Section::Scene => self.tr("场景", "Scene"),
                Section::Skill => self.tr("技能", "Skills"),
                Section::Agent => self.tr("智能体", "Agent"),
                Section::Orchestration => self.tr("编排", "Sequence"),
            };
            widget.set_text(cx, label);
            if is_training && self.task_scoped_mode && section == Section::Rl {
                widget.set_visible(cx, false);
            }
            let on = if section == self.section { 1. } else { 0. };
            let mut styled = widget.clone();
            script_apply_eval!(cx,styled,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
            Self::append(
                cx,
                step_parent,
                &format!("robotics_step_{index}"),
                widget.clone(),
            );
            self.steps.push((widget, section));
        }
    }
    fn job_title(&self, s: &RoboticsSnapshot, job: &JobRecord) -> String {
        let op_lbl = localize_job_operation(job.request.operation, self.en);
        job.request
            .task
            .as_ref()
            .and_then(|r| s.resources.tasks.get(&r.key()))
            .map(|t| format!("{} · {op_lbl}", t.meta.name))
            .unwrap_or_else(|| op_lbl.to_string())
    }
    fn restore_workflow(&mut self, native: bool) {
        if self.lab != Lab::Training || native == self.workflow_native {
            return;
        }
        self.workflow_selections
            .insert(self.workflow_native, self.selections.clone());
        self.selections = self
            .workflow_selections
            .get(&native)
            .cloned()
            .unwrap_or_default();
        self.workflow_native = native;
        self.selected_episode = None;
        self.episode_signature.clear();
    }
    fn training_record_visible(
        &self,
        kind: Kind,
        reference: &ResourceRef,
        s: &RoboticsSnapshot,
    ) -> bool {
        if self.lab != Lab::Training {
            return true;
        }
        let task = self
            .selected(Kind::Task)
            .and_then(|r| s.resources.tasks.get(&r.key()));
        match kind {
            Kind::Task => s
                .resources
                .tasks
                .get(&reference.key())
                .is_none_or(|candidate| {
                    self.section == Section::Task
                        || locomotion_task(candidate) == self.workflow_native
                }),
            Kind::Model => s
                .resources
                .models
                .get(&reference.key())
                .is_none_or(|model| {
                    task.is_none_or(|task| {
                        task.contract.incompatibilities(&model.contract).is_empty()
                    }) && matches!(
                        model.contract.robot_profile.as_str(),
                        "zealot-g1-stand23" | "zealot-g1-walk23" | "zealot-g1-walk23-straight"
                    ) == self.workflow_native
                }),
            Kind::Dataset => s
                .resources
                .datasets
                .get(&reference.key())
                .is_none_or(|data| {
                    task.is_none_or(|task| {
                        data.task == task.meta.reference
                            && task.contract.incompatibilities(&data.contract).is_empty()
                    })
                }),
            _ => true,
        }
    }
    fn select(&mut self, kind: Kind, reference: ResourceRef, s: &RoboticsSnapshot) {
        if kind == Kind::Task {
            if let Some(previous) = self
                .selected(Kind::Task)
                .filter(|previous| *previous != reference)
            {
                self.task_selections
                    .insert(previous.key(), self.selections.clone());
                if self.built {
                    self.task_drafts.insert(
                        (self.section, previous.key()),
                        self.fields
                            .iter()
                            .map(|(key, widget)| (key.clone(), widget.text()))
                            .collect(),
                    );
                }
            }
            if let Some(task) = s.resources.tasks.get(&reference.key()) {
                self.restore_workflow(locomotion_task(task));
                let stored = self.task_selections.get(&reference.key());
                for target in [Kind::Model, Kind::Dataset] {
                    if let Some(selected) = stored.and_then(|stored| stored.get(&target)) {
                        self.selections.insert(target, selected.clone());
                    } else {
                        let compatible =
                            self.selected(target).is_none_or(|selected| match target {
                                Kind::Model => {
                                    s.resources
                                        .models
                                        .get(&selected.key())
                                        .is_some_and(|model| {
                                            task.contract
                                                .incompatibilities(&model.contract)
                                                .is_empty()
                                        })
                                }
                                Kind::Dataset => s
                                    .resources
                                    .datasets
                                    .get(&selected.key())
                                    .is_some_and(|data| data.task == reference),
                                _ => true,
                            });
                        if !compatible {
                            self.selections.remove(&target);
                        }
                    }
                }
            }
        }
        if kind == Kind::Dataset && self.selected(Kind::Dataset).as_ref() != Some(&reference) {
            self.selected_episode = None;
            self.episode_signature.clear();
            self.frame_key = None;
            self.cameras = None;
        }
        self.selections.insert(kind, reference.clone());
        self.refresh_rl_source(s);
        if kind == Kind::Skill {
            if let Some(skill) = s.resources.skill_instances.get(&reference.key()) {
                self.selections.insert(Kind::Device, skill.device.clone());
                if let Some(model) = &skill.model {
                    self.selections.insert(Kind::Model, model.clone());
                } else {
                    self.selections.remove(&Kind::Model);
                }
                if let Some(definition) = s.resources.skill_definitions.get(&skill.definition.key())
                {
                    self.select(Kind::Task, definition.task.clone(), s);
                }
            }
        }
        if kind == Kind::Dataset {
            if let Some(dataset) = s.resources.datasets.get(&reference.key()) {
                self.select(Kind::Task, dataset.task.clone(), s);
            }
        }
        let scene = if kind == Kind::Task {
            s.resources
                .tasks
                .get(&reference.key())
                .map(|task| task.scene.clone())
        } else if kind == Kind::Scene {
            Some(reference)
        } else {
            None
        };
        if let Some(scene) = scene {
            if let Some(definition) = s.resources.scenes.get(&scene.key()) {
                self.selections
                    .insert(Kind::Device, definition.principal_device.clone());
            }
            self.selections.insert(Kind::Scene, scene);
        }
    }
    fn required(&self, kind: Kind) -> Result<ResourceRef, String> {
        self.selected(kind)
            .ok_or_else(|| format!("{}: {}", self.tr("请先选择", "Select"), kind.title(self.en)))
    }
    fn form(&self, cx: &mut Cx) -> WidgetRef {
        self.root.widget(cx, ids!(robotics_form))
    }
    pub(crate) fn append(cx: &mut Cx, parent: &WidgetRef, id: &str, child: WidgetRef) {
        let live_id = LiveId::from_str(id);
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.push((live_id, child));
        } else if let Some(mut page) = parent.borrow_mut::<style::RoboticsPage>() {
            page.push_child(live_id, child);
        } else {
            debug_assert!(
                false,
                "RoboticsPanel::append called on unsupported container for child {id}"
            );
        }
        cx.widget_tree_mark_dirty(parent.widget_uid());
        parent.redraw(cx);
    }
    pub(crate) fn label(cx: &mut Cx, parent: &WidgetRef, id: &str, text: &str, caption: bool) -> WidgetRef {
        let widget = cx.with_vm(|vm| {
            let value = if caption {
                script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Caption{width:Fill max_lines:12}})
            } else {
                script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Body{width:Fill max_lines:12}})
            };
            WidgetRef::script_from_value(vm, value)
        });
        widget.set_text(cx, text);
        Self::append(cx, parent, id, widget.clone());
        widget
    }
    fn remember(&mut self) {
        if self.built {
            let draft: BTreeMap<_, _> = self
                .fields
                .iter()
                .map(|(k, v)| (k.clone(), v.text()))
                .collect();
            if let Some(task) = self.selected(Kind::Task) {
                self.task_drafts
                    .insert((self.section, task.key()), draft.clone());
            }
            self.drafts.insert(self.section, draft);
        }
    }
    pub(crate) fn set_field(&self, cx: &mut Cx, key: &str, value: impl ToString) {
        if let Some(widget) = self.fields.get(key) {
            widget.set_text(cx, &value.to_string());
        }
    }
    fn input(&self, key: &str) -> String {
        self.fields
            .get(key)
            .map(WidgetRef::text)
            .unwrap_or_default()
    }
    fn json(&self, key: &str) -> Result<Value, String> {
        serde_json::from_str(&self.input(key)).map_err(|e| format!("{key}: {e}"))
    }
    fn parse<T: DeserializeOwned>(&self, key: &str) -> Result<T, String> {
        serde_json::from_str(&self.input(key)).map_err(|e| format!("{key}: {e}"))
    }
    fn number(&self, key: &str) -> Result<f64, String> {
        let value = self
            .input(key)
            .parse::<f64>()
            .map_err(|_| format!("{key}: {}", self.tr("请输入数字", "Enter a number")))?;
        if !value.is_finite() || value <= 0.0 {
            Err(format!("{key}: > 0"))
        } else {
            Ok(value)
        }
    }
    fn fields_for(&self) -> Vec<Field> {
        let identity = || {
            vec![
                field("id", "唯一 ID", "ID", ""),
                field("name", "名称", "Name", ""),
                field("description", "说明", "Description", ""),
            ]
        };
        let mut out = match self.section {
            Section::Device => {
                let mut v = identity();
                v.extend([
                document("contract","设备合同（固定基座与浮动基座分开）","Device contract (fixed and floating are separate)",serde_json::to_value(crate::presets::contract(ExampleProfile::Woodblock)).unwrap_or_default()),
                document("configuration","本体 / 夹爪 / 传感器配置","Body / grippers / sensors",json!({"template":"g1_fixed_woodblock","cameras":["head","left_wrist","right_wrist"]}))]);
                v
            }
            Section::Scene => {
                let mut v = identity();
                v.extend([field("instance_id","选中实例 ID","Selected instance ID",""),field("position","实例位置 [x,y,z]（m）","Instance position [x,y,z] (m)","[0,0,0]"),field("rotation","实例旋转 [roll,pitch,yaw]（rad）","Instance rotation [roll,pitch,yaw] (rad)","[0,0,0]"),document("layout","实例位姿（不修改设备模板）","Instance transforms (keeps device template)",json!({"environment_id":"g1-nearbench-blocks","observation_profile_id":"nexus-balanced-rgbd-v3","instances":[]})),document("props","道具 / 目标区","Props / target zone",json!({"source":"environment_catalog","objects":[]}))]);
                v
            }
            Section::Task => {
                let mut v = identity();
                v.extend([
                    field(
                        "template",
                        "模板（woodblock / 自定义）",
                        "Template (woodblock / custom)",
                        "woodblock",
                    ),
                    field(
                        "native_operation",
                        "原生动作（留空使用学习模型）",
                        "Native operation (blank for learned model)",
                        "",
                    ),
                    document(
                        "call_schema",
                        "类型化调用输入 schema",
                        "Typed call input schema",
                        json!({"type":"object","properties":{},"additionalProperties":false}),
                    ),
                    document(
                        "preconditions",
                        "前置条件",
                        "Preconditions",
                        json!({"scene_loaded":true,"control_owner":"available"}),
                    ),
                    document(
                        "observables",
                        "完成观测规则（判定使用下列固定阈值）",
                        "Completion rules (assessment uses pinned thresholds below)",
                        crate::presets::measured_completion_rules(),
                    ),
                    field(
                        "timeout_sim_s",
                        "超时（模拟秒）",
                        "Timeout (simulated seconds)",
                        30,
                    ),
                    field("xy_tolerance_mm", "XY 容差（mm）", "XY tolerance (mm)", 30),
                    field("minimum_lift_mm", "最低抬升（mm）", "Minimum lift (mm)", 35),
                    field(
                        "continuous_stable_s",
                        "持续稳定（s）",
                        "Continuous stability (s)",
                        0.3,
                    ),
                    field(
                        "maximum_penetration_mm",
                        "最大穿透（mm）",
                        "Maximum penetration (mm)",
                        2,
                    ),
                    document(
                        "configuration",
                        "模板参数 / 能力要求 / 模型引用",
                        "Template parameters / capability requirements / models",
                        json!({"template":"woodblock","preconditions":{},"model_refs":[]}),
                    ),
                ]);
                v
            }
            Section::Skill => {
                let mut v = identity();
                v.extend([
                    field(
                        "device",
                        "推理设备 cpu / cuda",
                        "Inference device cpu / cuda",
                        "cpu",
                    ),
                    field(
                        "n_action_steps",
                        "每次推理执行步数（留空沿用来源）",
                        "Execution horizon (blank uses source)",
                        "",
                    ),
                    document(
                        "arguments",
                        "类型化调用参数",
                        "Typed invocation arguments",
                        json!({"side":"left","translation":[0.0,0.0,0.0],"rotation":[0.0,0.0,0.0]}),
                    ),
                ]);
                v
            }
            Section::Capture => vec![field(
                "episodes",
                "本次采集片段目标",
                "Episode target for this capture",
                1,
            )],
            Section::Data => vec![
                field(
                    "frame",
                    "浏览帧（从 0 开始）",
                    "Review frame (zero-based)",
                    0,
                ),
                field("title", "发布版本名称", "Published release title", ""),
                field(
                    "release_id",
                    "发布版本 ID（留空自动解析唯一版本）",
                    "Release ID (blank resolves a unique version)",
                    "",
                ),
                field("id", "导入数据唯一 ID", "Imported dataset ID", ""),
                field("path", "数据目录", "Dataset directory", ""),
                document(
                    "episode_selection",
                    "片段筛选 / 排除（清理追加审阅版本）",
                    "Episode selection / exclusions (clean appends review versions)",
                    json!({"include":[],"exclude":[]}),
                ),
            ],
            Section::Train => vec![
                field(
                    "steps",
                    "新增优化器更新数",
                    "Additional optimizer updates",
                    1000,
                ),
                field("batch_size", "总批大小", "Effective batch size", 4),
                field(
                    "microbatch_size",
                    "微批量（梯度累积；≤总批大小）",
                    "Microbatch (gradient accumulation; ≤ effective batch)",
                    1,
                ),
                field(
                    "device",
                    "计算设备 auto / cpu / cuda / mps",
                    "Compute device: auto / cpu / cuda / mps",
                    "auto",
                ),
                field("seed", "种子", "Seed", 1),
                document(
                    "recipe",
                    "其他训练参数（续训来源使用上方明确选项）",
                    "Other training parameters (use the explicit resume option above)",
                    json!({}),
                ),
            ],
            Section::Rl => vec![
                field("rl_mode", "训练方式", "Training initialization", ""),
                field(
                    "iterations",
                    "新增优化迭代（1–500）",
                    "Additional optimizer iterations (1–500)",
                    1,
                ),
                field(
                    "schedule_horizon",
                    "完整学习率计划终点（≤500）",
                    "Absolute learning-rate schedule horizon (≤500)",
                    500,
                ),
                document(
                    "seeds",
                    "批量种子（显式列表）",
                    "Batch seeds (explicit list)",
                    json!([231129]),
                ),
                field(
                    "device",
                    "原生计算设备 auto / vulkan / metal / webgpu",
                    "Native compute: auto / vulkan / metal / webgpu",
                    "auto",
                ),
                document(
                    "command",
                    "任务固定目标速度（站立 0 / 平地行走 0.3 m/s）",
                    "Pinned task velocity (standing 0 / flat walking 0.3 m/s)",
                    json!([0, 0, 0]),
                ),
                document(
                    "recipe",
                    "原生训练参数（配方固定配置须由运行端校验）",
                    "Native training parameters (runtime validates pinned recipe)",
                    json!({}),
                ),
            ],
            Section::Models => vec![
                field(
                    "device",
                    "推理设备 cpu / cuda",
                    "Inference device cpu / cuda",
                    "cpu",
                ),
                field(
                    "n_action_steps",
                    "每次推理执行步数（留空沿用来源，≤ chunk_size）",
                    "Execution horizon (blank uses source; ≤ chunk_size)",
                    "",
                ),
                field("episodes", "批量测试回合数", "Batch test episodes", 1),
                field("path", "导入模型路径", "Import model path", ""),
                field("id", "导入模型唯一 ID", "Imported model ID", ""),
            ],
            Section::Agent => {
                let mut v = identity();
                v.extend([
                    field(
                        "provider",
                        "提供方 / openai_compatible",
                        "Provider / openai_compatible",
                        "openai_compatible",
                    ),
                    field("endpoint", "LLM endpoint", "LLM endpoint", ""),
                    field("llm_model", "LLM 模型", "LLM model", ""),
                    field(
                        "credential_env",
                        "凭据环境变量名（不填写密钥）",
                        "Credential environment variable (never a secret)",
                        "",
                    ),
                    field("system_prompt", "系统说明", "System instruction", ""),
                    field(
                        "instruction",
                        "自然语言条件",
                        "Natural-language condition",
                        "",
                    ),
                    document(
                        "rules",
                        "结构化可观察规则（校验后执行）",
                        "Structured observable rules (validate before test)",
                        json!({"all":[]}),
                    ),
                    document(
                        "tools",
                        "选用能力（固定版本引用）",
                        "Selected tools (fixed version references)",
                        json!([]),
                    ),
                    document(
                        "arguments",
                        "单项测试输入",
                        "Single-tool test inputs",
                        json!({}),
                    ),
                ]);
                v
            }
            Section::Orchestration => {
                let mut v = identity();
                v.extend([document("steps","步骤：skill / arguments / simulation_stub","Steps: skill / arguments / simulation_stub",json!([])),document("bindings","类型化连线 / 分支 / 重试 / 超时 / 取消传播","Typed bindings / branches / retry / timeout / cancellation",json!({"bindings":[],"retry_limit":0,"timeout_sim_s":30,"cancel_propagates":true}))]);
                v
            }
        };
        self.assembly_fields(&mut out);
        if let Some(draft) = self.drafts.get(&self.section) {
            for f in &mut out {
                if let Some(value) = draft.get(f.key) {
                    f.initial = value.clone();
                }
            }
        }
        out
    }
    fn set_native_template(&self, cx: &mut Cx, operation: &str) {
        self.set_field(cx, "id", format!("native-{operation}"));
        self.set_field(cx, "name", operation);
        self.set_field(
            cx,
            "description",
            self.tr(
                "按实际执行反馈检查原生动作完成。",
                "Verify native motion completion from actual execution feedback.",
            ),
        );
        self.set_field(cx, "template", "native");
        self.set_field(cx, "native_operation", operation);
        self.set_field(
            cx,
            "observables",
            serde_json::to_string_pretty(&crate::presets::measured_completion_rules())
                .unwrap_or_default(),
        );
        self.set_field(cx,"call_schema",serde_json::to_string_pretty(&if operation=="home"{json!({"type":"object","properties":{},"additionalProperties":false})}else{json!({"type":"object","required":["side","translation","rotation"],"properties":{"side":{"enum":["left","right"]},"translation":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"number"}},"rotation":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"number"}}},"additionalProperties":false})}).unwrap_or_default());
    }
    fn set_device_template(&self, cx: &mut Cx, profile: ExampleProfile) {
        self.set_field(cx, "id", format!("{}-device", profile.stem()));
        self.set_field(cx, "name", profile.device_name());
        self.set_field(
            cx,
            "contract",
            serde_json::to_string_pretty(&crate::presets::contract(profile)).unwrap_or_default(),
        );
        self.set_field(
            cx,
            "configuration",
            serde_json::to_string_pretty(&crate::presets::device_configuration(profile))
                .unwrap_or_default(),
        );
    }
    fn configure_rl_task(&self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if let Some(task) = self
            .selected(Kind::Task)
            .and_then(|reference| s.resources.tasks.get(&reference.key()))
        {
            if let Some(command) = task.configuration.get("command") {
                self.set_field(
                    cx,
                    "command",
                    serde_json::to_string_pretty(command).unwrap_or_default(),
                );
            }
        }
    }
    fn commands(&self) -> Vec<(Command, &'static str, &'static str, bool)> {
        match self.section {
            Section::Device => vec![
                (
                    Command::Save,
                    "保存设备模板版本",
                    "Save device template version",
                    true,
                ),
                (
                    Command::DevicePreset(ExampleProfile::Woodblock),
                    "G1 固定基座模板",
                    "G1 fixed-base template",
                    false,
                ),
                (
                    Command::DevicePreset(ExampleProfile::Stand),
                    "G1 站立 RL 设备模板",
                    "G1 standing RL device template",
                    false,
                ),
                (
                    Command::DevicePreset(ExampleProfile::Walk),
                    "G1 平地行走 RL 设备模板",
                    "G1 flat walking RL device template",
                    false,
                ),
                (
                    Command::CalibratePhysics,
                    "物理参数校准 (F-06.3)",
                    "Calibrate physics (F-06.3)",
                    false,
                ),
                (Command::New, "新建设备模板", "New device template", false),
            ],
            Section::Scene => vec![
                (Command::Save, "保存场景版本", "Save scene version", true),
                (
                    Command::ApplyTransform,
                    "更新实例位姿草稿",
                    "Update instance transform draft",
                    false,
                ),
                (
                    Command::AddBox,
                    "新建方盒道具草稿",
                    "Add box prop draft",
                    false,
                ),
                (
                    Command::LoadScene,
                    "加载所选场景",
                    "Load selected scene",
                    false,
                ),
                (Command::New, "新建场景", "New scene", false),
            ],
            Section::Task => vec![
                (Command::Save, "保存任务版本", "Save task version", true),
                (Command::New, "新建任务", "New task", false),
                (
                    Command::Example(ExampleProfile::Woodblock),
                    "创建 G1 固定木块单案例定义",
                    "Create G1 fixed woodblock single-case definitions",
                    false,
                ),
                (
                    Command::Example(ExampleProfile::Stand),
                    "创建 G1 站立 RL 示例定义",
                    "Create G1 standing RL example definitions",
                    false,
                ),
                (
                    Command::Example(ExampleProfile::Walk),
                    "创建 G1 平地行走 RL 示例定义",
                    "Create G1 flat walking RL example definitions",
                    false,
                ),
                (
                    Command::Template("home"),
                    "原生 Home 任务模板",
                    "Native Home task template",
                    false,
                ),
                (
                    Command::Template("move_end_effector"),
                    "原生末端任务模板",
                    "Native end-effector task template",
                    false,
                ),
                (
                    Command::EditScene,
                    "编辑场景 / 设备",
                    "Edit scene / device",
                    false,
                ),
            ],
            Section::Capture => vec![
                (Command::Capture("start"), "开始采集", "Start capture", true),
                (Command::Capture("home"), "Home", "Home", false),
                (
                    Command::Capture("episode_start"),
                    "开始片段",
                    "Begin episode",
                    false,
                ),
                (
                    Command::Capture("episode_end"),
                    "结束并保存片段",
                    "End / save episode",
                    false,
                ),
                (
                    Command::Capture("episode_discard"),
                    "丢弃当前片段",
                    "Discard current episode",
                    false,
                ),
                (
                    Command::Capture("resume"),
                    "继续采集",
                    "Resume capture",
                    false,
                ),
                (Command::EditTask, "编辑任务", "Edit task", false),
            ],
            Section::Data => vec![
                (
                    Command::Job(JobOperation::ValidateDataset),
                    "校验数据",
                    "Validate dataset",
                    true,
                ),
                (Command::SeekFrame(-1), "上一帧", "Previous frame", false),
                (Command::SeekFrame(1), "下一帧", "Next frame", false),
                (
                    Command::SeekFrame(0),
                    "定位到输入帧",
                    "Seek to frame",
                    false,
                ),
                (
                    Command::CurateEpisode(true),
                    "纳入所选片段草稿",
                    "Include selected episode in draft",
                    false,
                ),
                (
                    Command::CurateEpisode(false),
                    "排除所选片段草稿",
                    "Exclude selected episode in draft",
                    false,
                ),
                (
                    Command::Job(JobOperation::CleanDataset),
                    "按筛选清理为新版本",
                    "Clean selection into new version",
                    false,
                ),
                (
                    Command::Job(JobOperation::PublishDataset),
                    "发布校验通过的数据",
                    "Publish validated dataset",
                    false,
                ),
                (
                    Command::Save,
                    "导入数据记录",
                    "Import dataset record",
                    false,
                ),
            ],
            Section::Train => vec![
                (
                    Command::Job(JobOperation::TrainAct),
                    match self.policy_provider {
                        "diffusion" => "开始 Diffusion 训练",
                        "vqbet" => "开始 VQ-BET 训练",
                        "hil_serl" => "开始 HIL-SERL 训练",
                        "smolvla" => "开始 SmolVLA 训练",
                        _ => "开始 ACT 训练",
                    },
                    match self.policy_provider {
                        "diffusion" => "Start Diffusion training",
                        "vqbet" => "Start VQ-BET training",
                        "hil_serl" => "Start HIL-SERL training",
                        "smolvla" => "Start SmolVLA training",
                        _ => "Start ACT training",
                    },
                    true,
                ),
                (Command::EditTask, "编辑任务", "Edit task", false),
            ],
            Section::Rl => vec![
                (
                    Command::Job(JobOperation::TrainRl),
                    "开始 RL 批量训练",
                    "Start RL batch training",
                    true,
                ),
                (
                    Command::Job(JobOperation::TestModel),
                    "批量测试模型",
                    "Batch test model",
                    false,
                ),
                (
                    Command::Job(JobOperation::RunModel),
                    "运行模型",
                    "Run model",
                    false,
                ),
                (
                    Command::RegisterWalkSkill,
                    "一键封装为行走 Skill",
                    "Register as Walk Skill",
                    false,
                ),
                (Command::EditTask, "编辑任务", "Edit task", false),
            ],
            Section::Models => vec![
                (
                    Command::PrepareTaskInitialState,
                    "准备任务初态（首个样例）",
                    "Prepare task initial state (first example)",
                    false,
                ),
                (
                    Command::Job(JobOperation::TestModel),
                    "批量测试固定模型",
                    "Batch test pinned model",
                    true,
                ),
                (
                    Command::Job(JobOperation::TestModel),
                    "测试所选模型",
                    "Test selected model",
                    false,
                ),
                (
                    Command::PrepareFixedExample,
                    "准备固定示例",
                    "Prepare fixed example",
                    false,
                ),
                (
                    Command::Job(JobOperation::LoadModel),
                    "加载模型资源",
                    "Load model resources",
                    false,
                ),
                (
                    Command::SetExecutionHorizon(10),
                    "明确设置执行步数为 10",
                    "Set execution horizon to 10 explicitly",
                    false,
                ),
                (
                    Command::Job(JobOperation::RunModel),
                    "运行 / 预览模型",
                    "Run / preview model",
                    false,
                ),
                (
                    Command::Job(JobOperation::UnloadModel),
                    "卸载模型资源",
                    "Unload model resources",
                    false,
                ),
                (
                    Command::ExportEdgeOnnx,
                    "导出端侧 ONNX (P-01)",
                    "Export edge ONNX (P-01)",
                    false,
                ),
                (Command::Save, "导入模型记录", "Import model record", false),
                (
                    Command::EditTask,
                    "编辑验收任务版本",
                    "Edit task acceptance version",
                    false,
                ),
            ],
            Section::Skill => vec![
                (
                    Command::PrepareTaskInitialState,
                    "准备任务初态（首个样例）",
                    "Prepare task initial state (first example)",
                    false,
                ),
                (
                    Command::Save,
                    "添加能力 / 保存新修订",
                    "Add skill / save revision",
                    true,
                ),
                (
                    Command::Save,
                    "保存能力配置修订",
                    "Save skill configuration revision",
                    false,
                ),
                (
                    Command::Job(JobOperation::LoadModel),
                    "加载所选模型",
                    "Load selected model",
                    false,
                ),
                (
                    Command::Job(JobOperation::UnloadModel),
                    "卸载所选模型",
                    "Unload selected model",
                    false,
                ),
                (Command::Skill("enable"), "启用", "Enable", false),
                (Command::Skill("disable"), "禁用", "Disable", false),
                (Command::Skill("remove"), "移除能力", "Remove skill", false),
                (Command::Skill("load"), "加载资源", "Load resources", false),
                (
                    Command::Skill("unload"),
                    "卸载资源",
                    "Unload resources",
                    false,
                ),
                (
                    Command::Skill("invoke"),
                    "单能力测试",
                    "Test single skill",
                    false,
                ),
            ],
            Section::Agent => vec![
                (
                    Command::CompileCondition,
                    "转换条件草稿",
                    "Convert condition to rule draft",
                    true,
                ),
                (
                    Command::Save,
                    "保存 Agent 配置版本",
                    "Save Agent configuration version",
                    false,
                ),
                (
                    Command::AdoptCondition,
                    "采用所选报告的规则草稿",
                    "Use selected report's rule draft",
                    false,
                ),
                (
                    Command::ValidateAgent,
                    "校验已保存规则",
                    "Validate saved rules",
                    false,
                ),
                (
                    Command::Job(JobOperation::TestAgent),
                    "开始单任务测试",
                    "Start single-task test",
                    false,
                ),
            ],
            Section::Orchestration => vec![
                (
                    Command::ValidateOrchestration,
                    "校验编排",
                    "Validate orchestration",
                    true,
                ),
                (
                    Command::ValidateOrchestration,
                    "校验编排",
                    "Validate orchestration",
                    false,
                ),
                (
                    Command::Save,
                    "保存编排版本",
                    "Save orchestration version",
                    false,
                ),
                (
                    Command::Job(JobOperation::RunOrchestration),
                    "开始编排测试",
                    "Start orchestration test",
                    false,
                ),
            ],
        }
    }
    fn build(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.layout_section != Some(self.section) {
            self.layout_section = Some(self.section);
            if matches!(
                self.section,
                Section::Capture | Section::Train | Section::Rl | Section::Models
            ) {
                self.root
                    .drop_down(cx, ids!(robotics_layout))
                    .set_selected_item(cx, 0);
                self.root
                    .drop_down(cx, ids!(robotics_single_camera))
                    .set_selected_item(cx, 0);
            }
        }
        if self.section == Section::Models {
            self.diagnostic_episodes.clear();
        }
        let parent = self.form(cx);
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear();
        }
        let master_body = self.root.widget(cx, ids!(robotics_master_list_body));
        if let Some(mut view) = master_body.borrow_mut::<View>() {
            view.children.clear();
        }
        let timeline = self.root.widget(cx, ids!(robotics_timeline));
        timeline.set_visible(cx, false);
        if let Some(mut view) = timeline.borrow_mut::<View>() {
            view.children.clear();
        }
        let curation_timeline = self.root.widget(cx, ids!(curation_timeline));
        curation_timeline.set_visible(cx, self.section == Section::Data);
        self.fold_widgets.clear();
        self.cond_help_btns.clear();
        self.assembly_build_ledger_top(cx, &parent, s);
        if let Some(stable_id) = self.active_or_minted_stable_id("") {
            let id_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let ver_tag = self
                .selected(self.section.resource())
                .map(|r| format!("{stable_id}@{}", r.version))
                .unwrap_or_else(|| format!("{stable_id} {}", self.tr("(草稿)", "(Draft)")));
            let badge_txt = if self.en {
                format!("ID: {ver_tag}")
            } else {
                format!("唯一 ID: {ver_tag}")
            };
            let badge = Self::label(cx, &id_row, "robotics_stable_id_badge", &badge_txt, true);
            let _ = badge;
            let copy_btn = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Action{width:Fit height:24 min_height:24 padding:Inset{left:8 right:8 top:0 bottom:0} text:"复制 ID"}
                });
                WidgetRef::script_from_value(vm, v)
            });
            copy_btn.set_text(cx, self.tr("复制 ID", "Copy ID"));
            Self::append(cx, &id_row, "robotics_btn_copy_id", copy_btn);
            Self::append(cx, &parent, "robotics_stable_id_row", id_row);
        }
        let advanced = self.column(cx);
        let details_parent = self.column(cx);
        let more = self.column(cx);
        let task_examples = if self.section == Section::Task {
            let group=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down spacing:6}});WidgetRef::script_from_value(vm,value)});
            Self::append(cx, &more, "robotics_task_examples", group.clone());
            Some(group)
        } else {
            None
        };
        self.build_steps(cx);
        self.build_training_workflow(cx, &parent);
        self.build_model_registry_ui(cx, &parent);
        self.build_sim_vr_panel(cx, &parent);
        self.build_task_ui(cx, &parent);
        self.build_curation_ui(cx, &parent, &curation_timeline);
        self.build_scene_editor_ui(cx, &parent);
        self.apply_master_list_visibility(cx);
        let collapse_legacy_form = matches!(
            self.section,
            Section::Capture | Section::Train | Section::Orchestration
        );
        let legacy_start = if collapse_legacy_form {
            let toggle = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Disclosure{width:Fill}
                });
                WidgetRef::script_from_value(vm, value)
            });
            Self::append(cx, &parent, "robotics_legacy_form_toggle", toggle.clone());
            self.legacy_form_toggle = Some(toggle);
            parent
                .borrow::<View>()
                .map(|v| v.children.len())
                .unwrap_or(0)
        } else {
            self.legacy_form_toggle = None;
            self.legacy_form_children.clear();
            0
        };
        self.legacy_footer_toggle = Some(self.root.widget(cx, ids!(robotics_legacy_footer_toggle)));
        let mut workflow_details = Self::label(
            cx,
            &details_parent,
            "robotics_training_workflow_details",
            "",
            true,
        );
        script_apply_eval!(cx,workflow_details,{max_lines:0});
        self.fields.clear();
        self.actions.clear();
        self.pickers.clear();
        self.history.clear();
        self.history_signature.clear();
        self.tool_rows.clear();
        self.tool_signature.clear();
        self.scene_rows.clear();
        self.scene_signature.clear();
        self.episode_rows.clear();
        self.episode_signature.clear();
        self.root
            .label(cx, ids!(robotics_section_heading))
            .set_text(cx, self.section.title(self.en));
        let labels = self
            .sections()
            .iter()
            .map(|s| s.title(self.en).into())
            .collect();
        self.root
            .drop_down(cx, ids!(robotics_sections))
            .set_labels(cx, labels);
        self.root
            .drop_down(cx, ids!(robotics_sections))
            .set_selected_item(
                cx,
                self.sections()
                    .iter()
                    .position(|s| *s == self.section)
                    .unwrap_or(0),
            );
        for kind in Kind::ALL {
            let show = match self.section {
                Section::Device => false,
                Section::Scene => matches!(kind, Kind::Device | Kind::Scene),
                Section::Task => matches!(kind, Kind::Scene | Kind::Task),
                Section::Skill => matches!(
                    kind,
                    Kind::Scene | Kind::Device | Kind::Task | Kind::Model | Kind::Skill
                ),
                Section::Agent => {
                    matches!(kind, Kind::Scene | Kind::Device | Kind::Task | Kind::Agent)
                }
                Section::Orchestration => {
                    matches!(kind, Kind::Scene | Kind::Device | Kind::Orchestration)
                }
                Section::Capture => matches!(kind, Kind::Scene | Kind::Task | Kind::Device),
                Section::Data => matches!(kind, Kind::Task | Kind::Dataset),
                Section::Train => {
                    matches!(kind, Kind::Scene | Kind::Task | Kind::Dataset | Kind::Model)
                }
                _ => matches!(kind, Kind::Scene | Kind::Task | Kind::Device | Kind::Model),
            };
            if !show {
                continue;
            }
            Self::label(
                cx,
                &parent,
                &format!("robotics_pick_label_{kind:?}"),
                if self.section == Section::Rl && kind == Kind::Model {
                    self.tr(
                        "训练来源 / 测试模型版本",
                        "Training source / test model version",
                    )
                } else {
                    kind.title(self.en)
                },
                false,
            );
            let widget = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Pick{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            Self::append(
                cx,
                &parent,
                &format!("robotics_pick_{kind:?}"),
                widget.clone(),
            );
            if self.section == Section::Task && kind == Kind::Scene {
                let pick_row = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let pick_btn = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.Action{width:Fill height:30 text:"选择场景…"}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                pick_btn.set_text(cx, self.tr("选择场景… (缩略图浏览)", "Pick Scene… (Visual)"));
                Self::append(cx, &pick_row, "task_btn_pick_scene", pick_btn);
                Self::append(cx, &parent, "task_scene_picker_row", pick_row);
            }
            self.pickers.insert(
                kind,
                Picker {
                    widget,
                    records: Vec::new(),
                },
            );
        }
        if self.model_section() {
            Self::label(
                cx,
                &details_parent,
                "robotics_model_scope",
                self.tr(
                    "模型来源元数据尚未读取。",
                    "Model source metadata is not available yet.",
                ),
                true,
            );
            let diagnostic = self.column(cx);
            Self::append(cx, &parent, "robotics_model_diagnostic", diagnostic.clone());
            let fixed=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.CheckBox{width:Fill height:30}});WidgetRef::script_from_value(vm,value)});
            fixed.as_check_box().set_text(self.tr(
                "固定初态诊断（不代表泛化）",
                "Fixed-initial-state diagnostic (no generalization claim)",
            ));
            Self::append(cx, &diagnostic, "robotics_fixed_example_mode", fixed);
            Self::label(
                cx,
                &diagnostic,
                "robotics_diagnostic_episode_label",
                self.tr(
                    "选择模型实际来源回合",
                    "Select the model's actual source episode",
                ),
                false,
            );
            let episode = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Pick{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            Self::append(cx, &diagnostic, "robotics_diagnostic_episode", episode);
            Self::label(cx, &diagnostic, "robotics_diagnostic_notice", "", true);
        }
        if self.section == Section::Train {
            Self::label(
                cx,
                &parent,
                "robotics_policy_provider_label",
                self.tr("策略模型架构", "Policy architecture"),
                false,
            );
            let provider_pick = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Pick{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            provider_pick.as_drop_down().set_labels(
                cx,
                if self.en {
                    vec![
                        "ACT (Action Chunking Transformer)".into(),
                        "Diffusion Policy (DDIM UNet)".into(),
                        "VQ-BET (RVQ + minGPT)".into(),
                        "HIL-SERL (GaussianActor)".into(),
                        "SmolVLA (500M Multimodal VLA)".into(),
                    ]
                } else {
                    vec![
                        "ACT（Action Chunking Transformer）".into(),
                        "Diffusion Policy（扩散策略 DDIM）".into(),
                        "VQ-BET（量化行为 Transformer）".into(),
                        "HIL-SERL（GaussianActor 策略）".into(),
                        "SmolVLA（500M 多模态 VLA）".into(),
                    ]
                },
            );
            provider_pick.as_drop_down().set_selected_item(
                cx,
                match self.policy_provider {
                    "diffusion" => 1,
                    "vqbet" => 2,
                    "hil_serl" => 3,
                    "smolvla" => 4,
                    _ => 0,
                },
            );
            Self::append(cx, &parent, "robotics_policy_provider", provider_pick);
            let resume=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.CheckBox{width:Fill height:30}});WidgetRef::script_from_value(vm,value)});
            resume
                .as_check_box()
                .set_text(self.tr("从所选模型完整续训", "Fully resume from the selected model"));
            Self::append(cx, &parent, "robotics_full_resume", resume);
            Self::label(cx, &parent, "robotics_resume_source", "", true);
            Self::label(cx,&advanced,"robotics_training_device_help",self.tr("Auto 按实际可用性依次选择 CUDA、MPS、CPU；实际设备见作业报告。完整续训还会核对源设备、优化器 / RNG、配方与发布数据。","Auto selects available CUDA, MPS, then CPU; the job report records the actual device. Full continuation also checks source device, optimizer/RNG, recipe and released data."),true);
        }
        if matches!(
            self.section,
            Section::Capture | Section::Models | Section::Task | Section::Rl | Section::Skill
        ) {
            Self::label(cx, &parent, "robotics_task_conditions", "", true);
        }
        if self.section == Section::Capture {
            Self::label(
                cx,
                &parent,
                "robotics_capture_method_label",
                self.tr("采集方法", "Capture method"),
                false,
            );
            let picker = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Pick{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            picker.as_drop_down().set_labels(
                cx,
                if self.en {
                    vec![
                        "Program demonstration (scripted teacher)",
                        "Manual capture (configured controller)",
                        "External control (configured controller)",
                    ]
                } else {
                    vec![
                        "程序示教（自动脚本教师）",
                        "手动采集（已配置控制器）",
                        "外部控制（已配置控制器）",
                    ]
                }
                .into_iter()
                .map(String::from)
                .collect(),
            );
            picker.as_drop_down().set_selected_item(
                cx,
                match self.capture_method {
                    "manual" => 1,
                    "external" => 2,
                    _ => 0,
                },
            );
            Self::append(cx, &parent, "robotics_capture_method", picker);
        }
        for f in self.fields_for() {
            if f.key == "frame" && self.section == Section::Data {
                Self::label(
                    cx,
                    &parent,
                    "robotics_episode_list_label",
                    self.tr(
                        "真实校验报告中的片段（选行仅浏览）",
                        "Episodes from actual validation (select to inspect)",
                    ),
                    false,
                );
                let widget=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down}});WidgetRef::script_from_value(vm,value)});
                Self::append(cx, &parent, "robotics_episode_list", widget);
            }
            if f.key == "instance_id" {
                Self::label(
                    cx,
                    &parent,
                    "robotics_scene_tree_label",
                    self.tr(
                        "场景定义实例（选行仅查看）",
                        "Scene definition instances (select to inspect)",
                    ),
                    false,
                );
                let widget=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down}});WidgetRef::script_from_value(vm,value)});
                Self::append(cx, &parent, "robotics_scene_tree", widget);
            }
            if f.key == "tools" {
                Self::label(
                    cx,
                    &parent,
                    "robotics_ready_tools_label",
                    self.tr("可选择的已就绪兼容工具", "Ready compatible tools"),
                    false,
                );
                let widget=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down}});WidgetRef::script_from_value(vm,value)});
                Self::append(cx, &parent, "robotics_ready_tools", widget);
            }
            if self.assembly_hidden_field(f.key) {
                let widget = cx.with_vm(|vm| {
                    let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{}});
                    WidgetRef::script_from_value(vm, value)
                });
                widget.set_text(cx, &f.initial);

                self.fields.insert(f.key.into(), widget);
                continue;
            }
            if self.section == Section::Data && f.key == "frame" {
                Self::label(
                    cx,
                    &timeline,
                    "robotics_timeline_label",
                    self.tr("帧", "Frame"),
                    true,
                );
                let label = self.root.widget(cx, ids!(robotics_timeline_label));
                let mut label = label.clone();
                script_apply_eval!(cx,label,{width:mod.prelude.widgets.Fit max_lines:1});
                let widget=cx.with_vm(|vm| {let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{width:72}});WidgetRef::script_from_value(vm,value)});
                widget.set_text(cx, &f.initial);
                Self::append(cx, &timeline, "robotics_field_frame", widget.clone());
                self.fields.insert("frame".into(), widget);
                continue;
            }
            let row = self.column(cx);
            // Track B.1: auto-generate immutable stable IDs and keep blank `"id"`
            // folded inside `advanced`/`more` (never hoisted onto primary forms).
            let target = if (self.section == Section::Data
                && matches!(f.key, "id" | "path" | "title" | "release_id"))
                || (self.section == Section::Models && matches!(f.key, "id" | "path"))
            {
                &more
            } else if Self::advanced_field(self.section, f.key) {
                &advanced
            } else {
                &parent
            };
            Self::append(
                cx,
                target,
                &format!("robotics_field_row_{}", f.key),
                row.clone(),
            );
            if let Some(_help) = crate::help_cards::condition_param_help(f.key, self.en) {
                let hdr_row = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right spacing:4 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let lbl = Self::label(
                    cx,
                    &hdr_row,
                    &format!("robotics_label_{}", f.key),
                    if self.en { f.en } else { f.zh },
                    false,
                );
                let _ = lbl;
                let help_id = match f.key {
                    "timeout_sim_s" => "robotics_help_cond_timeout",
                    "xy_tolerance_mm" => "robotics_help_cond_xy",
                    "minimum_lift_mm" => "robotics_help_cond_lift",
                    "continuous_stable_s" => "robotics_help_cond_stable",
                    _ => "robotics_help_cond_penetration",
                };
                let help_btn = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.HelpBtn{}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                Self::append(cx, &hdr_row, help_id, help_btn.clone());
                self.cond_help_btns.push((help_btn, f.key.to_string()));
                Self::append(cx, &row, &format!("robotics_label_row_{}", f.key), hdr_row);
            } else {
                Self::label(
                    cx,
                    &row,
                    &format!("robotics_label_{}", f.key),
                    if self.en { f.en } else { f.zh },
                    false,
                );
            }
            let widget=cx.with_vm(|vm|{let value=if f.multiline{script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{width:Fill height:96 is_multiline:true}})}else{script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{width:Fill}})};WidgetRef::script_from_value(vm,value)});
            if f.key == "id" {
                let effective_id = if !f.initial.trim().is_empty() {
                    f.initial.clone()
                } else {
                    self.active_or_minted_stable_id("").unwrap_or_default()
                };
                widget.set_text(cx, &effective_id);
                widget.as_text_input().set_is_read_only(cx, true);
            } else {
                widget.set_text(cx, &f.initial);
            }
            if f.key == "rl_mode" {
                widget.set_visible(cx, false);
                let mode=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Pick{width:Fill}});WidgetRef::script_from_value(vm,value)});
                mode.as_drop_down().set_labels(
                    cx,
                    if self.en {
                        vec![
                            "Fresh · no source weights",
                            "Warm start · selected weights",
                            "Resume optimizer · new episodes",
                        ]
                    } else {
                        vec![
                            "全新训练 · 不使用来源权重",
                            "权重初始化 · 所选模型",
                            "优化器续训 · 新物理回合",
                        ]
                    }
                    .into_iter()
                    .map(String::from)
                    .collect(),
                );
                Self::append(cx, &row, "robotics_rl_initialization", mode);
                Self::label(cx, &row, "robotics_rl_training_source", "", true);
            }
            Self::append(
                cx,
                &row,
                &format!("robotics_field_{}", f.key),
                widget.clone(),
            );
            self.fields.insert(f.key.into(), widget);
        }
        if self.lab == Lab::Training && matches!(self.section, Section::Models | Section::Rl) {
            let widget=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.CheckBox{width:Fill height:30}});WidgetRef::script_from_value(vm,value)});
            widget.as_check_box().set_text(self.tr(
                "测试每回合显式初始化场景",
                "Initialize scene for each test episode",
            ));
            widget
                .as_check_box()
                .set_active(cx, self.reset_before_test, Animate::No);
            Self::append(cx, &parent, "robotics_reset_before_test", widget);
        }
        if self.section == Section::Rl {
            self.root
                .widget(cx, ids!(robotics_field_row_device))
                .set_visible(cx, false);
            Self::label(
                cx,
                &parent,
                "robotics_native_device_status",
                self.tr("WebGPU · 自动选择 GPU", "WebGPU · automatic GPU selection"),
                true,
            );
        }
        self.assembly_build(cx, &parent);
        let mut action_reasons =
            Self::label(cx, &details_parent, "robotics_action_reasons", "", true);
        script_apply_eval!(cx,action_reasons,{max_lines:0});
        Self::label(
            cx,
            &details_parent,
            "robotics_context_help",
            self.help(),
            true,
        );
        for (index, (command, zh, en, primary)) in self.commands().into_iter().enumerate() {
            let widget = if primary {
                self.root.widget(cx, ids!(robotics_primary))
            } else {
                cx.with_vm(|vm| {
                    let value = if matches!(command,Command::SeekFrame(_)) {script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Action{width:Fit height:30 min_height:30}})}else{script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Action{width:Fill}})};
                    WidgetRef::script_from_value(vm, value)
                })
            };
            widget.set_text(cx, self.tr(zh, en));
            if let Command::SeekFrame(delta) = command {
                widget.set_text(
                    cx,
                    match delta {
                        -1 => "‹",
                        1 => "›",
                        _ => self.tr("定位", "Go"),
                    },
                );
            }
            if !primary {
                let command_parent = if matches!(&command, Command::SeekFrame(_)) {
                    &timeline
                } else if matches!(
                    &command,
                    Command::New
                        | Command::Example(_)
                        | Command::Template(_)
                        | Command::DevicePreset(_)
                ) {
                    task_examples.as_ref().unwrap_or(&more)
                } else if matches!(
                    &command,
                    Command::SetExecutionHorizon(_)
                        | Command::EditTask
                        | Command::EditScene
                        | Command::Save
                        | Command::Job(JobOperation::PublishDataset)
                ) {
                    &more
                } else {
                    &parent
                };
                Self::append(
                    cx,
                    command_parent,
                    &format!("robotics_command_{index}"),
                    widget.clone(),
                );
            }
            self.actions.push(Action { widget, command });
        }
        if self.return_section.is_some() || self.return_route.is_some() {
            let widget = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Action{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            widget.set_text(cx, self.tr("返回原工作步骤", "Return to previous step"));
            Self::append(cx, &parent, "robotics_return", widget.clone());
            self.actions.push(Action {
                widget,
                command: Command::Return,
            });
        }
        Self::label(
            cx,
            &details_parent,
            "robotics_details_title",
            self.tr(
                "所选对象 / 状态 / 历史",
                "Selected resource / state / history",
            ),
            false,
        );
        let details = cx.with_vm(|vm| {
            let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Caption{width:Fill max_lines:0}});
            WidgetRef::script_from_value(vm, value)
        });
        Self::append(cx, &details_parent, "robotics_details", details);
        let history=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down}});WidgetRef::script_from_value(vm,value)});
        Self::append(cx, &details_parent, "robotics_history", history);
        let report = cx.with_vm(|vm| {
            let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Caption{width:Fill max_lines:0}});
            WidgetRef::script_from_value(vm, value)
        });
        Self::append(cx, &details_parent, "robotics_report", report);
        self.mount_fold(
            cx,
            &parent,
            0,
            "robotics_advanced",
            if matches!(
                self.section,
                Section::Task
                    | Section::Skill
                    | Section::Device
                    | Section::Scene
                    | Section::Agent
                    | Section::Orchestration
            ) {
                self.tr("配置编辑 / 高级设置", "Edit configuration / advanced")
            } else {
                self.tr("高级设置", "Advanced settings")
            },
            advanced,
        );
        self.mount_fold(
            cx,
            &parent,
            1,
            "robotics_more",
            if self.section == Section::Data {
                self.tr("导入 / 发布", "Import / publish")
            } else if self.section == Section::Models {
                self.tr("导入 / 其他操作", "Import / other actions")
            } else {
                self.tr("新建 / 导入 / 其他操作", "Create / import / more actions")
            },
            more,
        );
        self.mount_fold(
            cx,
            &parent,
            2,
            "robotics_details_group",
            self.tr("详情与历史", "Details and history"),
            details_parent,
        );
        if self.section == Section::Rl {
            self.arrange_rl_dual_cards(cx, &parent);
        }
        if collapse_legacy_form {
            self.legacy_form_children = parent
                .borrow::<View>()
                .map(|v| {
                    v.children
                        .iter()
                        .skip(legacy_start)
                        .map(|(_, child)| child.clone())
                        .collect()
                })
                .unwrap_or_default();
        }
        if self.lab == Lab::Assembly && self.assembly_visual.legacy_advanced_mode {
            self.arrange_assembly_ledger_edit_card(cx, &parent);
        }
        if collapse_legacy_form {
            self.apply_legacy_form_visibility(cx);
        }
        if self.section == Section::Rl && !self.drafts.contains_key(&Section::Rl) {
            self.configure_rl_task(cx, s);
        }
        self.refresh_rl_source(s);
        self.sync_rl_training_controls(cx);
        self.built = true;
        self.active_ids = vec!["__rebuild_labels__".into()];
        self.theme = None;
        self.update_pickers(cx, s);
        self.localize(cx);
        self.sync_primary_footer_layout(cx);
        self.root
            .view(cx, ids!(robotics_form_scroll))
            .set_scroll_pos(cx, dvec2(0., 0.));
        self.update_module_menu(cx);
        self.row_signature.clear();
    }
    fn apply_legacy_form_visibility(&self, cx: &mut Cx) {
        let Some(toggle) = &self.legacy_form_toggle else {
            return;
        };
        let open = self.legacy_form_open || self.selected(Kind::Task).is_some();
        toggle.set_text(
            cx,
            &format!(
                "{} {}",
                if open { "▾" } else { "▸" },
                self.tr("任务模板与批量参数", "Task Templates & Batch Params")
            ),
        );
        if !open {
            for child in &self.legacy_form_children {
                child.set_visible(cx, false);
            }
            return;
        }
        let fold_state = self.folds.get(&self.section).copied().unwrap_or([false; 3]);
        for child in &self.legacy_form_children {
            let uid = child.widget_uid();
            if let Some(idx) = self
                .fold_widgets
                .iter()
                .position(|(_, content)| content.widget_uid() == uid)
            {
                child.set_visible(cx, fold_state.get(idx).copied().unwrap_or(false));
            } else {
                child.set_visible(cx, true);
            }
        }
    }
    fn update_module_menu(&mut self, cx: &mut Cx) {
        let choices = if self.section == Section::Skill {
            vec![
                (Command::Skill("pause"), "暂停能力", "Pause skill"),
                (Command::Native("home"), "原生 Home", "Native Home"),
                (Command::Native("reset"), "复位场景", "Reset scene"),
                (Command::Native("ee_move"), "末端移动", "End-effector move"),
                (
                    Command::Native("ee_rotate"),
                    "末端旋转",
                    "End-effector rotate",
                ),
            ]
        } else if self.section == Section::Capture {
            vec![
                (Command::Capture("pause"), "暂停采集", "Pause capture"),
                (
                    Command::Capture("stop"),
                    "停止采集片段",
                    "Stop recording episode",
                ),
                (Command::Capture("resume"), "继续采集", "Resume capture"),
            ]
        } else {
            Vec::new()
        };
        self.module_commands.clear();
        self.module_labels.clear();
        for (command, zh, en) in choices {
            self.module_labels.push(self.tr(zh, en).into());
            self.module_commands.push(command);
        }
        self.root
            .button(cx, ids!(robotics_module_menu))
            .set_text(cx, self.tr("更多操作", "More actions"));
        self.root
            .button(cx, ids!(robotics_module_menu))
            .set_enabled(cx, !self.module_commands.is_empty());
    }
    fn menu_rows(&self, s: &RoboticsSnapshot) -> Vec<MenuRow> {
        let mut rows = Vec::new();
        for (index, command) in self.module_commands.iter().enumerate() {
            let reason = self.command_reason(s, command);
            rows.push(
                MenuRow::new(
                    LiveId::from_str(&format!("robotics_module_command_{index}")),
                    &self.module_labels[index],
                )
                .enabled(reason.is_none())
                .danger(matches!(command, Command::Native("reset"))),
            );
            if let Some(reason) = reason {
                rows.push(MenuRow::section(&reason));
            }
        }
        rows
    }
    fn help(&self) -> &'static str {
        match self.section{
        Section::Task=>self.tr("保存时自动生成 SkillDefinition；装配页另行绑定固定模型创建实例。新示例默认 30 模拟秒 / 30 mm，已有版本不改写。","Saving generates the SkillDefinition. Bind a fixed model in Assembly to create an instance. New examples use 30 sim s / 30 mm; existing versions stay frozen."),
        Section::Device=>self.tr("仅保存设备模板；不会加载模型、仿真或启动后台服务。","Saves a device template. Loading requires an explicit action."),
        Section::Scene=>self.tr("实例引用固定设备版本。固定基座抓放与浮动基座 RL 必须使用相容的独立场景。","Instances pin device versions. Fixed-base grasp and floating-base RL need compatible separate scenes."),
        Section::Capture=>self.tr("程序示教是自动脚本教师，不调用 LLM；仅支持已具备资格的自动任务。手动 / 外部模式需已配置控制器，不会自动启动遥操作。验收条件取所选任务版本。","Program demonstration uses an automatic scripted teacher, without an LLM, for qualified automatic tasks only. Manual/external modes require a configured controller and do not start teleoperation. Acceptance uses the selected task version."),
        Section::Skill=>self.tr("配置 / 资源 / 调用分开；启用不加载，加载不执行。原生动作依赖实际场景和设备，不要求虚构模型。","Configuration / resources / invocation are separate. Enable, load and invoke are explicit. Native operations use real scene/device resources."),
        Section::Agent=>self.tr("仅实际就绪且兼容的工具可调用。无工具时允许文本或等待；LLM 文字与受理回执都不证明成功。","Only ready, compatible tools are callable. With no tools: text or idle. LLM text and acceptance receipts are not success evidence."),
        Section::Orchestration=>self.tr("输入输出绑定须校验；导航占位仅模拟，不能作为实际到位证据。单项报告不能替代完整编排结果。","Validate typed bindings. Navigation stubs are simulation-only, never arrival evidence. Single-task reports do not prove orchestration success."),
        Section::Models=>self.tr("验收取所选任务版本。运行模型仅单次当前世界；策略多回合测试只在训练页明确勾选每回合初始化后执行。诊断模型仍限单一来源回合；不沿用旧基准结论。","Acceptance uses the selected task version. Run model executes once in the current world. Multi-episode policy testing requires explicit per-episode initialization in Training. Diagnostic models remain single-source-episode only; no inherited benchmark claim."),
        _=>self.tr("输入固定版本；后台作业在切页后继续。进度、设备与结果由服务快照确认。","Inputs are pinned versions. Jobs continue when hidden. Service snapshots confirm progress, device and results."),
    }
    }
    fn localize(&self, cx: &mut Cx) {
        for (title, focus, zh, en) in [
            (
                ids!(robotics_head_title) as &[LiveId],
                ids!(robotics_head_focus) as &[LiveId],
                "头部 RGB",
                "Head RGB",
            ),
            (
                ids!(robotics_left_title),
                ids!(robotics_left_focus),
                "左腕 RGB",
                "Left wrist RGB",
            ),
            (
                ids!(robotics_right_title),
                ids!(robotics_right_focus),
                "右腕 RGB",
                "Right wrist RGB",
            ),
        ] {
            self.root.widget(cx, title).set_text(cx, self.tr(zh, en));
            self.root.widget(cx, focus).set_text(cx, self.tr(zh, en));
        }
        self.root
            .text_input(cx, ids!(robotics_search))
            .set_empty_text(cx, self.tr("搜索", "Search").into());
        self.root
            .button(cx, ids!(robotics_load_scene))
            .set_text(cx, self.tr("加载所选场景", "Load selected scene"));
        self.root
            .button(cx, ids!(robotics_global_estop))
            .set_text(cx, self.tr("■ 急停", "■ E-STOP"));
        self.root
            .button(cx, ids!(real_estop_btn))
            .set_text(cx, self.tr("■ 急停", "■ E-STOP"));
        self.root
            .button(cx, ids!(robotics_global_rearm))
            .set_text(cx, self.tr("恢复待命", "Resume"));
        self.root
            .button(cx, ids!(robotics_help_btn))
            .set_text(cx, self.tr("帮助 F1", "Help F1"));
        self.sync_help_popover(cx);
        for (path, zh, en) in [
            (ids!(robotics_resources) as &[LiveId], "资源", "Resources"),
            (ids!(robotics_appearance), "日 / 夜", "Day / night"),
            (ids!(robotics_refresh), "刷新", "Refresh"),
            (
                ids!(robotics_stop),
                "停止 / 取消活动作业",
                "Stop / cancel active job",
            ),
            (
                ids!(robotics_list_hint),
                "选行仅查看，不加载或执行。",
                "Selecting a row only inspects it.",
            ),
        ] {
            self.root.widget(cx, path).set_text(cx, self.tr(zh, en));
        }
        self.root
            .button(cx, ids!(robotics_language))
            .set_text(cx, if self.en { "中文" } else { "EN" });
        self.root
            .button(cx, ids!(robotics_fit))
            .set_text(cx, self.tr("聚焦 F", "Frame F"));
        self.root
            .button(cx, ids!(robotics_reset_view))
            .set_text(cx, self.tr("重置视角 R", "Reset view R"));
        self.root
            .label(cx, ids!(robotics_confirm_title))
            .set_text(cx, self.tr("确认操作", "Confirm operation"));
        self.root
            .button(cx, ids!(robotics_confirm_cancel))
            .set_text(cx, self.tr("取消", "Cancel"));
        self.root
            .button(cx, ids!(robotics_confirm_accept))
            .set_text(cx, self.tr("确认", "Confirm"));
        self.root.drop_down(cx, ids!(robotics_layout)).set_labels(
            cx,
            if self.en {
                vec![
                    "Docked 4-view",
                    "Three cameras left",
                    "Camera comparison",
                    "Single view",
                    "Floating right",
                ]
            } else {
                vec!["停靠四视图", "三摄在左", "三摄比较", "单视图", "右侧浮条"]
            }
            .into_iter()
            .map(String::from)
            .collect(),
        );
        self.root
            .drop_down(cx, ids!(robotics_single_camera))
            .set_labels(
                cx,
                if self.en {
                    vec!["Overview", "Head", "Left wrist", "Right wrist"]
                } else {
                    vec!["总览", "头部", "左腕", "右腕"]
                }
                .into_iter()
                .map(String::from)
                .collect(),
            );
    }
    fn update_pickers(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let visible: BTreeMap<Kind, Vec<ResourceMeta>> = Kind::ALL
            .into_iter()
            .map(|kind| {
                (
                    kind,
                    kind.records(s)
                        .into_iter()
                        .filter(|meta| self.training_record_visible(kind, &meta.reference, s))
                        .collect(),
                )
            })
            .collect();
        for (kind, picker) in &mut self.pickers {
            let records = Self::assembly_records(
                self.lab,
                self.section,
                &self.selections,
                *kind,
                s,
                visible[kind].clone(),
            );
            let labels = std::iter::once(if self.en {
                "Select…".to_owned()
            } else {
                "请选择…".to_owned()
            })
            .chain(resource_picker_labels(&records))
            .collect::<Vec<_>>();
            if picker
                .records
                .iter()
                .map(|m| (&m.reference, &m.name))
                .ne(records.iter().map(|m| (&m.reference, &m.name)))
            {
                picker.widget.as_drop_down().set_labels(cx, labels);
                picker.records = records;
            } else if picker.records.is_empty() {
                picker.widget.as_drop_down().set_labels(cx, labels);
            }
            let index = self
                .selections
                .get(kind)
                .and_then(|r| picker.records.iter().position(|m| &m.reference == r))
                .map(|i| i + 1)
                .unwrap_or(0);
            if picker.widget.as_drop_down().selected_item() != index {
                picker.widget.as_drop_down().set_selected_item(cx, index);
            }
        }
    }
    fn switch(&mut self, cx: &mut Cx, s: &RoboticsSnapshot, section: Section) {
        self.remember();
        self.close_compact_drawer(cx);
        self.layouts.insert(
            self.section,
            (
                self.root
                    .drop_down(cx, ids!(robotics_layout))
                    .selected_item(),
                self.root
                    .drop_down(cx, ids!(robotics_single_camera))
                    .selected_item(),
            ),
        );
        match section {
            Section::Rl => self.restore_workflow(true),
            Section::Capture | Section::Data | Section::Train => self.restore_workflow(false),
            _ => {}
        }
        self.pending_selection = None;
        let prev_section = self.section;
        self.section = section;
        if self.lab == Lab::Training && section == Section::Capture && prev_section != Section::Capture {
            self.capture_mode_needs_reconcile = true;
        } else if self.lab == Lab::Training && prev_section == Section::Capture && section != Section::Capture {
            let busy = self
                .runtime
                .with_real_capture(|rc| rc.is_busy_for_mode_switch())
                || self.real_capture_ui.last_serial_recording
                || self.real_capture_ui.last_serial_has_take;
            if !busy {
                dorobot_studio_core::real_teleop::set_real_capture_active(false);
                dorobot_studio_core::real_teleop::set_capture_effective_sim_mode(None);
            }
        }
        self.camera_geometry = None;
        self.clear_feedback(cx);
        let (mode, single) = if matches!(
            section,
            Section::Capture | Section::Train | Section::Rl | Section::Models
        ) {
            (0, 0)
        } else {
            self.layouts.get(&section).copied().unwrap_or((0, 0))
        };
        self.root
            .drop_down(cx, ids!(robotics_layout))
            .set_selected_item(cx, mode);
        self.root
            .drop_down(cx, ids!(robotics_single_camera))
            .set_selected_item(cx, single);
        self.build(cx, s);
        if let Some(task) = self.selected(Kind::Task) {
            if let Some(draft) = self.task_drafts.get(&(section, task.key())) {
                for (key, value) in draft {
                    self.set_field(cx, key, value);
                }
            } else if matches!(section, Section::Task | Section::Rl) {
                self.inspect(cx, s);
            }
        }
    }
    fn selected_record(&self, s: &RoboticsSnapshot) -> Option<Value> {
        let key = self.selected(self.section.resource())?.key();
        match self.section.resource() {
            Kind::Device => s
                .resources
                .devices
                .get(&key)
                .and_then(|v| serde_json::to_value(v).ok()),
            Kind::Scene => s
                .resources
                .scenes
                .get(&key)
                .and_then(|v| serde_json::to_value(v).ok()),
            Kind::Task => s
                .resources
                .tasks
                .get(&key)
                .and_then(|v| serde_json::to_value(v).ok()),
            Kind::Skill => s
                .resources
                .skill_instances
                .get(&key)
                .and_then(|v| serde_json::to_value(v).ok()),
            Kind::Dataset => s
                .resources
                .datasets
                .get(&key)
                .and_then(|v| serde_json::to_value(v).ok()),
            Kind::Model => s
                .resources
                .models
                .get(&key)
                .and_then(|v| serde_json::to_value(v).ok()),
            Kind::Orchestration => s
                .resources
                .orchestrations
                .get(&key)
                .and_then(|v| serde_json::to_value(v).ok()),
            Kind::Agent => s
                .resources
                .agents
                .get(&key)
                .and_then(|v| serde_json::to_value(v).ok()),
        }
    }
    pub(crate) fn inspect(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section == Section::Rl {
            self.configure_rl_task(cx, s);
            self.row_signature.clear();
            return;
        }
        let Some(record) = self.selected_record(s) else {
            return;
        };
        if matches!(
            self.section,
            Section::Device
                | Section::Scene
                | Section::Task
                | Section::Skill
                | Section::Orchestration
                | Section::Agent
        ) {
            for key in ["id", "name", "description"] {
                self.set_field(
                    cx,
                    key,
                    record["meta"][if key == "id" { "reference" } else { key }]
                        .clone()
                        .as_str()
                        .unwrap_or_default(),
                );
            }
            self.set_field(
                cx,
                "id",
                record["meta"]["reference"]["id"]
                    .as_str()
                    .unwrap_or_default(),
            );
            for key in [
                "contract",
                "configuration",
                "layout",
                "props",
                "call_schema",
                "arguments",
                "steps",
            ] {
                if self.fields.contains_key(key) {
                    self.set_field(
                        cx,
                        key,
                        serde_json::to_string_pretty(&record[key]).unwrap_or_default(),
                    );
                }
            }
            if self.section == Section::Task {
                for key in [
                    "timeout_sim_s",
                    "xy_tolerance_mm",
                    "minimum_lift_mm",
                    "continuous_stable_s",
                    "maximum_penetration_mm",
                ] {
                    if let Some(value) = record["conditions"][key].as_f64() {
                        self.set_field(cx, key, value);
                    }
                }
                self.set_field(
                    cx,
                    "observables",
                    serde_json::to_string_pretty(&record["conditions"]["observables"])
                        .unwrap_or_default(),
                );
                self.set_field(
                    cx,
                    "preconditions",
                    serde_json::to_string_pretty(&record["configuration"]["preconditions"])
                        .unwrap_or_else(|_| "{}".into()),
                );
                self.set_field(
                    cx,
                    "template",
                    record["configuration"]["template"]
                        .as_str()
                        .unwrap_or("custom"),
                );
                self.set_field(
                    cx,
                    "native_operation",
                    record["configuration"]["native_operation"]
                        .as_str()
                        .unwrap_or_default(),
                );
                if let Some(task) = self
                    .selected(Kind::Task)
                    .and_then(|r| s.resources.tasks.get(&r.key()))
                {
                    self.selections.insert(Kind::Scene, task.scene.clone());
                }
            }
            if self.section == Section::Agent {
                for key in ["provider", "endpoint", "system_prompt"] {
                    self.set_field(cx, key, record[key].as_str().unwrap_or_default());
                }
                self.set_field(
                    cx,
                    "llm_model",
                    record["model"].as_str().unwrap_or_default(),
                );
                self.set_field(
                    cx,
                    "tools",
                    serde_json::to_string_pretty(&record["skills"]).unwrap_or_default(),
                );
                self.set_field(
                    cx,
                    "instruction",
                    record["parameters"]["instruction"]
                        .as_str()
                        .unwrap_or_default(),
                );
                self.set_field(
                    cx,
                    "credential_env",
                    record["parameters"]["api_key_env"]
                        .as_str()
                        .unwrap_or_default(),
                );
                for key in ["rules", "arguments"] {
                    self.set_field(
                        cx,
                        key,
                        serde_json::to_string_pretty(&record["parameters"][key])
                            .unwrap_or_default(),
                    );
                }
                for (kind, key) in [
                    (Kind::Scene, "scene"),
                    (Kind::Task, "task"),
                    (Kind::Device, "device"),
                ] {
                    if let Ok(reference) =
                        serde_json::from_value::<ResourceRef>(record["parameters"][key].clone())
                    {
                        self.selections.insert(kind, reference);
                    }
                }
            }
            self.assembly_inspect(cx, &record);
            if self.section == Section::Orchestration {
                self.set_field(
                    cx,
                    "bindings",
                    serde_json::to_string_pretty(&record["parameters"]).unwrap_or_default(),
                );
            }
        }
        self.refresh_stable_id_badge(cx);
        self.row_signature.clear();
    }
    fn resource_rows(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let kind = self.section.resource();
        let query = self
            .root
            .text_input(cx, ids!(robotics_search))
            .text()
            .to_lowercase();
        let records: Vec<_> = kind
            .records(s)
            .into_iter()
            .filter(|meta| self.training_record_visible(kind, &meta.reference, s))
            .collect();
        let signature = format!(
            "{kind:?}|{query}|{:?}|{}",
            self.selected(kind),
            records
                .iter()
                .map(|m| format!("{}{}", m.reference.key(), m.name))
                .collect::<String>()
        );
        if signature == self.row_signature {
            return;
        }
        self.row_signature = signature;
        let parent = self.root.widget(cx, ids!(robotics_resource_rows));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear();
        }
        self.rows.clear();
        self.root
            .label(cx, ids!(robotics_resource_title))
            .set_text(cx, kind.title(self.en));
        for (index, meta) in records
            .iter()
            .filter(|m| {
                format!("{} {}", m.name, m.reference.key())
                    .to_lowercase()
                    .contains(&query)
            })
            .enumerate()
        {
            let widget = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.ResourceRow{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            widget.set_text(cx, &format!("{} · v{}", meta.name, meta.reference.version));
            let mut painted = widget.clone();
            let selected = if self.selected(kind).as_ref() == Some(&meta.reference) {
                1.0
            } else {
                0.0
            };
            script_apply_eval!(cx,painted,{draw_bg+:{on:#(selected)} draw_text+:{on:#(selected)}});
            Self::append(
                cx,
                &parent,
                &format!("robotics_resource_{index}"),
                widget.clone(),
            );
            self.rows.push((widget, meta.reference.clone()));
        }
        if self.rows.is_empty() {
            Self::label(
                cx,
                &parent,
                "robotics_empty_resources",
                self.tr(
                    "暂无记录；可新建定义或导入资源。",
                    "No records. Create a definition or import a resource.",
                ),
                true,
            );
        }
        self.theme = None;
    }
    fn version_meta(&self, s: &RoboticsSnapshot, kind: Kind) -> Result<ResourceMeta, String> {
        let raw_id = self.input("id").trim().to_owned();
        let name = self.input("name").trim().to_owned();
        let id = if let Some(sel) = self.selected(kind) {
            if !raw_id.is_empty() && raw_id != sel.id {
                return Err(crate::stable_id::enforce_immutable_id(&sel.id, &raw_id).unwrap_err());
            }
            sel.id.clone()
        } else if !raw_id.is_empty() {
            raw_id
        } else if let Some(prefix) = Self::id_prefix_for_section(self.section) {
            crate::stable_id::generate_stable_id(prefix, &name)
        } else {
            return Err(self
                .tr(
                    "ID 仅允许英文字母、数字、_、-、.",
                    "ID accepts ASCII letters, digits, _, - and .",
                )
                .into());
        };
        if id.is_empty()
            || id
                .chars()
                .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
        {
            return Err(self
                .tr(
                    "ID 仅允许英文字母、数字、_、-、.",
                    "ID accepts ASCII letters, digits, _, - and .",
                )
                .into());
        }
        let version = kind
            .records(s)
            .iter()
            .filter(|m| m.reference.id == id)
            .map(|m| m.reference.version)
            .max()
            .unwrap_or(0)
            + 1;
        Ok(ResourceMeta {
            reference: ResourceRef {
                id: id.clone(),
                version,
            },
            name: if name.is_empty() { id } else { name },
            description: self.input("description"),
        })
    }
    fn save(&self, s: &RoboticsSnapshot) -> Result<RoboticsIntent, String> {
        self.assembly_check(s)?;
        match self.section {
            Section::Device => Ok(RoboticsIntent::SaveDevice(DeviceDefinition {
                meta: self.version_meta(s, Kind::Device)?,
                contract: self.parse("contract")?,
                configuration: self.json("configuration")?,
                readiness: "unloaded".into(),
            })),
            Section::Scene => {
                let device = self.required(Kind::Device)?;
                let definition = s
                    .resources
                    .devices
                    .get(&device.key())
                    .ok_or("Missing device version")?;
                let mut scene = SceneDefinition {
                    meta: self.version_meta(s, Kind::Scene)?,
                    principal_device: device,
                    contract: definition.contract.clone(),
                    simulator: self.scene_editor_ui.selected_simulator,
                    layout: self.json("layout")?,
                    props: self.json("props")?,
                    robot_initial_pose: self.scene_editor_ui.state.robot_initial_pose,
                    builtin_sample: false,
                };
                if let Ok((rel, _abs)) = crate::scene_thumbnail::save_scene_thumbnail(
                    &s.data_root,
                    &scene,
                    Some(definition),
                ) {
                    if let Some(obj) = scene.layout.as_object_mut() {
                        obj.insert("thumbnail_rel_path".into(), serde_json::json!(rel));
                    }
                }
                Ok(RoboticsIntent::SaveScene(scene))
            }
            Section::Task => {
                let scene = self.required(Kind::Scene)?;
                let definition = s
                    .resources
                    .scenes
                    .get(&scene.key())
                    .ok_or("Missing scene version")?;
                let mut configuration = self.json("configuration")?;
                if !configuration.is_object() {
                    return Err("configuration: expected object".into());
                }
                configuration["preconditions"] = self.json("preconditions")?;
                configuration["template"] = json!(self.input("template"));
                let native = self.input("native_operation");
                if !native.trim().is_empty() {
                    configuration["native_operation"] = json!(native);
                } else {
                    configuration
                        .as_object_mut()
                        .unwrap()
                        .remove("native_operation");
                }
                let observables = self.json("observables")?;
                if observables.is_null() || observables == json!({}) {
                    return Err(self
                        .tr(
                            "请配置可观察的完成条件。",
                            "Configure observable completion conditions.",
                        )
                        .into());
                }
                let meta = self.version_meta(s, Kind::Task)?;
                self.attach_task_spec_on_save(s, &scene, &mut configuration, &meta)?;
                Ok(RoboticsIntent::SaveTask(TaskDefinition {
                    meta,
                    scene,
                    contract: definition.contract.clone(),
                    call_schema: self.json("call_schema")?,
                    conditions: SuccessConditions {
                        timeout_sim_s: self.number("timeout_sim_s")?,
                        xy_tolerance_mm: self.number("xy_tolerance_mm")?,
                        minimum_lift_mm: self.number("minimum_lift_mm")?,
                        continuous_stable_s: self.number("continuous_stable_s")?,
                        maximum_penetration_mm: self.number("maximum_penetration_mm")?,
                        observables,
                    },
                    configuration,
                }))
            }
            Section::Skill => {
                let task = self.required(Kind::Task)?;
                let definition = s
                    .resources
                    .skill_definitions
                    .values()
                    .find(|d| d.task == task)
                    .ok_or("Save a task first; the service generates its SkillDefinition")?;
                let task_definition = s
                    .resources
                    .tasks
                    .get(&task.key())
                    .ok_or("Missing task definition")?;
                let native = task_definition.configuration["native_operation"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty());
                let model = if native {
                    None
                } else {
                    Some(self.required(Kind::Model)?)
                };
                let arguments = self.json("arguments")?;
                Ok(RoboticsIntent::SaveSkill(SkillInstance {
                    meta: self.version_meta(s, Kind::Skill)?,
                    definition: definition.meta.reference.clone(),
                    device: self.required(Kind::Device)?,
                    model,
                    enabled: false,
                    arguments,
                }))
            }
            Section::Orchestration => {
                let steps: Vec<OrchestrationStep> = self.parse("steps")?;
                if steps.is_empty() {
                    return Err("Add at least one typed skill step".into());
                }
                for step in &steps {
                    if !step.arguments.is_object() {
                        return Err("Step arguments must be typed objects".into());
                    }
                }
                Ok(RoboticsIntent::SaveOrchestration(OrchestrationDefinition {
                    meta: self.version_meta(s, Kind::Orchestration)?,
                    steps,
                    parameters: self.assembly_sequence_parameters()?,
                }))
            }
            Section::Data => {
                let task = self.required(Kind::Task)?;
                let definition = s.resources.tasks.get(&task.key()).ok_or("Missing task")?;
                let path = PathBuf::from(self.input("path"));
                if !path.is_absolute() {
                    return Err("Dataset path must be absolute".into());
                }
                Ok(RoboticsIntent::ImportDataset(DatasetRecord {
                    meta: self.version_meta(s, Kind::Dataset)?,
                    task,
                    contract: definition.contract.clone(),
                    path,
                    episodes: 0,
                    validation: "not_validated".into(),
                }))
            }
            Section::Models => {
                let task = self.required(Kind::Task)?;
                let definition = s.resources.tasks.get(&task.key()).ok_or("Missing task")?;
                let path = PathBuf::from(self.input("path"));
                if !path.is_absolute() {
                    return Err("Model path must be absolute".into());
                }
                Ok(RoboticsIntent::ImportModel(ModelRecord {
                    meta: self.version_meta(s, Kind::Model)?,
                    contract: definition.contract.clone(),
                    path,
                    source_job: None,
                    training_step: None,
                    provenance: json!({"task":task,"scope":"unknown","imported":true}),
                }))
            }
            Section::Agent => Ok(RoboticsIntent::SaveAgent(AgentDefinition {
                meta: self.version_meta(s, Kind::Agent)?,
                provider: self.input("provider"),
                endpoint: self.input("endpoint"),
                model: self.input("llm_model"),
                system_prompt: self.input("system_prompt"),
                skills: self.parse("tools")?,
                parameters: self.assembly_agent_parameters(s,json!({"scene":self.required(Kind::Scene)?,"task":self.required(Kind::Task)?,"device":self.required(Kind::Device)?,"instruction":self.input("instruction"),"rules":self.json("rules")?,"api_key_env":self.input("credential_env"),"arguments":self.json("arguments")?}))?,
            })),
            _ => Err("This section does not save definitions".into()),
        }
    }
    fn parameters(&self) -> Value {
        let mut parameters = serde_json::Map::new();
        for (key, widget) in &self.fields {
            if key.starts_with("assembly_") || key == "sequence_timeout" || key == "rl_mode" {
                continue;
            }
            let text = widget.text();
            let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
            parameters.insert(key.clone(), value);
        }
        Value::Object(parameters)
    }
    fn request(&self, operation: JobOperation) -> JobRequest {
        let native_rl = self
            .native_rl_model_context
            .as_ref()
            .is_some_and(|(task, device)| {
                self.selected(Kind::Task).as_ref() == Some(task)
                    && self.selected(Kind::Device).as_ref() == Some(device)
            });
        let mut parameters = if matches!(
            operation,
            JobOperation::ValidateOrchestration | JobOperation::RunOrchestration
        ) {
            self.assembly_sequence_parameters()
                .unwrap_or_else(|_| json!({}))
        } else {
            self.parameters()
        };
        if operation == JobOperation::Collect {
            parameters["method"] = json!(self.capture_method);
        }
        if !matches!(operation, JobOperation::Collect | JobOperation::TestModel) {
            parameters.as_object_mut().unwrap().remove("episodes");
        }
        if matches!(
            operation,
            JobOperation::Collect
                | JobOperation::LoadModel
                | JobOperation::TestModel
                | JobOperation::RunModel
        ) {
            parameters.as_object_mut().unwrap().remove("timeout_sim_s");
        }
        if native_rl
            || operation != JobOperation::LoadModel
            || self.input("n_action_steps").trim().is_empty()
        {
            parameters.as_object_mut().unwrap().remove("n_action_steps");
        }
        if operation == JobOperation::LoadModel && self.fixed_example_mode && !native_rl {
            parameters["fixed_example_mode"] = json!(true);
            if let Some(episode) = &self.diagnostic_episode {
                parameters["diagnostic_episode"] = json!(episode);
            }
        }
        if self.section == Section::Skill
            && matches!(
                operation,
                JobOperation::LoadModel | JobOperation::UnloadModel
            )
        {
            parameters.as_object_mut().unwrap().retain(|key, _| {
                matches!(
                    key.as_str(),
                    "device" | "n_action_steps" | "fixed_example_mode" | "diagnostic_episode"
                )
            });
        }
        if matches!(operation, JobOperation::TrainAct | JobOperation::TrainRl) {
            if let Ok(Value::Object(recipe)) = self.json("recipe") {
                if let Some(values) = parameters.as_object_mut() {
                    values.remove("recipe");
                    for (key, value) in recipe {
                        values.entry(key).or_insert(value);
                    }
                }
            }
        }
        if operation == JobOperation::TrainRl {
            let values = parameters.as_object_mut().unwrap();
            for key in ["resume_mode", "checkpoint", "source_archive"] {
                values.remove(key);
            }
            // Dispatch is gated by rl_training_parameters; an invalid draft never
            // silently falls back to an old checkpoint in the serialized request.
            if let Ok(source) = self.rl_training_parameters() {
                values.extend(source);
            }
        }
        if operation == JobOperation::TrainAct {
            let values = parameters.as_object_mut().unwrap();
            values.insert("provider".into(), json!(self.policy_provider));
            values.remove("checkpoint");
            values.remove("resume_mode");
            if self.policy_provider == "act" {
                if let Some((_, path)) = &self.full_resume_source {
                    values.insert("checkpoint".into(), json!(path));
                    values.insert("resume_mode".into(), json!("full"));
                }
            }
        }
        if self.lab == Lab::Training && operation == JobOperation::TestModel {
            parameters["reset_before_test"] = json!(self.reset_before_test);
        }
        if matches!(
            operation,
            JobOperation::RunModel | JobOperation::InvokeSkill
        ) {
            parameters
                .as_object_mut()
                .unwrap()
                .remove("reset_before_test");
        }
        if self.lab == Lab::Training
            && self.section == Section::Models
            && matches!(operation, JobOperation::RunModel | JobOperation::TestModel)
            && self.exec_target_index != 0
        {
            parameters["execution_target_kind"] = json!(
                crate::policy_rollout::target_from_picker_index(self.exec_target_index)
            );
            if let Ok(v) = serde_json::to_value(self.current_execution_target()) {
                parameters["execution_target"] = v;
            }
        }
        if native_rl
            && matches!(
                operation,
                JobOperation::LoadModel | JobOperation::RunModel | JobOperation::TestModel
            )
        {
            for key in [
                "device",
                "n_action_steps",
                "fixed_example_mode",
                "diagnostic_episode",
                "diagnostic_source_episode",
            ] {
                parameters.as_object_mut().unwrap().remove(key);
            }
        }
        if matches!(
            operation,
            JobOperation::ValidateAgent | JobOperation::TestAgent
        ) {
            parameters["message"] = json!(self.input("instruction"));
        }
        let mut request = JobRequest {
            operation,
            task: self.selected(Kind::Task),
            scene: self.selected(Kind::Scene),
            model: self.selected(Kind::Model),
            dataset: self.selected(Kind::Dataset),
            skill: self.selected(Kind::Skill),
            orchestration: self.selected(Kind::Orchestration),
            robot_id: self.selected(Kind::Device).map(|r| r.id),
            parameters,
            agent: self.selected(Kind::Agent),
        };
        if operation == JobOperation::TrainAct {
            request.model = self
                .full_resume_source
                .as_ref()
                .map(|(reference, _)| reference.clone());
        }
        use JobOperation::*;
        if !(matches!(
            operation,
            LoadModel | UnloadModel | RunModel | TestModel | LoadSkill | UnloadSkill | InvokeSkill
        ) || (operation == TrainAct && self.full_resume_source.is_some())
            || (operation == TrainRl
                && self
                    .rl_training_parameters()
                    .ok()
                    .is_some_and(|p| p.contains_key("checkpoint"))
                && self.rl_source.as_ref().is_some_and(|(model, _)| {
                    self.selected(Kind::Model).as_ref() == Some(&model.meta.reference)
                })))
        {
            request.model = None;
        }
        if !matches!(
            operation,
            TrainAct | ValidateDataset | CleanDataset | PublishDataset
        ) {
            request.dataset = None;
        }
        if !matches!(operation, LoadSkill | UnloadSkill | InvokeSkill) {
            request.skill = None;
        }
        if !matches!(operation, ValidateOrchestration | RunOrchestration) {
            request.orchestration = None;
        }
        if !matches!(operation, ValidateAgent | TestAgent) {
            request.agent = None;
        }
        if matches!(
            operation,
            LoadScene | NativeOperation | ValidateOrchestration | RunOrchestration
        ) {
            request.task = None;
        }
        if matches!(
            operation,
            TrainAct | ValidateDataset | CleanDataset | PublishDataset
        ) {
            request.scene = None;
            request.robot_id = None;
        }
        request
    }
    fn model_metadata(&self, s: &RoboticsSnapshot) -> Option<crate::model_metadata::ModelMetadata> {
        self.selected(Kind::Model)
            .and_then(|reference| s.resources.models.get(&reference.key()))
            .map(crate::model_metadata::ModelMetadata::from_record)
    }
    fn task_conditions_summary(&self, s: &RoboticsSnapshot) -> String {
        let Some(task) = self
            .selected(Kind::Task)
            .and_then(|reference| s.resources.tasks.get(&reference.key()))
        else {
            return self
                .tr(
                    "请选择任务版本以查看权威验收条件。",
                    "Select a task version to inspect its authoritative acceptance conditions.",
                )
                .into();
        };
        if locomotion_task(task) {
            let profile = task.configuration["profile"]
                .as_str()
                .unwrap_or(&task.contract.robot_profile);
            let Some((spec, walk)) = native_specification(profile) else {
                return self
                    .tr(
                        "原生任务验收配方未确认",
                        "Native task evaluation specification unavailable",
                    )
                    .into();
            };
            let default_gate = if profile == "zealot-g1-stand23" {
                &spec["evaluation"]
            } else {
                &walk["promotion"]
            };
            let recorded_gate = self
                .selected(Kind::Model)
                .and_then(|r| s.resources.models.get(&r.key()))
                .filter(|model| model.contract == task.contract)
                .map(|model| {
                    &model.provenance["native_job"]["config"]["native_reference"]["threshold"]
                });
            let gate = recorded_gate
                .filter(|gate| gate["seconds"].is_number())
                .unwrap_or(default_gate);
            let command = &task.configuration["command"];
            if !command
                .as_array()
                .is_some_and(|values| values.len() == 3 && values.iter().all(Value::is_number))
            {
                return self
                    .tr(
                        "原生任务缺少冻结目标速度；请核对任务版本。",
                        "Native task has no pinned velocity command; inspect its saved version.",
                    )
                    .into();
            }
            return format!(
                "{} · {} sim s\n{}: {} m/s · yaw {} rad/s\n{}",
                task.meta.name,
                gate["seconds"].as_f64().unwrap_or_default(),
                self.tr("目标速度", "Target velocity"),
                serde_json::to_string(&json!([command[0], command[1]])).unwrap_or_default(),
                command[2],
                if profile == "zealot-g1-stand23" {
                    self.tr(
                        "站立：速度 / 转向 / 倾斜 / 漂移实测；无跌倒或重置。",
                        "Standing: measured velocity / yaw / tilt / drift; no falls or resets.",
                    )
                } else if profile == "zealot-g1-walk23-straight" {
                    self.tr("直行：原运动 / 力矩门禁及朝向 / 横向偏差联合判定。", "Straight walk: motion / torque gates plus heading / cross-track assessment.")
                } else {
                    self.tr(
                        "行走：实测运动跟踪与力矩门禁；无跌倒或重置。",
                        "Walking: measured tracking and torque gates; no falls or resets.",
                    )
                }
            );
        }
        let c = &task.conditions;
        format!(
            "{} · {}: {} sim s · XY: {} mm\n{} {} mm · {} {} s · {} {} mm",
            self.tr("任务验收", "Task acceptance"),
            self.tr("时限", "Timeout"),
            c.timeout_sim_s,
            c.xy_tolerance_mm,
            self.tr("最低抬升", "Minimum lift"),
            c.minimum_lift_mm,
            self.tr("稳定", "Stable"),
            c.continuous_stable_s,
            self.tr("最大穿透", "Maximum penetration"),
            c.maximum_penetration_mm
        )
    }

    fn sync_task_conditions(&self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section == Section::Task {
            let native = self
                .selected(Kind::Task)
                .and_then(|r| s.resources.tasks.get(&r.key()))
                .is_some_and(locomotion_task);
            for key in [
                "timeout_sim_s",
                "xy_tolerance_mm",
                "minimum_lift_mm",
                "continuous_stable_s",
                "maximum_penetration_mm",
            ] {
                self.root
                    .widget(
                        cx,
                        &[LiveId::from_str(&format!("robotics_field_row_{key}"))],
                    )
                    .set_visible(cx, !native);
            }
        }
        if matches!(
            self.section,
            Section::Capture | Section::Models | Section::Task | Section::Rl | Section::Skill
        ) {
            self.root
                .label(cx, ids!(robotics_task_conditions))
                .set_text(cx, &self.task_conditions_summary(s));
        }
    }
    fn model_test_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        let requested = if self.fields.contains_key("episodes") {
            self.input("episodes")
        } else {
            "1".into()
        };
        let episodes = match requested.parse::<u64>() {
            Ok(count) if count >= 1 => count,
            _ => {
                return Some(
                    self.tr(
                        "批量测试回合数必须为正整数。",
                        "Test episode count must be a positive integer.",
                    )
                    .into(),
                )
            }
        };
        if episodes <= 1 {
            return None;
        }
        let act = self.model_metadata(s).is_some_and(|metadata| {
            matches!(
                metadata.provider.as_deref(),
                Some("act" | "lerobot-act" | "diffusion" | "vqbet" | "hil_serl" | "smolvla")
            )
        }) || self
            .selected(Kind::Task)
            .and_then(|reference| s.resources.tasks.get(&reference.key()))
            .is_some_and(|task| task.contract.base_mode == BaseMode::Fixed);
        if act && (self.lab != Lab::Training || !self.reset_before_test) {
            return Some(self.tr("策略多回合测试须在训练页明确勾选“每回合初始化”；装配不隐式复位。","Multi-episode policy testing requires explicit per-episode initialization in Training; Assembly does not reset implicitly.").into());
        }
        None
    }
    fn model_load_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        if self.native_rl_task_selected(s) {
            return None;
        }
        let Some(metadata) = self.model_metadata(s) else {
            return None;
        };
        if metadata.diagnostic_only == Some(true) {
            if !metadata.fixed_example_available() {
                return Some(self.tr("来源缺少完整诊断范围、唯一回合或执行配置；请检查导入元数据。","Source diagnostic scope, unique episode or execution metadata is incomplete. Check the import.").into());
            }
            if !self.fixed_example_mode {
                return Some(self.tr("此模型仅限固定初态诊断，请显式勾选该模式并选择来源回合。","This model requires explicit fixed-initial-state diagnostic mode and source episode selection.").into());
            }
            if self
                .diagnostic_episode
                .as_ref()
                .is_none_or(|episode| !metadata.episode_ids.contains(episode))
            {
                return Some(
                    self.tr(
                        "请选择模型元数据声明的实际来源回合。",
                        "Select the actual source episode declared in model metadata.",
                    )
                    .into(),
                );
            }
        }
        let horizon = self.input("n_action_steps");
        if !horizon.trim().is_empty() {
            let steps = match horizon.parse::<u64>() {
                Ok(steps) if steps > 0 => steps,
                _ => {
                    return Some(
                        self.tr(
                            "执行步数必须为正整数。",
                            "Execution horizon must be a positive integer.",
                        )
                        .into(),
                    )
                }
            };
            if metadata.chunk_size.is_none_or(|chunk| steps > chunk) {
                return Some(self.tr("执行步数超过来源 chunk_size，或来源未提供该上限。","Execution horizon exceeds source chunk_size, or that source limit is unavailable.").into());
            }
        }
        None
    }
    fn native_rl_task_selected(&self, s: &RoboticsSnapshot) -> bool {
        self.selected(Kind::Task)
            .and_then(|r| s.resources.tasks.get(&r.key()))
            .zip(
                self.selected(Kind::Device)
                    .and_then(|r| s.resources.devices.get(&r.key())),
            )
            .is_some_and(|(task, device)| {
                task.contract == device.contract
                    && task.contract.base_mode == BaseMode::Floating
                    && matches!(
                        task.contract.robot_profile.as_str(),
                        "zealot-g1-stand23" | "zealot-g1-walk23" | "zealot-g1-walk23-straight"
                    )
            })
    }
    fn sync_model_controls(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if !self.model_section() {
            return;
        }
        let selected = self.selected(Kind::Model);
        let native_rl = self.native_rl_task_selected(s);
        if native_rl
            && self.native_rl_model_context.is_none()
            && (self.act_model_draft.is_none()
                || self
                    .diagnostic_model
                    .as_ref()
                    .and_then(|r| s.resources.models.get(&r.key()))
                    .is_some_and(|model| model.contract.base_mode == BaseMode::Fixed))
        {
            self.act_model_draft = Some(ActModelDraft {
                model: self.diagnostic_model.clone(),
                horizon: self.input("n_action_steps"),
                device: self.input("device"),
                fixed_example_mode: self.fixed_example_mode,
                diagnostic_episode: self.diagnostic_episode.clone(),
            });
        }
        if selected != self.diagnostic_model {
            self.diagnostic_model = selected.clone();
            self.fixed_example_mode = false;
            self.diagnostic_episode = None;
            self.diagnostic_episodes.clear();
            self.set_field(cx, "n_action_steps", "");
        }
        if !native_rl
            && self
                .act_model_draft
                .as_ref()
                .is_some_and(|draft| draft.model == selected)
        {
            let draft = self.act_model_draft.take().unwrap();
            self.set_field(cx, "n_action_steps", draft.horizon);
            self.set_field(cx, "device", draft.device);
            self.fixed_example_mode = draft.fixed_example_mode;
            self.diagnostic_episode = draft.diagnostic_episode;
        }
        self.native_rl_model_context = native_rl.then(|| {
            (
                self.selected(Kind::Task).unwrap(),
                self.selected(Kind::Device).unwrap(),
            )
        });
        let metadata = self.model_metadata(s).unwrap_or_default();
        self.root
            .widget(cx, ids!(robotics_model_diagnostic))
            .set_visible(cx, !native_rl && metadata.diagnostic_only == Some(true));
        for path in [
            ids!(robotics_fixed_example_mode) as &[LiveId],
            ids!(robotics_diagnostic_episode_label),
            ids!(robotics_diagnostic_episode),
            ids!(robotics_diagnostic_notice),
            ids!(robotics_label_n_action_steps),
            ids!(robotics_field_row_n_action_steps),
            ids!(robotics_field_row_device),
            ids!(robotics_label_device),
        ] {
            self.root.widget(cx, path).set_visible(cx, !native_rl);
        }
        for key in ["n_action_steps", "device"] {
            if let Some(field) = self.fields.get(key) {
                field.set_visible(cx, !native_rl);
            }
        }
        for action in &self.actions {
            if matches!(action.command, Command::SetExecutionHorizon(_)) {
                action.widget.set_visible(cx, !native_rl);
            } else if matches!(action.command, Command::PrepareFixedExample) {
                action
                    .widget
                    .set_visible(cx, !native_rl && self.fixed_example_visible(s));
            }
        }
        if native_rl {
            self.fixed_example_mode = false;
            self.diagnostic_episode = None;
            self.diagnostic_episodes.clear();
            self.set_field(cx, "n_action_steps", "");
            let profile = &s.resources.tasks[&self.selected(Kind::Task).unwrap().key()]
                .contract
                .robot_profile;
            let scope = format!("{}: {}\n{}", self.tr("原生 RL 任务", "Native RL task"), profile,
                self.tr("按冻结 runner 与实际报告验收；ACT 执行分块和固定示例不适用。", "Assessment follows the frozen runner and actual reports; ACT chunks and fixed examples do not apply."));
            self.root
                .label(cx, ids!(robotics_model_scope))
                .set_text(cx, &scope);
            self.root
                .label(cx, ids!(robotics_diagnostic_notice))
                .set_text(cx, "");
            return;
        }
        let available = metadata.fixed_example_available();
        let scope = format!(
            "{}: {}\n{}: {}\n{}: {}\nsource_n_action_steps: {} · chunk_size: {}",
            self.tr("提供方", "Provider"),
            metadata.provider.as_deref().unwrap_or("unknown"),
            self.tr("真实来源范围", "Actual source scope"),
            serde_json::to_string(&metadata.sampling_scope).unwrap_or_else(|_| "unknown".into()),
            self.tr("来源回合", "Source episodes"),
            if metadata.episode_ids.is_empty() {
                self.tr("未知", "unknown").into()
            } else {
                metadata.episode_ids.join(", ")
            },
            metadata
                .source_n_action_steps
                .map(|value| value.to_string())
                .unwrap_or_else(|| "unknown".into()),
            metadata
                .chunk_size
                .map(|value| value.to_string())
                .unwrap_or_else(|| "unknown".into())
        );
        self.root
            .label(cx, ids!(robotics_model_scope))
            .set_text(cx, &scope);
        let fixed = self.root.widget(cx, ids!(robotics_fixed_example_mode));
        fixed.set_disabled(cx, !available);
        if fixed.as_check_box().active(cx) != self.fixed_example_mode {
            fixed
                .as_check_box()
                .set_active(cx, self.fixed_example_mode, Animate::No);
        }
        let pick = self.root.widget(cx, ids!(robotics_diagnostic_episode));
        if self.diagnostic_episodes != metadata.episode_ids || self.diagnostic_episodes.is_empty() {
            self.diagnostic_episodes = metadata.episode_ids.clone();
            pick.as_drop_down().set_labels(
                cx,
                std::iter::once(
                    self.tr("请选择来源回合…", "Select source episode…")
                        .to_owned(),
                )
                .chain(self.diagnostic_episodes.iter().cloned())
                .collect(),
            );
        }
        if self
            .diagnostic_episode
            .as_ref()
            .is_some_and(|episode| !self.diagnostic_episodes.contains(episode))
        {
            self.diagnostic_episode = None;
        }
        let index = self
            .diagnostic_episode
            .as_ref()
            .and_then(|episode| {
                self.diagnostic_episodes
                    .iter()
                    .position(|value| value == episode)
            })
            .map(|index| index + 1)
            .unwrap_or(0);
        pick.as_drop_down().set_selected_item(cx, index);
        pick.set_disabled(cx, !available || !self.fixed_example_mode);
        let notice = if available {
            self.tr("仅重现来源回合；泛化未验证。加载不运行、不复位；测试复位须另行勾选。","Reproduces the source episode only; generalization is unverified. Loading neither runs nor resets; test reset is a separate choice.")
        } else if metadata.diagnostic_only == Some(false) {
            self.tr(
                "来源未声明诊断模式；执行范围仍以真实模型报告为准。",
                "Source is not marked diagnostic; execution scope follows actual model reports.",
            )
        } else {
            self.tr("诊断元数据缺失或不完整；固定模式不可用，请检查或重新导入来源元数据。","Diagnostic metadata is missing or incomplete. Fixed mode is unavailable; check or reimport source metadata.")
        };
        self.root
            .label(cx, ids!(robotics_diagnostic_notice))
            .set_text(cx, notice);
    }
    fn resume_source_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        let Some(reference) = self.selected(Kind::Model) else {
            return Some(self.tr("请先选择完整续训的来源模型版本；选模型本身不启用续训。","Select a source model version first. Selection alone does not enable continuation.").into());
        };
        let Some(model) = s.resources.models.get(&reference.key()) else {
            return Some(
                self.tr(
                    "来源模型版本不可用，请重新选择。",
                    "Source model version is unavailable; select it again.",
                )
                .into(),
            );
        };
        let metadata = crate::model_metadata::ModelMetadata::from_record(model);
        let scope = &metadata.sampling_scope;
        // Import adds this exact sentinel when the original manifest declares
        // no scope. It is unknown metadata, not an episode restriction; the
        // worker still verifies the original checkpoint's resume contract.
        let imported_unknown = scope == &json!({"kind":"unknown","episode_ids":[]});
        let scoped = !imported_unknown
            && !scope.is_null()
            && scope != &json!({})
            && scope != &json!([])
            && scope != &json!("")
            && scope != &json!(false);
        if metadata.diagnostic_only == Some(true) || scoped {
            return Some(self.tr("诊断 / 单回合来源不能作为完整发布集的完整续训来源；后端仍会严格核对原始范围。","Diagnostic or episode-scoped checkpoints cannot become full-release continuation sources; the backend also checks the retained scope.").into());
        }
        None
    }
    fn training_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        let batch = self.input("batch_size").parse::<u64>().ok();
        let micro = self.input("microbatch_size").parse::<u64>().ok();
        if !matches!((batch,micro),(Some(batch),Some(micro))if (1..=256).contains(&batch)&&(1..=batch).contains(&micro))
        {
            return Some(
                self.tr(
                    "批量须满足 1 ≤ 微批量 ≤ 总批大小 ≤ 256，且均为整数。",
                    "Batches must be integers with 1 ≤ microbatch ≤ effective batch ≤ 256.",
                )
                .into(),
            );
        }
        let recipe = match self.json("recipe") {
            Ok(Value::Object(recipe)) => recipe,
            Ok(_) => {
                return Some(
                    self.tr(
                        "其他训练参数必须为 JSON 对象。",
                        "Other training parameters must be a JSON object.",
                    )
                    .into(),
                )
            }
            Err(reason) => return Some(reason),
        };
        if recipe.contains_key("checkpoint") || recipe.contains_key("resume_mode") {
            return Some(self.tr("续训来源请使用“从所选模型完整续训”，并删除 JSON 中的 checkpoint / resume_mode 重复项。","Use the explicit full-continuation option; remove checkpoint / resume_mode from the JSON parameters.").into());
        }
        if recipe
            .get("diagnostic_episode")
            .is_some_and(|value| !value.is_null())
        {
            return Some(
                self.tr(
                    "完整发布集训练不能改为单回合诊断范围。",
                    "Full-release training cannot change to a single-episode diagnostic scope.",
                )
                .into(),
            );
        }
        if let Some((reference, path)) = &self.full_resume_source {
            if let Some(reason) = self.resume_source_reason(s) {
                return Some(reason);
            }
            if self.selected(Kind::Model).as_ref() != Some(reference)
                || s.resources
                    .models
                    .get(&reference.key())
                    .is_none_or(|model| &model.path != path)
            {
                return Some(
                    self.tr(
                        "续训来源已改变，请重新明确勾选所选版本。",
                        "Continuation source changed; explicitly select the current version again.",
                    )
                    .into(),
                );
            }
        }
        None
    }
    fn sync_training_controls(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section != Section::Train {
            return;
        }
        let reason = self.resume_source_reason(s);
        let checkbox = self.root.widget(cx, ids!(robotics_full_resume));
        let active = self.full_resume_source.is_some();
        checkbox.set_disabled(cx, reason.is_some() && !active);
        if checkbox.as_check_box().active(cx) != active {
            checkbox.as_check_box().set_active(cx, active, Animate::No);
        }
        let changed = self
            .full_resume_source
            .as_ref()
            .filter(|(reference, _)| self.selected(Kind::Model).as_ref() != Some(reference));
        let description = if let Some((reference, _)) = changed {
            format!("{}: {}\n{}",self.tr("已明确绑定的续训来源","Explicitly bound continuation source"),reference.key(),self.tr("当前选择已改变；请取消并重新勾选续训来源。不会自动改为从头训练。","Current selection changed. Clear and reselect the continuation source; this never falls back to fresh training."))
        } else if let Some(reason) = reason {
            reason
        } else if let Some(reference) = self.selected(Kind::Model) {
            let model = &s.resources.models[&reference.key()];
            format!(
                "{}: {}\n{}\n{}",
                self.tr("所选来源", "Selected source"),
                reference.key(),
                style::compact_display_path(&model.path, &s.data_root, self.en),
                if active {
                    self.tr("明确请求完整续训；后端验证完整状态、配方与发布集一致性，拒绝原因保留在作业报告。","Full continuation is explicitly requested. Backend checks complete state, recipe and release compatibility; rejection reasons remain in the job report.")
                } else {
                    self.tr("当前从头训练，不发送所选模型作为来源。","Fresh training: the selected model is not sent as an initialization source.")
                }
            )
        } else {
            String::new()
        };
        self.root
            .label(cx, ids!(robotics_resume_source))
            .set_text(cx, &description);
    }
    fn set_full_resume(&mut self, s: &RoboticsSnapshot, enabled: bool) -> Result<(), String> {
        if !enabled {
            self.full_resume_source = None;
            return Ok(());
        }
        if let Some(reason) = self.resume_source_reason(s) {
            return Err(reason);
        }
        let reference = self.required(Kind::Model)?;
        let model = s
            .resources
            .models
            .get(&reference.key())
            .ok_or("Source model version is unavailable")?;
        self.full_resume_source = Some((reference, model.path.clone()));
        Ok(())
    }
    fn refresh_rl_source(&mut self, s: &RoboticsSnapshot) {
        if self.section != Section::Rl {
            return;
        }
        let selected = self
            .selected(Kind::Model)
            .and_then(|r| s.resources.models.get(&r.key()));
        if selected.map(|m| (&m.meta.reference, &m.path))
            == self
                .rl_source
                .as_ref()
                .map(|(m, _)| (&m.meta.reference, &m.path))
        {
            return;
        }
        self.rl_source = selected.map(|model| {
            let sidecar = model.path.with_extension("json");
            let metadata = std::fs::metadata(&sidecar)
                .ok()
                .filter(|m| m.len() <= 1_048_576)
                .and_then(|_| std::fs::read(&sidecar).ok())
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(Value::Null);
            (model.clone(), metadata)
        });
    }
    fn rl_mode(&self) -> String {
        let explicit = self.input("rl_mode");
        if !explicit.is_empty() {
            return explicit;
        }
        self.json("recipe")
            .ok()
            .and_then(|v| v["resume_mode"].as_str().map(String::from))
            .unwrap_or_else(|| "fresh".into())
    }
    fn rl_training_parameters(&self) -> Result<serde_json::Map<String, Value>, String> {
        let fail = |zh, en| self.tr(zh, en).to_string();
        let recipe = self.json("recipe")?;
        let recipe = recipe.as_object().ok_or_else(|| {
            fail(
                "RL 高级配方须为 JSON 对象。",
                "RL advanced recipe must be a JSON object.",
            )
        })?;
        let mode = self.rl_mode();
        if !matches!(
            mode.as_str(),
            "fresh" | "warm_start" | "optimizer_resume_new_episodes"
        ) {
            return Err(fail("请选择全新训练、权重初始化或优化器续训；旧配方模式无效。","Choose fresh, warm start or optimizer continuation; the legacy recipe mode is invalid."));
        }
        let explicit = !self.input("rl_mode").is_empty();
        if explicit
            && recipe
                .get("resume_mode")
                .is_some_and(|v| v.as_str() != Some(mode.as_str()))
        {
            return Err(fail("训练方式与高级配方 resume_mode 冲突；请删除重复项或明确改为相同方式。","Training initialization conflicts with recipe resume_mode. Remove the duplicate or make both modes agree."));
        }
        let mut values = serde_json::Map::from_iter([("resume_mode".into(), json!(mode))]);
        if mode == "fresh" {
            if ["checkpoint", "source_archive"].iter().any(|key| {
                recipe
                    .get(*key)
                    .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
            }) {
                return Err(fail("全新训练不能携带高级配方来源；请清除 checkpoint / source_archive 或明确选择续训方式。","Fresh training cannot consume recipe sources. Clear checkpoint / source_archive or explicitly choose a continuation mode."));
            }
            return Ok(values);
        }
        let selected = self
            .rl_source
            .as_ref()
            .filter(|(m, _)| self.selected(Kind::Model).as_ref() == Some(&m.meta.reference));
        let legacy_checkpoint = recipe
            .get("checkpoint")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());
        let legacy_archive = recipe
            .get("source_archive")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());
        if explicit && selected.is_none() {
            return Err(fail("请选择训练来源模型的确切版本；选择版本不会自动加载或训练。","Select the exact training source model version. Selection does not load or train it."));
        }
        if let Some((model, _)) = selected {
            if legacy_checkpoint.is_some_and(|path| PathBuf::from(path) != model.path) {
                return Err(fail("所选训练来源与高级配方 checkpoint 不同；请清除重复来源后重试。","The selected source differs from recipe checkpoint. Clear the duplicate source before submitting."));
            }
            values.insert("checkpoint".into(), json!(model.path));
        } else if let Some(path) = legacy_checkpoint {
            values.insert("checkpoint".into(), json!(path));
        }
        if mode == "warm_start" {
            if !values.contains_key("checkpoint") {
                return Err(fail(
                    "权重初始化需要明确的模型来源。",
                    "Warm start requires an explicit source checkpoint.",
                ));
            }
            if legacy_archive.is_some() {
                return Err(fail(
                    "权重初始化不使用优化器存档；请清除高级配方 source_archive。",
                    "Warm start does not consume optimizer state. Clear recipe source_archive.",
                ));
            }
            return Ok(values);
        }
        let declared = selected
            .and_then(|(_, metadata)| metadata["training_archive"].as_str())
            .filter(|v| !v.is_empty());
        if let (Some(actual), Some(legacy)) = (declared, legacy_archive) {
            if PathBuf::from(actual) != PathBuf::from(legacy) {
                return Err(fail(
                    "所选模型的续训存档与高级配方 source_archive 冲突。",
                    "Selected model continuation archive conflicts with recipe source_archive.",
                ));
            }
        }
        // An explicit model choice must have a declared archive, not a guessed
        // sibling directory or an unrelated hand-written path. Legacy recipes
        // remain usable until the user explicitly switches initialization.
        let archive = if explicit {
            declared
        } else {
            declared.or(legacy_archive)
        }
        .ok_or_else(|| {
            fail(
                "所选模型没有已提交的优化器存档；可改用权重初始化。",
                "The source has no committed optimizer archive. Use warm start for weights only.",
            )
        })?;
        let manifest_path = PathBuf::from(archive).join("manifest.json");
        let manifest:Value=std::fs::metadata(&manifest_path).ok().filter(|m|m.len()<=65_536)
            .and_then(|_|std::fs::read(&manifest_path).ok()).and_then(|bytes|serde_json::from_slice(&bytes).ok())
            .ok_or_else(||fail("无法读取来源优化器存档；后端仍会校验完整存档、哈希和配方。","Cannot read the source optimizer archive. The backend also verifies the complete archive, hashes and recipe."))?;
        let seed = manifest["seed"].as_u64().filter(|v| *v <= u32::MAX as u64);
        let horizon = manifest["schedule_horizon"]
            .as_u64()
            .filter(|v| (1..=500).contains(v));
        let completed = manifest["completed_updates"].as_u64();
        let (Some(seed), Some(horizon), Some(completed)) = (seed, horizon, completed) else {
            return Err(fail(
                "续训存档缺少有效种子或计划计数。",
                "Continuation archive lacks valid seed or schedule counters.",
            ));
        };
        let seeds = self.json("seeds")?;
        let requested_horizon = self.input("schedule_horizon").parse::<u64>().ok();
        let iterations = self
            .input("iterations")
            .parse::<u64>()
            .ok()
            .filter(|v| (1..=500).contains(v));
        if seeds != json!([seed])
            || requested_horizon != Some(horizon)
            || iterations
                .is_none_or(|n| completed.checked_add(n).is_none_or(|total| total > horizon))
        {
            return Err(format!("{} seed={seed} · schedule_horizon={horizon} · completed={completed}",self.tr("优化器续训必须沿用原种子与计划终点，新增迭代不能超过剩余预算：","Optimizer continuation must retain the original seed and horizon, within its remaining update budget:")));
        }
        values.insert("source_archive".into(), json!(archive));
        Ok(values)
    }
    fn rl_training_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        if let Err(reason) = self.rl_training_parameters() {
            return Some(reason);
        }
        if self.rl_mode() != "fresh" {
            if let Some(model) = self
                .selected(Kind::Model)
                .and_then(|r| s.resources.models.get(&r.key()))
            {
                if self.rl_source.as_ref().is_none_or(|(cached, _)| {
                    cached.path != model.path || cached.meta.reference != model.meta.reference
                }) {
                    return Some(
                        self.tr(
                            "训练来源已变化，请重新选择模型版本。",
                            "Training source changed. Select the model version again.",
                        )
                        .into(),
                    );
                }
                if let Some(task) = self
                    .selected(Kind::Task)
                    .and_then(|r| s.resources.tasks.get(&r.key()))
                {
                    if !task.contract.incompatibilities(&model.contract).is_empty() {
                        return Some(self.tr("训练来源模型与当前任务合同不兼容。","Training source model is incompatible with the current task contract.").into());
                    }
                }
            }
        }
        None
    }
    fn sync_rl_training_controls(&mut self, cx: &mut Cx) {
        if self.section != Section::Rl {
            return;
        }
        let mode = self.rl_mode();
        let index = match mode.as_str() {
            "warm_start" => 1,
            "optimizer_resume_new_episodes" => 2,
            _ => 0,
        };
        let picker = self.root.drop_down(cx, ids!(robotics_rl_initialization));
        if picker.selected_item() != index {
            picker.set_selected_item(cx, index);
        }
        let summary = if mode == "fresh" {
            self.tr("全新权重；上方模型仅用于测试，不作为训练底模。","Fresh weights. The model above is for testing and is not used as a training source.").into()
        } else if let Some((model, _)) = self
            .rl_source
            .as_ref()
            .filter(|(m, _)| self.selected(Kind::Model).as_ref() == Some(&m.meta.reference))
        {
            format!(
                "{} · {} v{}\n{}",
                self.tr("训练来源", "Training source"),
                model.meta.name,
                model.meta.reference.version,
                model.path.file_name().unwrap_or_default().to_string_lossy()
            )
        } else if self.input("rl_mode").is_empty() {
            self.tr("使用高级配方明确记录的训练来源；切换方式后需选择模型版本。","Using the source explicitly recorded in the advanced recipe. Selecting an initialization requires a model version.").into()
        } else {
            self.tr(
                "请选择训练来源模型版本；仅选择不会加载或执行。",
                "Select a training source model version. Selection does not load or execute it.",
            )
            .into()
        };
        self.root
            .label(cx, ids!(robotics_rl_training_source))
            .set_text(cx, &summary);
    }
    fn job_reason(&self, s: &RoboticsSnapshot, operation: JobOperation) -> Option<String> {
        if let Some(reason) = self.training_workflow_reason(s, operation) {
            return Some(reason);
        }
        if let Some(reason) = self.assembly_job_reason(s, operation) {
            return Some(reason);
        }
        let imported = self
            .selected(Kind::Scene)
            .as_ref()
            .and_then(|r| s.resources.scenes.get(&r.key()))
            .is_some_and(|scene| scene.contract.robot_profile.starts_with("imported:"));
        if imported {
            return Some(self.tr("导入本体尚未完成仿真、采集和训练适配；可在机器人管理中预览和配置。","Imported robot adapters for simulation, capture and training are not qualified. Preview and configure it in Robots.").into());
        }
        if !s.worker_available {
            return Some(
                self.tr(
                    "运行端未配置；请先配置正式 worker 入口。",
                    "Runtime unavailable. Configure the canonical worker entry first.",
                )
                .into(),
            );
        }
        let kinds: &[Kind] = match operation {
            JobOperation::LoadScene => &[Kind::Scene],
            JobOperation::Collect => &[Kind::Scene, Kind::Task],
            JobOperation::TrainAct => &[Kind::Task, Kind::Dataset],
            JobOperation::TrainRl => &[Kind::Scene, Kind::Task],
            JobOperation::ValidateDataset
            | JobOperation::CleanDataset
            | JobOperation::PublishDataset => &[Kind::Dataset],
            JobOperation::TestModel
            | JobOperation::RunModel
            | JobOperation::LoadModel
            | JobOperation::UnloadModel => &[Kind::Task, Kind::Scene, Kind::Model],
            JobOperation::TestAgent | JobOperation::ValidateAgent => {
                &[Kind::Scene, Kind::Device, Kind::Task, Kind::Agent]
            }
            JobOperation::RunOrchestration | JobOperation::ValidateOrchestration => {
                &[Kind::Scene, Kind::Device, Kind::Orchestration]
            }
            JobOperation::InvokeSkill | JobOperation::LoadSkill | JobOperation::UnloadSkill => {
                &[Kind::Scene, Kind::Device, Kind::Skill]
            }
            JobOperation::NativeOperation => &[Kind::Scene, Kind::Device],
        };
        for kind in kinds {
            if let Err(reason) = self.required(*kind) {
                return Some(reason);
            }
        }
        if operation == JobOperation::TestModel {
            if let Some(reason) = self.model_test_reason(s) {
                return Some(reason);
            }
        }
        if operation == JobOperation::LoadModel {
            if let Some(reason) = self.model_load_reason(s) {
                return Some(reason);
            }
        }
        if operation == JobOperation::TestModel
            && self
                .model_metadata(s)
                .is_some_and(|metadata| metadata.diagnostic_only == Some(true))
            && self.input("episodes").parse::<u64>().unwrap_or(1) != 1
        {
            return Some(self.tr("单一来源回合诊断不允许批量宣称泛化；请设为 1 回合。","Single-source-episode diagnostics require one trial; batch trials cannot establish generalization.").into());
        }
        if matches!(
            operation,
            JobOperation::Collect
                | JobOperation::LoadSkill
                | JobOperation::InvokeSkill
                | JobOperation::RunModel
                | JobOperation::TestModel
                | JobOperation::TestAgent
                | JobOperation::RunOrchestration
                | JobOperation::NativeOperation
        ) {
            if s.loaded_scene.is_none() {
                return Some(
                    self.tr(
                        "请先加载场景，选择场景不等于已加载。",
                        "Load the scene first. Selection does not load resources.",
                    )
                    .into(),
                );
            }
            if self.selected(Kind::Scene).as_ref() != s.loaded_scene.as_ref() {
                return Some(
                    self.tr(
                        "所选场景版本尚未加载。",
                        "The selected scene version is not loaded.",
                    )
                    .into(),
                );
            }
        }
        if matches!(operation, JobOperation::RunModel | JobOperation::TestModel) {
            if self
                .selected(Kind::Model)
                .is_none_or(|reference| !s.loaded_models.contains(&reference))
            {
                return Some(
                    self.tr(
                        "请先显式加载所选固定模型版本。",
                        "Explicitly load the selected fixed model version first.",
                    )
                    .into(),
                );
            }
        }
        if matches!(
            operation,
            JobOperation::LoadSkill | JobOperation::InvokeSkill
        ) {
            if let Some(skill) = self
                .selected(Kind::Skill)
                .and_then(|r| s.resources.skill_instances.get(&r.key()))
            {
                if !s.resources.skill_is_enabled(&skill.meta.reference) {
                    return Some(
                        self.tr(
                            "请先启用当前能力实例修订。",
                            "Enable this skill instance revision first.",
                        )
                        .into(),
                    );
                }
                if operation == JobOperation::LoadSkill
                    && skill
                        .model
                        .as_ref()
                        .is_some_and(|r| !s.loaded_models.contains(r))
                {
                    return Some(
                        self.tr(
                            "请先加载该能力绑定的固定模型版本。",
                            "Load the fixed model version bound to this skill first.",
                        )
                        .into(),
                    );
                }
                if operation == JobOperation::InvokeSkill
                    && !s.loaded_skills.contains_key(&skill.meta.reference.key())
                {
                    return Some(
                        self.tr(
                            "请先加载当前能力实例的实际资源。",
                            "Load this skill instance's actual resources first.",
                        )
                        .into(),
                    );
                }
            }
        }
        if operation == JobOperation::TrainAct {
            if let Some(reason) = self.training_reason(s) {
                return Some(reason);
            }
            if let Some(dataset) = self
                .selected(Kind::Dataset)
                .and_then(|r| s.resources.datasets.get(&r.key()))
            {
                if Some(&dataset.task) != self.selections.get(&Kind::Task) {
                    return Some(
                        self.tr(
                            "数据绑定的任务版本与当前选择不一致。",
                            "Dataset task version differs from the selected task.",
                        )
                        .into(),
                    );
                }
            }
        }
        if matches!(
            operation,
            JobOperation::LoadModel
                | JobOperation::RunModel
                | JobOperation::TestModel
                | JobOperation::LoadSkill
                | JobOperation::InvokeSkill
        ) {
            if let (Some(task), Some(model)) = (
                self.selected(Kind::Task)
                    .and_then(|r| s.resources.tasks.get(&r.key())),
                self.selected(Kind::Model)
                    .and_then(|r| s.resources.models.get(&r.key())),
            ) {
                let errors = task.contract.incompatibilities(&model.contract);
                if !errors.is_empty() {
                    return Some(format!(
                        "{}: {}",
                        self.tr("合同不兼容", "Contract incompatible"),
                        errors.join(", ")
                    ));
                }
            }
        }
        if operation == JobOperation::TrainRl {
            if let Some(reason) = self.rl_training_reason(s) {
                return Some(reason);
            }
            if let Some(task) = self
                .selected(Kind::Task)
                .and_then(|r| s.resources.tasks.get(&r.key()))
            {
                if task.contract.base_mode != BaseMode::Floating {
                    return Some(self.tr("RL 需使用浮动基座合同，不能复用固定基座抓放场景。","RL requires a floating-base contract; fixed-base grasp scenes are incompatible.").into());
                }
            }
        }
        if matches!(
            operation,
            JobOperation::TestAgent | JobOperation::RunOrchestration
        ) {
            let request = self.request(operation);
            for reference in s.resources.request_skill_refs(&request) {
                if !s.resources.skill_is_enabled(&reference) {
                    return Some(format!(
                        "{} {}",
                        self.tr("能力实例已禁用：", "Skill instance is disabled:"),
                        reference.key()
                    ));
                }
            }
            if validation_receipt(s, &request).is_none() {
                return Some(self.tr("请先保存、校验当前版本、规则与工具，并等待运行端确认通过。","Save and validate current versions, rules and tools; wait for runtime approval.").into());
            }
        }
        if matches!(
            operation,
            JobOperation::TestAgent
                | JobOperation::ValidateAgent
                | JobOperation::ValidateOrchestration
                | JobOperation::RunOrchestration
        ) && self.frozen_draft_changed(s)
        {
            return Some(
                self.tr(
                    "配置已修改，请先保存新版本再校验。",
                    "Configuration changed. Save a new version before validation.",
                )
                .into(),
            );
        }
        None
    }
    fn native_reason(&self, s: &RoboticsSnapshot, action: &str) -> Option<String> {
        if let Some(reason) = self.job_reason(s, JobOperation::NativeOperation) {
            return Some(reason);
        }
        let name = match action {
            "reset" => "home",
            "ee_move" | "ee_rotate" => "move_end_effector",
            other => other,
        };
        let entry = s
            .latest_frame
            .as_ref()
            .and_then(|frame| frame.scene["snapshot"]["native_operations"].as_array())
            .and_then(|rows| rows.iter().find(|entry| entry["id"] == name));
        match entry {
            Some(entry) if entry["available"] == true => None,
            Some(entry) => Some(
                entry["reason"]
                    .as_str()
                    .unwrap_or("Operation unavailable")
                    .into(),
            ),
            None => Some(
                self.tr(
                    "运行端尚未声明此原生动作。",
                    "Runtime has not declared this native operation.",
                )
                .into(),
            ),
        }
    }
    fn command_reason(&self, s: &RoboticsSnapshot, command: &Command) -> Option<String> {
        match command{
        Command::PrepareFixedExample=>self.prepare_fixed_example_reason(s),
        Command::PrepareTaskInitialState=>self.task_initial_state_reason(s),
        Command::Skill("remove")=>self.skill_removal_reason(s),
        Command::SetExecutionHorizon(steps)=>if self.model_metadata(s).is_some_and(|metadata|matches!(metadata.provider.as_deref(),Some("act"|"lerobot-act"|"diffusion"|"vqbet"|"smolvla"))&&metadata.chunk_size.is_some_and(|chunk|*steps>=1&&*steps<=chunk)){None}else{Some(self.tr("来源元数据未确认策略 chunk_size，无法设置此执行步数。","Source metadata does not confirm a policy chunk_size that permits this horizon.").into())},
        Command::Job(op)=>self.job_reason(s,*op),Command::LoadScene=>self.job_reason(s,JobOperation::LoadScene),
        Command::Capture("start")if self.input("episodes").parse::<u64>().ok().is_none_or(|episodes|episodes<1)=>Some(self.tr("采集片段目标必须为正整数。","Capture episode target must be a positive integer.").into()),
        Command::Capture(action)=>self.job_reason(s,JobOperation::Collect).or_else(||{let active=s.jobs.values().any(|j|j.request.operation==JobOperation::Collect&&!j.phase.terminal()&&j.request.task==self.selected(Kind::Task));if *action=="start"&&active{Some(self.tr("当前任务已有活动采集；请使用片段控制。","This task already has an active capture session. Use episode controls.").into())}else if *action!="start"&&!active{Some(self.tr("没有当前任务的活动采集会话。","No active capture session for this task.").into())}else{None}}),
        Command::Skill(action)=>if matches!(*action,"enable"|"disable"){self.skill_activation_reason(s,*action=="enable")}else if *action=="pause"{self.native_reason(s,"pause").or_else(||if s.jobs.values().any(|job|job.request.skill==self.selected(Kind::Skill)&&!job.phase.terminal()){None}else{Some(self.tr("当前能力没有活动调用。","This skill has no active invocation.").into())})}else{self.job_reason(s,match *action{"load"=>JobOperation::LoadSkill,"unload"=>JobOperation::UnloadSkill,_=>JobOperation::InvokeSkill})},
        Command::Native(action)=>self.native_reason(s,action),
        Command::CalibratePhysics => if !s.data_root.is_absolute() {
            Some(self.tr("请先配置工作区数据目录。", "Configure a robotics data root first.").into())
        } else {
            None
        },
        Command::ExportEdgeOnnx => if let Err(reason) = self.required(Kind::Model) {
            Some(reason)
        } else if !s.data_root.is_absolute() {
            Some(self.tr("请先配置工作区数据目录。", "Configure a robotics data root first.").into())
        } else {
            None
        },
        Command::ValidateAgent|Command::CompileCondition=>self.job_reason(s,JobOperation::ValidateAgent),Command::ValidateOrchestration=>self.job_reason(s,JobOperation::ValidateOrchestration),
        Command::AdoptCondition=>if self.selected_job.as_ref().and_then(|id|s.jobs.get(id)).is_some_and(|j|j.phase==JobPhase::Completed&&j.evidence.get("condition_draft").is_some()){None}else{Some(self.tr("请在历史中选中条件转换报告。","Select a condition-conversion report in history.").into())},_=>None,
    }
    }
    fn skill_activation_reason(&self, s: &RoboticsSnapshot, enabled: bool) -> Option<String> {
        let reference = match self.required(Kind::Skill) {
            Ok(reference) => reference,
            Err(reason) => return Some(reason),
        };
        if s.resources.removed_skill_ids.contains(&reference.id) {
            return Some(
                self.tr("此能力实例已移除。", "This skill instance was removed.")
                    .into(),
            );
        }
        if !s.resources.skill_instances.contains_key(&reference.key()) {
            return Some(
                self.tr("能力版本不存在。", "Skill version does not exist.")
                    .into(),
            );
        }
        if enabled == s.resources.skill_is_enabled(&reference) {
            return Some(
                self.tr(
                    "此实例已处于该启用状态。",
                    "This instance already has that activation state.",
                )
                .into(),
            );
        }
        if !enabled {
            if let Some(job) = s.skill_disable_blocker(&reference.id) {
                return Some(format!(
                    "{} {} ({})",
                    self.tr(
                        "请先停止或取消此任务，等待结束后再禁用：",
                        "Stop or cancel this job and wait for it to finish before disabling:"
                    ),
                    job.id,
                    localize_job_phase(job.phase, self.en)
                ));
            }
        }
        None
    }
    fn skill_removal_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        let reference = match self.required(Kind::Skill) {
            Ok(r) => r,
            Err(e) => return Some(e),
        };
        if s.resources.removed_skill_ids.contains(&reference.id) {
            return Some(
                self.tr("此能力实例已移除。", "This skill instance was removed.")
                    .into(),
            );
        }
        if !s.resources.skill_instances.contains_key(&reference.key()) {
            return Some(
                self.tr("能力版本不存在。", "Skill version does not exist.")
                    .into(),
            );
        }
        let blockers = s.skill_removal_blockers(&reference.id);
        (!blockers.is_empty()).then(|| format!("{}\n{}", self.tr("请先停止依赖作业、卸载所有版本、禁用能力，并修改最新 Agent／编排引用：", "Stop dependent jobs, unload all versions, disable the skill and revise current Agent/orchestration references:"), blockers.join("\n")))
    }
    fn fixed_example_visible(&self, s: &RoboticsSnapshot) -> bool {
        self.section == Section::Models
            && self.model_metadata(s).is_some_and(|m| {
                matches!(m.provider.as_deref(), Some("act" | "lerobot-act"))
                    && m.diagnostic_only == Some(true)
            })
            && self
                .selected(Kind::Task)
                .and_then(|r| s.resources.tasks.get(&r.key()))
                .is_some_and(|task| task.contract.base_mode == BaseMode::Fixed)
    }
    fn prepare_fixed_example_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        if !self.fixed_example_visible(s) {
            return Some(
                self.tr(
                    "仅固定基座 ACT 诊断模型可准备固定示例。",
                    "Fixed example preparation is limited to fixed-base ACT diagnostic models.",
                )
                .into(),
            );
        }
        let metadata = self.model_metadata(s).unwrap_or_default();
        if !self.fixed_example_mode
            || metadata.episode_ids.len() != 1
            || self
                .diagnostic_episode
                .as_ref()
                .is_none_or(|id| !metadata.episode_ids.contains(id))
        {
            return Some(self.tr("请勾选固定初态诊断，并选择元数据声明的唯一来源回合；缺失时请补充导入元数据。", "Enable fixed-initial-state diagnostics and select the unique source episode declared in metadata; complete import metadata if missing.").into());
        }
        if !s.loaded_models.is_empty() || !s.loaded_skills.is_empty() {
            return Some(
                self.tr(
                    "请先卸载所有模型和能力，再准备固定示例。",
                    "Unload all models and skills before preparing the fixed example.",
                )
                .into(),
            );
        }
        if !s.controller_owners.is_empty()
            || s.jobs.values().any(|j| {
                !j.phase.terminal()
                    && matches!(
                        j.request.operation,
                        JobOperation::Collect
                            | JobOperation::NativeOperation
                            | JobOperation::LoadModel
                            | JobOperation::LoadSkill
                    )
            })
        {
            return Some(self.tr("请停止当前控制、采集或加载作业，等待结束后再准备。", "Stop current control, collection or loading jobs and wait for completion before preparation.").into());
        }
        let task = self
            .selected(Kind::Task)
            .and_then(|r| s.resources.tasks.get(&r.key()))?;
        if self.selected(Kind::Scene).as_ref() != Some(&task.scene) {
            return Some(
                self.tr(
                    "请选择此任务绑定的同一场景版本。",
                    "Select the same scene version bound to this task.",
                )
                .into(),
            );
        }
        self.job_reason(s, JobOperation::NativeOperation)
    }
    fn fixed_example_request(&self) -> JobRequest {
        let mut request = self.request(JobOperation::NativeOperation);
        request.task = self.selected(Kind::Task);
        request.model = self.selected(Kind::Model);
        request.parameters = json!({"operation":"prepare_fixed_example", "fixed_example_mode":true, "diagnostic_episode":self.diagnostic_episode});
        request
    }
    fn task_initial_state_visible(&self, s: &RoboticsSnapshot) -> bool {
        matches!(self.section, Section::Models | Section::Skill)
            && self
                .selected(Kind::Task)
                .and_then(|r| s.resources.tasks.get(&r.key()))
                .is_some_and(|task| {
                    task.contract.base_mode == BaseMode::Fixed
                        && task.contract.robot_profile == "g1-23dof-rev-1-0-dex1-3cam-candidate-v1"
                })
    }
    fn task_initial_state_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        if !self.task_initial_state_visible(s) {
            return Some(
                self.tr(
                    "仅已适配的固定 G1 木块任务可准备首个样例。",
                    "Only adapted fixed G1 woodblock tasks support first-example preparation.",
                )
                .into(),
            );
        }
        let task = &s.resources.tasks[&self.selected(Kind::Task).unwrap().key()];
        let workflow = &task.configuration["workflow"];
        let variation = &workflow["collection"]["variation"];
        if workflow["template_id"] != "pick-place-left"
            || workflow["success"]["kind"] != "pick-place"
            || variation["position_jitter_m"].as_f64() != Some(0.)
            || variation["yaw_jitter_rad"].as_f64() != Some(0.)
            || task.configuration["native_operation"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
        {
            return Some(self.tr("首例准备仅支持冻结的零抖动木块抓放任务。", "First-example preparation requires the frozen zero-jitter woodblock pick-place task.").into());
        }
        let Some(scene) = s.resources.scenes.get(&task.scene.key()) else {
            return Some(
                self.tr(
                    "任务绑定场景版本不可用。",
                    "The task's scene version is unavailable.",
                )
                .into(),
            );
        };
        if self.selected(Kind::Scene).as_ref() != Some(&task.scene)
            || s.loaded_scene.as_ref() != Some(&task.scene)
            || self.selected(Kind::Device).as_ref() != Some(&scene.principal_device)
            || s.resources
                .devices
                .get(&scene.principal_device.key())
                .is_none_or(|d| d.contract != task.contract)
            || scene.contract != task.contract
        {
            return Some(
                self.tr(
                    "请加载任务绑定的同一场景与唯一机器人版本。",
                    "Load the task's exact scene and principal robot versions.",
                )
                .into(),
            );
        }
        if !s.loaded_models.is_empty()
            || !s.loaded_skills.is_empty()
            || !s.controller_owners.is_empty()
            || s.jobs.values().any(|j| !j.phase.terminal())
        {
            return Some(self.tr("请停止所有作业和控制，并卸载全部模型与能力后再准备初态。", "Stop all jobs/controllers and unload all models and skills before preparation.").into());
        }
        self.job_reason(s, JobOperation::NativeOperation)
    }
    fn task_initial_state_request(&self) -> JobRequest {
        let mut request = self.request(JobOperation::NativeOperation);
        request.task = self.selected(Kind::Task);
        request.parameters =
            json!({"operation":"prepare_task_initial_state","confirmed_task_initial_state":true});
        request
    }
    fn confirm_resource_action(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        command: Command,
        source: WidgetRef,
    ) -> Result<(), String> {
        if let Some(reason) = self.command_reason(s, &command) {
            return Err(reason);
        }
        let message = if matches!(command, Command::Skill("remove")) {
            format!("{}\n{}\n{}", self.tr("确认移除此能力实例的所有版本？", "Remove all versions of this skill instance?"), self.selected(Kind::Skill).map(|r| r.id).unwrap_or_default(), self.tr("仅移除逻辑资源；修订、历史作业、模型和数据文件全部保留。此实例 ID 无法再次启用或保存修订。", "Only the logical resource is removed. Revisions, historical jobs, model and data files are retained. This instance ID cannot be enabled or revised again."))
        } else if matches!(command, Command::PrepareTaskInitialState) {
            let task = &s.resources.tasks[&self.selected(Kind::Task).unwrap().key()];
            let collection = &task.configuration["workflow"]["collection"];
            format!("{}\nTask: {}\nScene: {}\n{}: {} · index: 0\n{}: {}\n{}",self.tr("确认准备任务初态（首个样例）？","Prepare the task's first initial state?"),task.meta.reference.key(),task.scene.key(),self.tr("冻结种子","Frozen seed"),collection["seed"],self.tr("首个物体位置","First object position"),collection["variation"]["object_positions_m"][0],self.tr("将重置机器人和物体到任务首例初态。不执行教师、模型或任务；不判定任务成功。准备后检查实测残差，再加载资源。","This resets the robot and object to the task's first initial state. No teacher, policy or task runs; task success remains unassessed. Inspect measured residuals before loading resources."))
        } else {
            format!("{}\nTask: {}\nModel: {}\n{}: {}\n{}", self.tr("确认显式初始化场景，准备固定示例？", "Explicitly initialize the scene to prepare the fixed example?"), self.selected(Kind::Task).map(|r| r.key()).unwrap_or_default(), self.selected(Kind::Model).map(|r| r.key()).unwrap_or_default(), self.tr("来源回合", "Source episode"), self.diagnostic_episode.as_deref().unwrap_or("unknown"), self.tr("此操作会重置场景到来源初态；不会执行教师或模型。仅诊断固定示例，不代表泛化；准备后请检查实际 ready 残差，再加载模型。", "This resets the scene to the source initial state and executes neither teacher nor model. It diagnoses only the fixed example, without a generalization claim. Check measured ready residuals before loading the model."))
        };
        self.root
            .label(cx, ids!(robotics_confirm_message))
            .set_text(cx, &message);
        self.confirmation = Some((command, source));
        self.confirmation_focus = true;
        self.root.modal(cx, ids!(robotics_confirm)).open(cx);
        Ok(())
    }
    fn frozen_draft_changed(&self, s: &RoboticsSnapshot) -> bool {
        match (self.section, self.save(s)) {
            (Section::Agent, Ok(RoboticsIntent::SaveAgent(mut draft))) => {
                let Some(saved) = self
                    .selected(Kind::Agent)
                    .and_then(|r| s.resources.agents.get(&r.key()))
                else {
                    return true;
                };
                draft.meta.reference = saved.meta.reference.clone();
                serde_json::to_value(draft).ok() != serde_json::to_value(saved).ok()
            }
            (Section::Orchestration, Ok(RoboticsIntent::SaveOrchestration(mut draft))) => {
                let Some(saved) = self
                    .selected(Kind::Orchestration)
                    .and_then(|r| s.resources.orchestrations.get(&r.key()))
                else {
                    return true;
                };
                draft.meta.reference = saved.meta.reference.clone();
                serde_json::to_value(draft).ok() != serde_json::to_value(saved).ok()
            }
            _ => matches!(self.section, Section::Agent | Section::Orchestration),
        }
    }
    fn update_primary(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section == Section::Orchestration {
            let (command, zh, en) = if self.frozen_draft_changed(s) {
                (Command::Save, "保存编排版本", "Save orchestration version")
            } else if validation_receipt(s, &self.request(JobOperation::RunOrchestration)).is_some()
            {
                (
                    Command::Job(JobOperation::RunOrchestration),
                    "运行已校验编排",
                    "Run validated orchestration",
                )
            } else {
                (
                    Command::ValidateOrchestration,
                    "校验编排",
                    "Validate orchestration",
                )
            };
            let primary = self.root.widget(cx, ids!(robotics_primary));
            if let Some(action) = self
                .actions
                .iter_mut()
                .find(|action| action.widget.widget_uid() == primary.widget_uid())
            {
                action.command = command;
            }
            primary.set_text(cx, self.tr(zh, en));
            return;
        }
        if self.section == Section::Skill {
            let skill = self
                .selected(Kind::Skill)
                .and_then(|r| s.resources.skill_instances.get(&r.key()));
            let unchanged = skill.is_some_and(|skill| {
                self.input("id") == skill.meta.reference.id
                    && self.input("name") == skill.meta.name
                    && self.input("description") == skill.meta.description
                    && self.json("arguments").ok().as_ref() == Some(&skill.arguments)
                    && self.selected(Kind::Model) == skill.model
                    && s.resources
                        .skill_definitions
                        .get(&skill.definition.key())
                        .is_some_and(|definition| {
                            self.selected(Kind::Task).as_ref() == Some(&definition.task)
                        })
            });
            let (command, zh, en) = if !unchanged {
                (
                    Command::Save,
                    "保存能力配置修订",
                    "Save skill configuration revision",
                )
            } else if self.selected(Kind::Scene) != s.loaded_scene {
                (
                    Command::Job(JobOperation::LoadScene),
                    "加载所选场景",
                    "Load selected scene",
                )
            } else if skill
                .and_then(|skill| skill.model.as_ref())
                .is_some_and(|model| !s.loaded_models.contains(model))
            {
                (
                    Command::Job(JobOperation::LoadModel),
                    "加载所选模型",
                    "Load selected model",
                )
            } else if !s.resources.skill_is_enabled(&skill.unwrap().meta.reference) {
                (Command::Skill("enable"), "启用能力", "Enable skill")
            } else if !s
                .loaded_skills
                .contains_key(&skill.unwrap().meta.reference.key())
            {
                (
                    Command::Skill("load"),
                    "加载能力资源",
                    "Load skill resources",
                )
            } else {
                (
                    Command::Skill("invoke"),
                    "测试当前能力",
                    "Test current skill",
                )
            };
            let primary = self.root.widget(cx, ids!(robotics_primary));
            if let Some(action) = self
                .actions
                .iter_mut()
                .find(|a| a.widget.widget_uid() == primary.widget_uid())
            {
                action.command = command;
            }
            primary.set_text(cx, self.tr(zh, en));
            return;
        }
        if self.section == Section::Models {
            let needs_scene = self.selected(Kind::Scene).is_some()
                && self.selected(Kind::Scene) != s.loaded_scene;
            let needs_model = self
                .selected(Kind::Model)
                .is_some_and(|r| !s.loaded_models.contains(&r));
            let (operation, zh, en) = if needs_scene {
                (
                    JobOperation::LoadScene,
                    "加载所选场景",
                    "Load selected scene",
                )
            } else if needs_model || self.selected(Kind::Model).is_none() {
                (
                    JobOperation::LoadModel,
                    "加载所选模型",
                    "Load selected model",
                )
            } else {
                (
                    JobOperation::TestModel,
                    "测试所选模型",
                    "Test selected model",
                )
            };
            let primary = self.root.widget(cx, ids!(robotics_primary));
            if let Some(action) = self
                .actions
                .iter_mut()
                .find(|a| a.widget.widget_uid() == primary.widget_uid())
            {
                action.command = Command::Job(operation);
            }
            primary.set_text(cx, self.tr(zh, en));
            return;
        }
        if self.section != Section::Agent {
            return;
        }
        let (command, zh, en) = if self.frozen_draft_changed(s) {
            (
                Command::Save,
                "保存 Agent 配置版本",
                "Save Agent configuration version",
            )
        } else if self
            .json("rules")
            .ok()
            .and_then(|v| v["all"].as_array().map(Vec::is_empty))
            .unwrap_or(true)
        {
            (
                Command::CompileCondition,
                "转换条件草稿",
                "Convert condition to rule draft",
            )
        } else if validation_receipt(s, &self.request(JobOperation::TestAgent)).is_some() {
            (
                Command::Job(JobOperation::TestAgent),
                "开始单任务测试",
                "Start single-task test",
            )
        } else {
            (
                Command::ValidateAgent,
                "校验已保存规则",
                "Validate saved rules",
            )
        };
        let primary = self.root.widget(cx, ids!(robotics_primary));
        if let Some(action) = self
            .actions
            .iter_mut()
            .find(|action| action.widget.widget_uid() == primary.widget_uid())
        {
            action.command = command;
        }
        primary.set_text(cx, self.tr(zh, en));
    }
    pub(super) fn is_any_estop_latched(&self) -> bool {
        if dorobot_studio_core::whole_body::is_host_estop_latched() {
            return true;
        }
        let orch = self.runtime.orch_snapshot();
        orch.arp_state == dorobot_studio_core::arp_backend::ArpState::Estopped
            || orch.dsim_phase == "estopped"
    }

    fn run_command(
        &mut self,
        cx: &mut Cx,
        backend: &mut dyn Backend,
        command: Command,
    ) -> Result<(), String> {
        self.notice_epoch = self.notice_epoch.wrapping_add(1);
        self.notice_error = false;
        let s = backend
            .robotics()
            .ok_or("Studio robotics service unavailable")?
            .clone();
        if self.is_any_estop_latched()
            && matches!(
            command,
            Command::Job(
                JobOperation::RunOrchestration
                    | JobOperation::InvokeSkill
                    | JobOperation::TestAgent
                    | JobOperation::RunModel
                    | JobOperation::TestModel
                    | JobOperation::Collect
            ) | Command::Capture("start" | "resume")
                | Command::Skill("invoke")
                | Command::Native(_)
        ) {
            return Err(self
                .tr(
                    "统一急停 E-STOP 已锁存；请先在统一编排面板复位解除急停再执行。",
                    "Unified E-STOP is latched; rearm and reset before executing.",
                )
                .into());
        }
        if let Some(reason) = self.command_reason(&s, &command) {
            return Err(reason);
        }
        self.clear_feedback(cx);
        if matches!(
            command,
            Command::Job(JobOperation::RunModel | JobOperation::TrainAct | JobOperation::TrainRl)
                | Command::Capture("start" | "resume")
        ) {
            self.root
                .drop_down(cx, ids!(robotics_layout))
                .set_selected_item(cx, 0);
            self.root
                .drop_down(cx, ids!(robotics_single_camera))
                .set_selected_item(cx, 0);
            self.apply_layout(cx);
        }
        let intent = match command {
            Command::Assembly(action) => return self.assembly_action(cx, &s, action),
            Command::RegisterWalkSkill => {
                let Some(model_ref) = self.selected(Kind::Model) else {
                    return Err(self
                        .tr(
                            "请先选择已训练的 RL 行走模型。",
                            "Select a trained RL locomotion model first.",
                        )
                        .into());
                };
                self.register_model_as_assembly_skill(
                    backend,
                    &s,
                    &model_ref,
                    self.selected(Kind::Task),
                )?;
                return Ok(());
            }
            Command::SetExecutionHorizon(steps) => {
                self.set_field(cx, "n_action_steps", steps);
                self.notice=self.tr("执行步数已写入加载草稿；重新加载模型后由运行端确认生效。","Horizon updated in the load draft; reload the model for runtime confirmation.").into();
                return Ok(());
            }
            Command::SeekFrame(delta) => {
                let episode = self.selected_episode.as_ref().ok_or_else(|| {
                    self.tr("请先选择真实片段。", "Select an actual episode first.")
                        .to_owned()
                })?;
                let frames = episode["frames"].as_u64().unwrap_or(0);
                let current = self
                    .input("frame")
                    .parse::<i64>()
                    .map_err(|_| "Frame must be an integer")?;
                let frame = (current + delta).clamp(0, frames.saturating_sub(1) as i64);
                self.set_field(cx, "frame", frame);
                self.data_generation = self.data_generation.wrapping_add(1);
                self.frame_key = None;
                return Ok(());
            }
            Command::CurateEpisode(include) => {
                let id = self
                    .selected_episode
                    .as_ref()
                    .and_then(|v| v["id"].as_str())
                    .ok_or("Select an actual episode first")?;
                let mut selection = self.json("episode_selection")?;
                for name in ["include", "exclude"] {
                    if selection.get(name).is_none() {
                        selection[name] = json!([]);
                    }
                    selection[name]
                        .as_array_mut()
                        .ok_or("Episode selection must contain arrays")?
                        .retain(|value| value != id);
                }
                selection[if include { "include" } else { "exclude" }]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(id));
                self.set_field(
                    cx,
                    "episode_selection",
                    serde_json::to_string_pretty(&selection).unwrap_or_default(),
                );
                self.notice=self.tr("筛选只改本地草稿；点击清理保存审阅，再校验 / 发布。","Selection updates the draft only. Clean saves reviews; then validate / publish.").into();
                return Ok(());
            }
            Command::New => {
                self.drafts.remove(&self.section);
                self.build(cx, &s);
                return Ok(());
            }
            Command::Template(operation) => {
                self.set_native_template(cx, operation);
                return Ok(());
            }
            Command::DevicePreset(profile) => {
                self.set_device_template(cx, profile);
                return Ok(());
            }
            Command::Example(profile) => {
                let (device, scene, task) = crate::presets::example(&s.resources, profile);
                let reference = task.meta.reference.clone();
                backend.dispatch(Intent::Robotics(RoboticsIntent::SaveDevice(device)));
                backend.dispatch(Intent::Robotics(RoboticsIntent::SaveScene(scene)));
                backend.dispatch(Intent::Robotics(RoboticsIntent::SaveTask(task)));
                self.pending_selection = Some((Kind::Task, reference, self.parameters()));
                self.notice=self.tr("示例定义已提交共享库；未启动仿真或加载模型。","Example definitions submitted to the shared library. Resources are unloaded.").into();
                return Ok(());
            }
            Command::ApplyTransform => {
                let id = self.input("instance_id");
                if id.trim().is_empty() {
                    return Err(self
                        .tr("请填写或选中实例 ID。", "Enter or select an instance ID.")
                        .into());
                }
                let position = finite_vector(self.json("position")?)?;
                let rotation = finite_vector(self.json("rotation")?)?;
                let mut layout = self.json("layout")?;
                if !layout.is_object() {
                    return Err("layout: expected object".into());
                }
                if layout.get("instances").is_none() {
                    layout["instances"] = json!([]);
                }
                let rows = layout["instances"]
                    .as_array_mut()
                    .ok_or("layout.instances: expected array")?;
                let value = json!({"id":id,"role":if self.selected(Kind::Device).is_some_and(|r|r.id==id){"principal"}else{"prop"},"position":position,"rotation":rotation});
                if let Some(row) = rows.iter_mut().find(|row| row["id"] == id) {
                    *row = value;
                } else {
                    rows.push(value);
                }
                self.set_field(
                    cx,
                    "layout",
                    serde_json::to_string_pretty(&layout).unwrap_or_default(),
                );
                self.notice=self.tr("位姿草稿已更新；保存并显式加载新场景版本后才生效。","Transform draft updated. Save and explicitly load the new scene version to apply.").into();
                return Ok(());
            }
            Command::AddBox => {
                let mut props = self.json("props")?;
                if !props.is_object() {
                    return Err("props: expected object".into());
                }
                if props.get("objects").is_none() {
                    props["objects"] = json!([]);
                }
                let objects = props["objects"]
                    .as_array_mut()
                    .ok_or("props.objects: expected array")?;
                let mut serial = 1;
                while objects
                    .iter()
                    .any(|row| row["id"] == format!("studio-box-{serial}"))
                {
                    serial += 1;
                }
                let id = format!("studio-box-{serial}");
                objects.push(json!({"id":id,"motion":"dynamic","position":[0.8,0,0.9],"rpy":[0,0,0],"mass_kg":0.1,"semantic":"prop","visuals":[{"kind":"box","size":[0.04,0.04,0.04],"position":[0,0,0],"rpy":[0,0,0],"color":"#b88950"}],"colliders":[{"kind":"box","size":[0.04,0.04,0.04],"position":[0,0,0],"rpy":[0,0,0],"friction":0.8,"restitution":0}]}));
                self.set_field(
                    cx,
                    "props",
                    serde_json::to_string_pretty(&props).unwrap_or_default(),
                );
                self.set_field(cx, "instance_id", id);
                self.set_field(cx, "position", "[0.8,0,0.9]");
                self.set_field(cx, "rotation", "[0,0,0]");
                self.notice = self
                    .tr(
                        "方盒仅加入草稿；位置尚未通过任务物理验证。",
                        "Box added to draft. Its placement has not passed task physics validation.",
                    )
                    .into();
                return Ok(());
            }
            Command::EditTask => {
                self.return_section = Some(self.section);
                self.switch(cx, &s, Section::Task);
                self.inspect(cx, &s);
                return Ok(());
            }
            Command::EditScene => {
                self.return_section = Some(self.section);
                self.switch(cx, &s, Section::Scene);
                self.inspect(cx, &s);
                return Ok(());
            }
            Command::Return => {
                if let Some(route) = self.return_route.take() {
                    self.remember();
                    let mut selections = route.selections;
                    for kind in [Kind::Scene, Kind::Device] {
                        if let Some(reference) = self.selected(kind) {
                            selections.insert(kind, reference);
                        }
                    }
                    self.navigate(
                        route.lab,
                        route.section,
                        selections,
                        None,
                        route.local_return,
                    );
                } else if let Some(section) = self.return_section.take() {
                    self.switch(cx, &s, section);
                }
                return Ok(());
            }
            Command::Save => self.save(&s)?,
            Command::LoadScene => {
                if let Some(reason) = self.job_reason(&s, JobOperation::LoadScene) {
                    return Err(reason);
                }
                RoboticsIntent::SubmitJob(self.request(JobOperation::LoadScene))
            }
            Command::Job(operation) => {
                if let Some(reason) = self.job_reason(&s, operation) {
                    return Err(reason);
                }
                let mut request = self.request(operation);
                if let Some(receipt) = validation_receipt(&s, &request) {
                    request.parameters["validation_id"] = json!(receipt.id);
                }
                RoboticsIntent::SubmitJob(request)
            }
            Command::Capture(action) => return self.control_capture(cx, backend, &s, action),
            Command::CompileCondition => {
                if let Some(reason) = self.job_reason(&s, JobOperation::ValidateAgent) {
                    return Err(reason);
                }
                let mut request = self.request(JobOperation::ValidateAgent);
                request.parameters["stage"] = json!("compile");
                self.submit_job(backend, &s, request);
                self.notice=self.tr("正在转换条件；草稿不代表校验通过或任务成功。","Converting condition. A draft is neither validation approval nor task success.").into();
                return Ok(());
            }
            Command::AdoptCondition => {
                let job = self
                    .selected_job
                    .as_ref()
                    .and_then(|id| s.jobs.get(id))
                    .ok_or_else(|| {
                        self.tr(
                            "请先在历史列表选择已完成的条件转换报告。",
                            "Select a completed condition-conversion report in history first.",
                        )
                        .to_owned()
                    })?;
                let draft = job.evidence.get("condition_draft").ok_or_else(|| {
                    self.tr(
                        "所选报告没有可采用的规则草稿。",
                        "Selected report has no rule draft.",
                    )
                    .to_owned()
                })?;
                let rules = draft.get("rules").unwrap_or(draft);
                self.set_field(
                    cx,
                    "rules",
                    serde_json::to_string_pretty(rules).unwrap_or_default(),
                );
                self.notice = self
                    .tr(
                        "规则已写入草稿；请检查并保存新版本，再校验。",
                        "Rules copied to draft. Review, save a new version, then validate.",
                    )
                    .into();
                return Ok(());
            }
            Command::PrepareFixedExample => {
                self.submit_job(backend, &s, self.fixed_example_request());
                self.notice = self.tr("固定示例准备已提交；运行端将显式初始化场景，实际 ready 残差见报告。", "Fixed example preparation submitted; the runtime will explicitly initialize the scene. See the report for measured ready residuals.").into();
                return Ok(());
            }
            Command::PrepareTaskInitialState => {
                self.submit_job(backend, &s, self.task_initial_state_request());
                self.notice=self.tr("任务首例准备已提交；仅初始化，实测残差见报告。", "Task first-example preparation submitted; initialization only. See measured residuals in the report.").into();
                return Ok(());
            }
            Command::CalibratePhysics => {
                let device_id = self
                    .selected(Kind::Device)
                    .map(|r| r.id)
                    .unwrap_or_else(|| "dora_max".into());
                let robot = if device_id.to_lowercase().contains("g1") {
                    "g1_23dof"
                } else {
                    "dora_max"
                };
                self.submit_job(
                    backend,
                    &s,
                    JobRequest {
                        operation: JobOperation::NativeOperation,
                        task: self.selected(Kind::Task),
                        scene: self.selected(Kind::Scene),
                        model: None,
                        dataset: None,
                        skill: None,
                        orchestration: None,
                        agent: None,
                        robot_id: Some(device_id),
                        parameters: json!({
                            "operation": "calibrate_physics",
                            "robot": robot
                        }),
                    },
                );
                self.notice = self
                    .tr(
                        "物理参数校准任务已提交；完成后将在报告中展示底盘/机械臂误差降幅与档案路径。",
                        "Physics calibration submitted; see job report for chassis/arm RMSE reduction and artifact paths.",
                    )
                    .into();
                return Ok(());
            }
            Command::ExportEdgeOnnx => {
                let model = self.required(Kind::Model)?;
                self.submit_job(
                    backend,
                    &s,
                    JobRequest {
                        operation: JobOperation::NativeOperation,
                        task: self.selected(Kind::Task),
                        scene: self.selected(Kind::Scene),
                        model: Some(model),
                        dataset: self.selected(Kind::Dataset),
                        skill: None,
                        orchestration: None,
                        agent: None,
                        robot_id: self.selected(Kind::Device).map(|r| r.id),
                        parameters: json!({
                            "operation": "export_edge_onnx",
                            "opset": 14,
                            "soc_version": "both"
                        }),
                    },
                );
                self.notice = self
                    .tr(
                        "端侧 ONNX 导出任务已提交；将生成静态 ONNX、ORT 精度比对与 Ascend 310B1/310P3 ATC 脚本。",
                        "Edge ONNX export submitted; generating static ONNX, ORT parity report and Ascend 310B1/310P3 ATC scripts.",
                    )
                    .into();
                return Ok(());
            }
            Command::Skill(action) => return self.control_skill(cx, backend, &s, action),
            Command::Native(action) => return self.native(cx, backend, &s, action),
            Command::ValidateAgent => return self.validate_agent(cx, backend, &s),
            Command::ValidateOrchestration => return self.validate_orchestration(cx, backend, &s),
        };
        let pending = match &intent {
            RoboticsIntent::SaveDevice(v) => Some((Kind::Device, v.meta.reference.clone())),
            RoboticsIntent::SaveScene(v) => Some((Kind::Scene, v.meta.reference.clone())),
            RoboticsIntent::SaveTask(v) => Some((Kind::Task, v.meta.reference.clone())),
            RoboticsIntent::SaveSkill(v) => Some((Kind::Skill, v.meta.reference.clone())),
            RoboticsIntent::SaveAgent(v) => Some((Kind::Agent, v.meta.reference.clone())),
            RoboticsIntent::SaveOrchestration(v) => {
                Some((Kind::Orchestration, v.meta.reference.clone()))
            }
            RoboticsIntent::ImportDataset(v) => Some((Kind::Dataset, v.meta.reference.clone())),
            RoboticsIntent::ImportModel(v) => Some((Kind::Model, v.meta.reference.clone())),
            _ => None,
        };
        self.pending_selection =
            pending.map(|(kind, reference)| (kind, reference, self.parameters()));
        match intent {
            RoboticsIntent::SubmitJob(request) => self.submit_job(backend, &s, request),
            other => backend.dispatch(Intent::Robotics(other)),
        }
        self.notice = self
            .tr(
                "请求已提交；等待服务快照确认。",
                "Request submitted; awaiting service snapshot.",
            )
            .into();
        Ok(())
    }
    pub(crate) fn register_model_as_assembly_skill(
        &mut self,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
        model_ref: &ResourceRef,
        task_hint: Option<ResourceRef>,
    ) -> Result<Option<ResourceRef>, String> {
        let model = s
            .resources
            .models
            .get(&model_ref.key())
            .ok_or_else(|| self.tr("未找到所选模型版本", "Selected model version not found").to_string())?;
        let task_ref = task_hint
            .or_else(|| {
                model
                    .provenance
                    .get("task_ref")
                    .and_then(|v| v.as_str())
                    .and_then(|k| {
                        let (id, ver) = k.rsplit_once('@')?;
                        Some(ResourceRef {
                            id: id.to_string(),
                            version: ver.parse::<u64>().ok()?,
                        })
                    })
            })
            .or_else(|| self.selected(Kind::Task));
        let mut sels = BTreeMap::from([(Kind::Model, model_ref.clone())]);
        let mut skill_def_opt = None;
        let mut device_ref_opt = None;
        if let Some(ref tr) = task_ref {
            if let Some(task) = s.resources.tasks.get(&tr.key()) {
                sels.insert(Kind::Task, tr.clone());
                sels.insert(Kind::Scene, task.scene.clone());
                if let Some(sc) = s.resources.scenes.get(&task.scene.key()) {
                    sels.insert(Kind::Device, sc.principal_device.clone());
                    device_ref_opt = Some(sc.principal_device.clone());
                }
                skill_def_opt = s
                    .resources
                    .skill_definitions
                    .values()
                    .find(|sd| sd.task == *tr && sd.contract == model.contract)
                    .cloned();
            }
        }
        let is_real_profile = model.contract.robot_profile.contains("_real");
        let created_skill = if let (Some(sd), Some(dev_ref)) = (skill_def_opt, device_ref_opt) {
            let inst_id = format!("skill-inst-{}", model_ref.id);
            let next_ver = s
                .resources
                .skill_instances
                .values()
                .filter(|si| si.meta.reference.id == inst_id)
                .map(|si| si.meta.reference.version)
                .max()
                .unwrap_or(0)
                + 1;
            let inst_ref = ResourceRef {
                id: inst_id,
                version: next_ver,
            };
            let args = if is_real_profile {
                serde_json::json!({
                    "source": "one_click_model_register",
                    "readiness_gate": "WAIT_DEVICE",
                    "reason": "Real Dex1 calibration and hardware StopProof require device validation",
                })
            } else {
                serde_json::json!({
                    "source": "one_click_model_register",
                    "readiness_gate": "SIM_READY",
                })
            };
            let instance = SkillInstance {
                meta: ResourceMeta {
                    reference: inst_ref.clone(),
                    name: format!("{} Skill", model.meta.name),
                    description: format!("Registered from model {}", model_ref.key()),
                },
                definition: sd.meta.reference.clone(),
                device: dev_ref,
                model: Some(model_ref.clone()),
                enabled: !is_real_profile,
                arguments: args,
            };
            backend.dispatch(Intent::Robotics(RoboticsIntent::SaveSkill(instance)));
            sels.insert(Kind::Skill, inst_ref.clone());
            Some(inst_ref)
        } else {
            None
        };
        self.navigate(Lab::Assembly, Section::Skill, sels, None, None);
        self.notice = match (&created_skill, is_real_profile) {
            (Some(sr), true) => format!(
                "{} ({} · WAIT_DEVICE)",
                self.tr(
                    "已一键注册实机装配技能（待真机 Dex1 标定与 StopProof 复核）",
                    "Registered real assembly skill (pending Dex1 calibration & StopProof)"
                ),
                sr.key()
            ),
            (Some(sr), false) => format!(
                "{} ({})",
                self.tr("已一键注册为装配技能并跳转", "Registered as assembly skill"),
                sr.key()
            ),
            (None, _) => self
                .tr(
                    "已携带模型跳转至装配技能页（请先保存绑定任务以生成技能定义）",
                    "Routed to Assembly Skill with model (save a task first to mint skill definition)",
                )
                .into(),
        };
        self.notice_error = false;
        Ok(created_skill)
    }

    pub(crate) fn navigate(
        &mut self,
        lab: Lab,
        section: Section,
        selections: BTreeMap<Kind, ResourceRef>,
        return_route: Option<ReturnRoute>,
        local_return: Option<Section>,
    ) {
        EDITOR_TRANSFER.with(|slot| {
            *slot.borrow_mut() = Some(EditorTransfer {
                lab,
                section,
                selections,
                return_route,
                local_return,
            })
        });
        self.navigation = Some(
            match lab {
                Lab::Training => "robotics_training_lab",
                Lab::Scene => "robotics_scene_lab",
                Lab::Assembly => "robotics_assembly_lab",
            }
            .into(),
        );
    }
    fn control_capture(
        &mut self,
        _cx: &mut Cx,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
        action: &str,
    ) -> Result<(), String> {
        if let Some(reason) = self.job_reason(s, JobOperation::Collect) {
            return Err(reason);
        }
        if !matches!(self.capture_method, "agent" | "manual" | "external") {
            return Err(self
                .tr(
                    "采集方法必须为程序示教、手动或外部控制。",
                    "Choose program demonstration, manual capture or external control.",
                )
                .into());
        }
        if action == "start" {
            self.submit_job(backend, s, self.request(JobOperation::Collect));
        } else {
            let job = s
                .jobs
                .values()
                .filter(|j| {
                    j.request.operation == JobOperation::Collect
                        && !j.phase.terminal()
                        && j.request.task == self.selected(Kind::Task)
                })
                .max_by_key(|j| j.generation)
                .ok_or_else(|| {
                    self.tr(
                        "没有当前任务的活动采集会话。",
                        "No active capture session for this task.",
                    )
                    .to_owned()
                })?;
            let control = match action {
                "home" => JobControl::Home,
                "episode_start" => JobControl::CaptureStart,
                "episode_end" => JobControl::CaptureSave,
                "episode_discard" => JobControl::CaptureDiscard,
                "resume" => JobControl::Resume,
                "pause" => JobControl::Pause,
                "stop" => JobControl::CaptureStop,
                _ => return Err("Unsupported capture control".into()),
            };
            backend.dispatch(Intent::Robotics(RoboticsIntent::ControlJob {
                job_id: job.id.clone(),
                control,
            }));
        }
        self.notice = self
            .tr(
                "采集控制请求已提交；以真实片段与阶段为准。",
                "Capture control submitted; waiting for actual episode state.",
            )
            .into();
        Ok(())
    }
    fn control_skill(
        &mut self,
        _cx: &mut Cx,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
        action: &str,
    ) -> Result<(), String> {
        let reference = self.required(Kind::Skill)?;
        let skill = s
            .resources
            .skill_instances
            .get(&reference.key())
            .ok_or("Missing skill")?;
        if action == "remove" {
            if let Some(reason) = self.skill_removal_reason(s) {
                return Err(reason);
            }
            backend.dispatch(Intent::Robotics(RoboticsIntent::RemoveSkill {
                skill_id: reference.id.clone(),
            }));
        } else if matches!(action, "enable" | "disable") {
            backend.dispatch(Intent::Robotics(RoboticsIntent::SetSkillEnabled {
                skill_id: reference.id.clone(),
                enabled: action == "enable",
            }));
        } else if action == "pause" {
            let job = s
                .jobs
                .values()
                .filter(|j| j.request.skill.as_ref() == Some(&reference) && !j.phase.terminal())
                .max_by_key(|j| j.generation)
                .ok_or("No active invocation for selected skill")?;
            backend.dispatch(Intent::Robotics(RoboticsIntent::ControlJob {
                job_id: job.id.clone(),
                control: JobControl::Pause,
            }));
        } else {
            let operation = match action {
                "load" => JobOperation::LoadSkill,
                "unload" => JobOperation::UnloadSkill,
                "invoke" => JobOperation::InvokeSkill,
                _ => return Err("Unsupported skill action".into()),
            };
            if let Some(reason) = self.job_reason(s, operation) {
                return Err(reason);
            }
            let mut request = self.request(operation);
            request.model = skill.model.clone();
            request.robot_id = Some(skill.device.id.clone());
            request.parameters["skill_action"] = json!(action);
            self.submit_job(backend, s, request);
        }
        self.notice = self
            .tr(
                "能力请求已提交；配置、资源与调用结果等待服务确认。",
                "Skill request submitted; awaiting configuration, resource and invocation state.",
            )
            .into();
        Ok(())
    }
    fn native(
        &mut self,
        _cx: &mut Cx,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
        action: &str,
    ) -> Result<(), String> {
        if let Some(reason) = self.job_reason(s, JobOperation::NativeOperation) {
            return Err(reason);
        }
        let operation = match action {
            "reset" => "reset_scene",
            "ee_move" | "ee_rotate" => "move_end_effector",
            other => other,
        };
        let check = if operation == "reset_scene" {
            "home"
        } else {
            operation
        };
        let catalogue = s
            .latest_frame
            .as_ref()
            .and_then(|frame| frame.scene["snapshot"]["native_operations"].as_array());
        let entry = catalogue
            .and_then(|rows| rows.iter().find(|entry| entry["id"] == check))
            .ok_or_else(|| {
                self.tr(
                    "运行端尚未声明此原生动作。",
                    "Runtime has not declared this native operation.",
                )
                .to_owned()
            })?;
        if entry["available"] != true {
            return Err(entry["reason"]
                .as_str()
                .unwrap_or("Operation unavailable")
                .into());
        }
        let mut request = self.request(JobOperation::NativeOperation);
        request.parameters["operation"] = json!(operation);
        if operation == "move_end_effector" {
            let mut arguments = self.json("arguments")?;
            if action == "ee_move" {
                arguments["rotation"] = json!([0., 0., 0.]);
            } else {
                arguments["translation"] = json!([0., 0., 0.]);
            }
            request.parameters["arguments"] = arguments;
        }
        self.submit_job(backend, s, request);
        Ok(())
    }
    fn validate_agent(
        &mut self,
        _cx: &mut Cx,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
    ) -> Result<(), String> {
        let rules = self.json("rules")?;
        let tools = self.json("tools")?;
        if self.input("endpoint").trim().is_empty() {
            return Err(self
                .tr(
                    "请配置 LLM endpoint；草稿已保留。",
                    "Configure an LLM endpoint. Draft retained.",
                )
                .into());
        }
        if rules
            .get("all")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            return Err(self
                .tr(
                    "缺少可观察条件，不能开始测试。",
                    "Observable conditions are missing. Test unavailable.",
                )
                .into());
        }
        if !tools.is_array() {
            return Err("tools: expected fixed-version reference array".into());
        }
        if let Some(reason) = self.job_reason(s, JobOperation::ValidateAgent) {
            return Err(reason);
        }
        let mut request = self.request(JobOperation::ValidateAgent);
        request.parameters["stage"] = json!("validate");
        self.submit_job(backend, s, request);
        self.notice = self
            .tr(
                "条件已提交运行端校验。",
                "Conditions submitted for runtime validation.",
            )
            .into();
        Ok(())
    }
    fn validate_orchestration(
        &mut self,
        _cx: &mut Cx,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
    ) -> Result<(), String> {
        let steps: Vec<OrchestrationStep> = self.parse("steps")?;
        let _bindings = self.json("bindings")?;
        if steps.is_empty() {
            return Err("Add at least one skill step".into());
        }
        for step in steps {
            if !s.resources.skill_instances.contains_key(&step.skill.key()) {
                return Err(format!("Missing skill {}", step.skill.key()));
            }
        }
        if let Some(reason) = self.job_reason(s, JobOperation::ValidateOrchestration) {
            return Err(reason);
        }
        self.submit_job(
            backend,
            s,
            self.request(JobOperation::ValidateOrchestration),
        );
        self.notice=self.tr("编排已提交运行端校验；模拟导航不会成为真实到位证据。","Orchestration submitted for validation; simulated navigation is not arrival evidence.").into();
        Ok(())
    }
    fn sync_details(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let record = self.selected_record(s);
        let mut details = record
            .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
            .unwrap_or_else(|| {
                self.tr("未选择资源版本。", "No resource version selected.")
                    .into()
            });
        if self.section == Section::Skill {
            if let Some(reference) = self.selected(Kind::Skill) {
                if let Some(skill) = s.resources.skill_instances.get(&reference.key()) {
                    let compatible = s
                        .resources
                        .skill_definitions
                        .get(&skill.definition.key())
                        .zip(s.resources.devices.get(&skill.device.key()))
                        .is_some_and(|(definition, device)| {
                            definition
                                .contract
                                .incompatibilities(&device.contract)
                                .is_empty()
                        });
                    let invocation = s
                        .jobs
                        .values()
                        .filter(|j| j.request.skill.as_ref() == Some(&reference))
                        .max_by_key(|j| j.generation);
                    let loaded = s.loaded_skills.contains_key(&reference.key());
                    let model = skill
                        .model
                        .as_ref()
                        .map(ResourceRef::key)
                        .unwrap_or_else(|| {
                            let native = s
                                .resources
                                .skill_definitions
                                .get(&skill.definition.key())
                                .and_then(|definition| {
                                    s.resources.tasks.get(&definition.task.key())
                                })
                                .is_some_and(|task| {
                                    task.configuration["native_operation"]
                                        .as_str()
                                        .is_some_and(|value| !value.is_empty())
                                });
                            if native {
                                self.tr("原生动作无需模型", "Native operation requires no model")
                                    .into()
                            } else {
                                self.tr("未绑定模型", "No model bound").into()
                            }
                        });
                    details = format!(
                        "{}: {} · {}\n{}: {}\n{}: {}\n{}: {} · {}\n{}: {}\n{}: {}",
                        self.tr("能力", "Skill"),
                        skill.meta.name,
                        reference.key(),
                        self.tr("绑定设备", "Bound device"),
                        skill.device.key(),
                        self.tr("模型", "Model"),
                        model,
                        self.tr("配置", "Configuration"),
                        if compatible {
                            self.tr("兼容", "Compatible")
                        } else {
                            self.tr("不兼容", "Incompatible")
                        },
                        if s.resources.skill_is_enabled(&reference) {
                            self.tr("启用", "Enabled")
                        } else {
                            self.tr("禁用", "Disabled")
                        },
                        self.tr("资源", "Resources"),
                        if loaded {
                            self.tr("已加载（运行端确认）", "Loaded (runtime confirmed)")
                        } else {
                            self.tr("未加载", "Unloaded")
                        },
                        self.tr("调用", "Invocation"),
                        invocation
                            .map(|j| format!(
                                "{} / {}",
                                localize_job_phase(j.phase, self.en),
                                match j.success {
                                    Some(true) => self.tr("成功", "Success"),
                                    Some(false) => self.tr("未达标", "Unmet"),
                                    None => self.tr("未评估", "Not evaluated"),
                                }
                            ))
                            .unwrap_or_else(|| self
                                .tr("空闲 / 未评估", "Idle / not evaluated")
                                .into())
                    );
                }
            }
        }
        if self.section == Section::Models {
            details.push_str(self.tr("\n执行范围以来源元数据及实际报告为准；不推断泛化。","\nExecution scope follows source metadata and actual reports; generalization is not inferred."));
        }
        self.root
            .label(cx, ids!(robotics_details))
            .set_text(cx, &details);
        let selected_task = self.selected(Kind::Task);
        let jobs: Vec<_> = s
            .jobs
            .values()
            .filter(|j| selected_task.is_none() || j.request.task == selected_task)
            .collect();
        let signature = format!("{:?}", s.resources.removed_skill_ids)
            + &jobs
                .iter()
                .map(|j| format!("{}{:?}{}", j.id, j.phase, j.message))
                .collect::<String>();
        if signature != self.history_signature {
            self.history_signature = signature;
            let parent = self.root.widget(cx, ids!(robotics_history));
            if let Some(mut view) = parent.borrow_mut::<View>() {
                view.children.clear();
            }
            self.history.clear();
            for (index, job) in jobs.iter().rev().take(20).enumerate() {
                let widget = cx.with_vm(|vm| {
                    let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.ResourceRow{width:Fill}});
                    WidgetRef::script_from_value(vm, value)
                });
                widget.set_text(
                    cx,
                    &format!(
                        "{} · {} · {}{}",
                        localize_job_phase(job.phase, self.en),
                        self.job_title(s, job),
                        short_id(&job.id),
                        if s.resources
                            .request_skill_refs(&job.request)
                            .iter()
                            .any(|r| s.resources.removed_skill_ids.contains(&r.id))
                        {
                            self.tr(" · 技能已移除", " · Skill removed")
                        } else {
                            ""
                        }
                    ),
                );
                Self::append(
                    cx,
                    &parent,
                    &format!("robotics_job_{index}"),
                    widget.clone(),
                );
                self.history.push((widget, job.id.clone()));
            }
            self.theme = None;
        }
        let report = self
            .selected_job
            .as_ref()
            .and_then(|id| s.jobs.get(id))
            .map(|j| {
                format!(
                    "{}\n{} · {}\n{}\n{}",
                    j.id,
                    localize_job_phase(j.phase, self.en),
                    j.message,
                    match j.success {
                        Some(true) => self.tr("观测判定：成功", "Observed outcome: success"),
                        Some(false) => self.tr("观测判定：未达标", "Observed outcome: unmet"),
                        None => self.tr("观测判定：未评估", "Observed outcome: not evaluated"),
                    },
                    format!("{}{}\n{}\n{}", if j.evidence["prepared"] == true {
                        format!("{}\n{}: {} m\n{}: {} rad\n", self.tr("场景初态已准备；仅确认初始化，未评估任务成功。", "Scene initial state prepared; initialization only, task success is not evaluated."), self.tr("物体位置残差", "Object position residual"), j.evidence["measurement"]["object_position_error_m"], self.tr("最大关节残差", "Maximum joint residual"), j.evidence["measurement"]["maximum_joint_error_rad"])
                    } else if j.evidence["scene_reset_attempted"] == true {
                        let reset = match j.evidence["scene_reset"].as_bool() {
                            Some(true) => self.tr("已完成", "Completed"),
                            Some(false) => self.tr("未完成", "Not completed"),
                            None => self.tr("未确认", "Unconfirmed"),
                        };
                        let measured = |key: &str, unit: &str| match j.evidence["measurement"][key].as_f64() {
                            Some(value) => format!("{value:.6} {unit}"),
                            None => self.tr("未获得测量", "Measurement unavailable").to_string(),
                        };
                        format!("{}\n{}: {}\n{}: {}\n{}: {}\n", self.tr("固定示例准备失败；旧任务结果已清除，任务成功未评估。", "Fixed example preparation failed; previous outcome cleared, task success is not evaluated."), self.tr("场景重置状态", "Scene reset status"), reset, self.tr("物体位置残差", "Object position residual"), measured("object_position_error_m", "m"), self.tr("最大关节残差", "Maximum joint residual"), measured("maximum_joint_error_rad", "rad"))
                    } else { String::new() },
                    self.tr("原始能力引用", "Original skill references"),
                    s.resources.request_skill_refs(&j.request).iter().map(|r| format!("{}{}", r.key(), if s.resources.removed_skill_ids.contains(&r.id) { self.tr("（已移除）", " (removed)") } else { "" })).collect::<Vec<_>>().join(", "),
                    serde_json::to_string_pretty(&j.evidence).unwrap_or_default())
                )
            })
            .unwrap_or_default();
        self.root
            .label(cx, ids!(robotics_report))
            .set_text(cx, &report);
    }
    fn sync_tools(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section != Section::Agent {
            return;
        }
        let selected: Vec<ResourceRef> = self.parse("tools").unwrap_or_default();
        let device = self.selected(Kind::Device);
        let scene = self
            .selected(Kind::Scene)
            .and_then(|r| s.resources.scenes.get(&r.key()));
        let tools: Vec<_> = s
            .resources
            .skill_instances
            .values()
            .filter(|skill| self.assembly_tool_eligible(s, skill))
            .filter(|skill| {
                s.resources.skill_is_enabled(&skill.meta.reference)
                    && s.loaded_skills.contains_key(&skill.meta.reference.key())
                    && device.as_ref() == Some(&skill.device)
            })
            .filter(|skill| {
                s.resources
                    .skill_definitions
                    .get(&skill.definition.key())
                    .zip(scene)
                    .is_some_and(|(definition, scene)| {
                        definition
                            .contract
                            .incompatibilities(&scene.contract)
                            .is_empty()
                    })
            })
            .collect();
        let signature = format!(
            "{:?}|{:?}",
            selected,
            tools.iter().map(|v| &v.meta.reference).collect::<Vec<_>>()
        );
        if signature == self.tool_signature {
            return;
        }
        self.tool_signature = signature;
        let parent = self.root.widget(cx, ids!(robotics_ready_tools));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear();
        }
        self.tool_rows.clear();
        for (index, skill) in tools.iter().enumerate() {
            let widget = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.ResourceRow{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            let checked = selected.contains(&skill.meta.reference);
            widget.set_text(
                cx,
                &format!(
                    "[{}] {} · v{}",
                    if checked { "x" } else { " " },
                    skill.meta.name,
                    skill.meta.reference.version
                ),
            );
            Self::append(
                cx,
                &parent,
                &format!("robotics_ready_tool_{index}"),
                widget.clone(),
            );
            self.tool_rows.push((widget, skill.meta.reference.clone()));
        }
        if self.tool_rows.is_empty() {
            Self::label(cx,&parent,"robotics_empty_tools",self.tr("无已就绪兼容工具；Agent 可文本回复或等待，不能执行动作。","No ready compatible tools. Agent may reply with text or idle; no action is available."),true);
        }
        self.theme = None;
    }
    fn sync_scene_tree(&mut self, cx: &mut Cx) {
        if self.section != Section::Scene {
            return;
        }
        let layout = self.json("layout").unwrap_or(Value::Null);
        let props = self.json("props").unwrap_or(Value::Null);
        let mut instances = BTreeMap::new();
        for row in props["objects"].as_array().into_iter().flatten() {
            if let Some(id) = row["id"].as_str() {
                instances.insert(
                    id.to_owned(),
                    json!({"id":id,"role":"prop","position":row["position"],"rotation":row["rpy"]}),
                );
            }
        }
        for row in layout["instances"].as_array().into_iter().flatten() {
            if let Some(id) = row["id"].as_str() {
                instances.insert(id.to_owned(), row.clone());
            }
        }
        let signature = format!("{instances:?}|{}", self.input("instance_id"));
        if signature == self.scene_signature {
            return;
        }
        self.scene_signature = signature;
        let parent = self.root.widget(cx, ids!(robotics_scene_tree));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear();
        }
        self.scene_rows.clear();
        for (index, (id, row)) in instances.into_iter().enumerate() {
            let widget = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.ResourceRow{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            widget.set_text(
                cx,
                &format!("{} · {}", id, row["role"].as_str().unwrap_or("prop")),
            );
            Self::append(
                cx,
                &parent,
                &format!("robotics_scene_instance_{index}"),
                widget.clone(),
            );
            self.scene_rows.push((widget, row));
        }
        if self.scene_rows.is_empty() {
            Self::label(cx,&parent,"robotics_scene_tree_empty",self.tr("使用目录默认道具；可填写目录道具 ID 修改位姿，或添加方盒。","Uses catalog props. Enter a catalog prop ID to edit its transform, or add a box."),true);
        }
        self.theme = None;
    }
    fn active_job_message(&self, job: &JobRecord) -> String {
        if !matches!(
            job.request.operation,
            JobOperation::TrainAct | JobOperation::TrainRl
        ) || !matches!(job.phase, JobPhase::Starting | JobPhase::Running)
        {
            return job.message.clone();
        }
        let Ok(progress) = serde_json::from_str::<Value>(&job.message) else {
            return job.message.clone();
        };
        let (Some(step), Some(total)) = (progress["step"].as_u64(), progress["total"].as_u64())
        else {
            return job.message.clone();
        };
        if progress["phase"] != "training" || total == 0 || step > total {
            return job.message.clone();
        }
        let mut message = format!("{} {step}/{total}", self.tr("本轮更新", "Updates this run"));
        if let Some(loss) = progress["loss"].as_f64().filter(|value| value.is_finite()) {
            message.push_str(&format!(" · loss {loss:.4}"));
        }
        if let Some(reward) = progress["reward"].as_f64().filter(|value| value.is_finite()) {
            message.push_str(&format!(" · reward {reward:.3}"));
        }
        if let Some(elapsed) = progress["elapsed_s"].as_f64().filter(|value| value.is_finite()) {
            message.push_str(&format!(" · {elapsed:.1}s"));
        }
        message.push_str(self.tr("\n技能质量待测试", "\nSkill quality requires testing"));
        message
    }
    #[cfg(test)]
    fn sync_active(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        self.sync_active_with_unified(cx, s, None, None);
    }
    fn sync_active_with_unified(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        orch: Option<&crate::unified_orchestration::UnifiedOrchSnapshot>,
        cl: Option<&crate::closed_loop::ClosedLoopState>,
    ) {
        let mut jobs: Vec<_> = s.jobs.values().filter(|j| !j.phase.terminal()).collect();
        jobs.sort_by_key(|j| j.generation);
        let ids: Vec<_> = jobs.iter().map(|j| j.id.clone()).collect();
        if self.active_id.as_ref().is_none_or(|id| !ids.contains(id)) {
            self.active_id = jobs
                .iter()
                .rev()
                .find(|job| {
                    matches!(
                        job.phase,
                        JobPhase::Running | JobPhase::Starting | JobPhase::Cancelling
                    )
                })
                .or_else(|| jobs.last())
                .map(|job| job.id.clone());
        }
        let current = self.active_id.as_ref().and_then(|id| s.jobs.get(id));
        let cl_busy = cl.filter(|c| c.busy);
        let orch_rec = orch.filter(|o| {
            o.recorder_status
                .as_ref()
                .is_some_and(|r| r.state == dorobot_studio_core::guided_session::RecorderState::Recording)
                || o.guided_state == dorobot_studio_core::guided_session::GuidedState::Recording
        });
        let orch_seq = orch.filter(|o| {
            o.sequence_run.phase
                == crate::unified_orchestration::SequenceRunPhase::Running
        });
        if ids != self.active_ids {
            self.active_ids = ids;
            let labels = if jobs.is_empty() {
                if let Some(c) = cl_busy {
                    vec![format!(
                        "{} · {}",
                        self.tr("远端训练", "Remote training"),
                        c.remote_training.job_id.as_deref().unwrap_or("running")
                    )]
                } else if let Some(o) = orch_rec {
                    let f = o.recorder_status.as_ref().map(|r| r.frame_count).unwrap_or(0);
                    vec![format!("{} · {f}f", self.tr("录制中", "Recording"))]
                } else if let Some(o) = orch_seq {
                    vec![format!(
                        "{} · {}/{}",
                        self.tr("技能序列", "Skill sequence"),
                        o.sequence_run.completed_steps,
                        o.sequence_run.total_steps
                    )]
                } else {
                    vec![self.tr("无活动作业", "No active jobs").into()]
                }
            } else {
                jobs.iter()
                    .map(|j| format!("{} · {}", localize_job_operation(j.request.operation, self.en), j.id))
                    .collect()
            };
            self.root
                .drop_down(cx, ids!(robotics_active))
                .set_labels(cx, labels);
        }
        let stop_enabled = current.is_some_and(|j| j.phase != JobPhase::Cancelling)
            || cl_busy.is_some()
            || orch_rec.is_some()
            || orch_seq.is_some();
        self.root
            .button(cx, ids!(robotics_stop))
            .set_enabled(cx, stop_enabled);
        if let Some(index) = self
            .active_id
            .as_ref()
            .and_then(|id| self.active_ids.iter().position(|v| v == id))
        {
            self.root
                .drop_down(cx, ids!(robotics_active))
                .set_selected_item(cx, index);
        }
        let status = if let Some(j) = current {
            format!("{}: {}\n{}", localize_job_phase(j.phase, self.en), self.active_job_message(j), j.id)
        } else if let Some(c) = cl_busy {
            format!(
                "{}: {} ({})",
                self.tr("远端训练中", "Remote training"),
                localize_training_phase(&c.remote_training.phase, self.en),
                c.remote_training.job_id.as_deref().unwrap_or("—")
            )
        } else if let Some(o) = orch_rec {
            let f = o.recorder_status.as_ref().map(|r| r.frame_count).unwrap_or(0);
            format!(
                "{} · {f} frames · {}",
                self.tr("统一录制中", "Unified recording"),
                o.profile_id
            )
        } else if let Some(o) = orch_seq {
            format!(
                "{} · {} ({}/{})",
                self.tr("统一序列运行中", "Unified sequence running"),
                o.sequence_run.name,
                o.sequence_run.completed_steps,
                o.sequence_run.total_steps
            )
        } else {
            self.tr(
                "空闲；选中的历史记录不改变取消目标。",
                "Idle. Selecting history does not change the cancel target.",
            )
            .into()
        };
        self.root
            .label(cx, ids!(robotics_active_status))
            .set_text(cx, &status);
    }
    fn sync_episodes(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section != Section::Data {
            return;
        }
        let dataset = self.selected(Kind::Dataset);
        let report = s
            .jobs
            .values()
            .filter(|job| {
                job.request.operation == JobOperation::ValidateDataset
                    && job.request.dataset == dataset
                    && job.phase == JobPhase::Completed
            })
            .max_by_key(|job| job.generation);
        let episodes = report
            .and_then(|job| job.evidence["episodes"].as_array())
            .cloned()
            .unwrap_or_default();
        let signature = format!(
            "{dataset:?}|{episodes:?}|{:?}",
            self.selected_episode
                .as_ref()
                .and_then(|e| e["id"].as_str())
        );
        if signature == self.episode_signature {
            return;
        }
        self.episode_signature = signature;
        let parent = self.root.widget(cx, ids!(robotics_episode_list));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear();
        }
        self.episode_rows.clear();
        for (index, episode) in episodes.into_iter().enumerate() {
            let widget = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.ResourceRow{width:Fill}});
                WidgetRef::script_from_value(vm, value)
            });
            widget.set_text(
                cx,
                &format!(
                    "{} · {} · {} frames",
                    episode["id"].as_str().unwrap_or("?"),
                    episode["status"].as_str().unwrap_or("unknown"),
                    episode["frames"].as_u64().unwrap_or(0)
                ),
            );
            Self::append(
                cx,
                &parent,
                &format!("robotics_episode_{index}"),
                widget.clone(),
            );
            self.episode_rows.push((widget, episode));
        }
        if self.episode_rows.is_empty() {
            Self::label(
                cx,
                &parent,
                "robotics_episode_list_empty",
                self.tr(
                    "先校验所选数据，再浏览运行端返回的实际片段。",
                    "Validate the selected dataset to browse actual returned episodes.",
                ),
                true,
            );
        }
        self.theme = None;
    }
    fn sync_recorded_frames(&mut self, cx: &mut Cx) {
        self.root
            .robotics_viewport(cx, ids!(robotics_overview))
            .release(cx);
        let Some(episode) = self.selected_episode.clone() else {
            return;
        };
        let begin = episode["review"]["frame_range"][0].as_u64().unwrap_or(0);
        let end = episode["review"]["frame_range"][1]
            .as_u64()
            .unwrap_or_else(|| episode["frames"].as_u64().unwrap_or(1));
        let frame = self
            .input("frame")
            .parse::<u64>()
            .unwrap_or(begin)
            .clamp(begin, end.saturating_sub(1).max(begin));
        let generation = u64::MAX - self.data_generation;
        let key = crate::cameras::FrameKey {
            scene_generation: generation,
            job_generation: 0,
            frame,
            simulated_time: 0,
        };
        let mut paths = BTreeMap::new();
        if let Some(cameras) = episode["cameras"].as_object() {
            for (name, path) in cameras {
                if let Some(path) = path.as_str() {
                    let path = PathBuf::from(path);
                    if let Some(directory) = path.parent() {
                        paths.insert(
                            name.clone(),
                            directory.join(format!("{frame:06}-{name}.png")),
                        );
                    }
                }
            }
        }
        self.root.label(cx, ids!(robotics_view_heading)).set_text(
            cx,
            &format!(
                "{} · {}",
                self.tr(
                    "录制浏览（不驱动机器人）",
                    "Recorded review (does not control robot)"
                ),
                episode["id"].as_str().unwrap_or("?")
            ),
        );
        self.sync_camera_presentation(cx, (generation, 0), Self::camera_channel_mask(&paths));
        let reader = self
            .cameras
            .get_or_insert_with(crate::cameras::CameraFrames::new);
        if let Some(result) = reader.take() {
            if result.key == key {
                for image in result.images {
                    let path = match image.name.as_str() {
                        "head" | "head_camera" => ids!(robotics_head),
                        "left_wrist" | "wrist_left" => ids!(robotics_left),
                        _ => ids!(robotics_right),
                    };
                    if let Err(error) = self.root.image(cx, path).load_image_from_data_async(
                        cx,
                        &image.cache_key,
                        image.bytes,
                    ) {
                        self.notice = format!("Recorded camera: {error:?}");
                        self.notice_error = true;
                    }
                }
                self.root.label(cx, ids!(robotics_frame_caption)).set_text(
                    cx,
                    &format!("{}\n{}", result.caption, result.errors.join("\n")),
                );
            }
        }
        if self.frame_key.as_ref() != Some(&key) {
            reader.request(
                key.clone(),
                paths,
                format!(
                    "{} · {} · frame {frame} / {end}",
                    if self.en { "Recorded" } else { "录制" },
                    episode["id"].as_str().unwrap_or("?")
                ),
            );
            self.frame_key = Some(key);
        }
    }
    fn is_dsim_live(
        &self,
        s: &RoboticsSnapshot,
        orch: Option<&crate::unified_orchestration::UnifiedOrchSnapshot>,
    ) -> bool {
        let frame = s
            .latest_frame
            .as_ref()
            .filter(|frame| Self::camera_frame_matches_scene(s, frame));
        orch.is_some_and(|o| {
            o.dsim_connected && (o.dsim_preview.is_some() || !o.dsim_cameras.is_empty())
        }) && (matches!(self.section, Section::Capture | Section::Orchestration)
            || frame.is_none_or(asset_preview))
    }
    fn section_key(&self) -> &'static str {
        match self.section {
            Section::Rl => "rl",
            Section::Capture => "capture",
            Section::Data => "data",
            Section::Train => "train",
            Section::Models => "models",
            Section::Task => "task",
            Section::Device => "device",
            Section::Scene => "scene",
            Section::Skill => "skill",
            Section::Agent => "agent",
            Section::Orchestration => "orchestration",
        }
    }
    pub(super) fn open_help_topic(&mut self, cx: &mut Cx, topic: crate::help_cards::HelpTopic) {
        self.param_help_override = None;
        if self.help_open && self.help_topic == topic {
            self.help_open = false;
        } else {
            self.help_open = true;
            self.help_topic = topic;
        }
        self.sync_help_popover(cx);
        self.root.redraw(cx);
    }
    fn sync_scene_picker_modal(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let modal = self.root.modal(cx, ids!(scene_picker_modal));
        if modal.is_empty() {
            return;
        }
        if !self.scene_picker_open {
            self.scene_picker_modal_opened = false;
            if modal.is_open() {
                modal.close(cx);
            }
            return;
        }
        if !modal.is_open() {
            if self.scene_picker_modal_opened {
                self.scene_picker_open = false;
                self.scene_picker_modal_opened = false;
                return;
            }
            modal.open(cx);
            self.scene_picker_modal_opened = true;
        }
        self.root
            .label(cx, ids!(scene_picker_title))
            .set_text(cx, self.tr("选择标准场景（缩略图预览）", "Pick Standard Scene"));
        let grid = self.root.widget(cx, ids!(scene_picker_grid));
        if let Some(mut v) = grid.borrow_mut::<View>() {
            v.children.clear();
        }
        self.scene_picker_rows.clear();
        #[cfg(test)]
        self.scene_picker_submitted_thumbs.clear();
        let q = self.scene_picker_search.trim().to_ascii_lowercase();
        let mut idx = 0usize;
        for scene in s.resources.scenes.values() {
            let matches = crate::stable_id::matches_id_query(
                &scene.meta.reference.id,
                scene.meta.reference.version,
                &scene.meta.name,
                &q,
            ) || scene.contract.robot_profile.to_ascii_lowercase().contains(&q);
            if !matches {
                continue;
            }
            let card = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Card{width:Fill height:Fit flow:Right padding:8 spacing:10 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let thumb = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    Image{width:128 height:80 fit:ImageFit.Stretch}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let device = s.resources.devices.get(&scene.principal_device.key());
            let jpg = scene
                .layout
                .get("thumbnail_rel_path")
                .and_then(Value::as_str)
                .and_then(|rel| scene_editor_ui::read_safe_scene_thumbnail(&s.data_root, rel))
                .or_else(|| crate::scene_thumbnail::render_scene_thumbnail_jpeg(scene, device).ok());
            if let Some(bytes) = jpg {
                let arc = std::sync::Arc::new(bytes);
                #[cfg(test)]
                self.scene_picker_submitted_thumbs
                    .insert(scene.meta.reference.key(), std::sync::Arc::clone(&arc));
                let cache_name = format!("scene-thumb-{}.jpg", scene.meta.reference.key());
                let _ = thumb
                    .as_image()
                    .load_image_from_data_async(cx, std::path::Path::new(&cache_name), arc);
            }
            Self::append(cx, &card, &format!("scene_pick_thumb_{idx}"), thumb);
            let meta_col = self.column(cx);
            Self::label(
                cx,
                &meta_col,
                &format!("scene_pick_name_{idx}"),
                &format!("{}  (v{})", scene.meta.name, scene.meta.reference.version),
                false,
            );
            Self::label(
                cx,
                &meta_col,
                &format!("scene_pick_id_{idx}"),
                &format!(
                    "{} · {}",
                    scene.meta.reference.key(),
                    scene.contract.robot_profile
                ),
                true,
            );
            let sel_btn = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Primary{width:Fit height:28 padding:Inset{left:12 right:12 top:0 bottom:0} text:"选用此场景"}
                });
                WidgetRef::script_from_value(vm, v)
            });
            sel_btn.set_text(cx, self.tr("选用此场景", "Select Scene"));
            Self::append(cx, &card, &format!("scene_pick_meta_{idx}"), meta_col);
            Self::append(cx, &card, &format!("scene_pick_btn_{idx}"), sel_btn.clone());
            Self::append(cx, &grid, &format!("scene_pick_card_{idx}"), card);
            self.scene_picker_rows.push((sel_btn, scene.meta.reference.clone()));
            idx += 1;
        }
        cx.widget_tree_mark_dirty(grid.widget_uid());
        let light = style::theme_key(cx, &self.root).0;
        style::apply_theme(cx, &grid, light);
        grid.redraw(cx);
    }
    fn sync_help_popover(&self, cx: &mut Cx) {
        let pop = self.root.widget(cx, ids!(robotics_help_popover));
        if pop.is_empty() {
            return;
        }
        pop.set_visible(cx, self.help_open);
        let tab_ids: [&[LiveId]; 7] = [
            ids!(robotics_help_tab_0),
            ids!(robotics_help_tab_1),
            ids!(robotics_help_tab_2),
            ids!(robotics_help_tab_3),
            ids!(robotics_help_tab_4),
            ids!(robotics_help_tab_5),
            ids!(robotics_help_tab_6),
        ];
        for (i, &topic) in crate::help_cards::ALL_HELP_TOPICS.iter().enumerate() {
            let mut btn = self.root.widget(cx, tab_ids[i]);
            btn.set_text(cx, crate::help_cards::topic_tab_label(topic, self.en));
            let on = if topic == self.help_topic && self.param_help_override.is_none() {
                1.0f64
            } else {
                0.0
            };
            script_apply_eval!(cx, btn, {draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
        if let Some((title, body)) = &self.param_help_override {
            self.root.label(cx, ids!(robotics_help_title)).set_text(cx, title);
            self.root.label(cx, ids!(robotics_help_body)).set_text(cx, body);
            return;
        }
        let card = crate::help_cards::help_card(self.help_topic);
        self.root
            .label(cx, ids!(robotics_help_title))
            .set_text(cx, if self.en { card.title_en } else { card.title_zh });
        self.root
            .label(cx, ids!(robotics_help_body))
            .set_text(cx, &crate::help_cards::format_help_card_body(self.help_topic, self.en));
    }
    fn sync_frames(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        orch: Option<&crate::unified_orchestration::UnifiedOrchSnapshot>,
    ) {
        if self.section == Section::Data && self.selected_episode.is_some() {
            self.sync_recorded_frames(cx);
            return;
        }
        if self.section == Section::Data && self.sync_curation_frames(cx) {
            return;
        }
        let frame = s
            .latest_frame
            .as_ref()
            .filter(|frame| Self::camera_frame_matches_scene(s, frame));
        let dsim_live = self.is_dsim_live(s, orch);
        if dsim_live {
            if let Some(orch) = orch {
                let overview = orch
                    .dsim_cameras
                    .get("studio_workstation")
                    .or_else(|| orch.dsim_cameras.get("overview"))
                    .or_else(|| orch.dsim_cameras.get("studio_overview"))
                    .or(orch.dsim_preview.as_ref())
                    .map(|p| p.as_ref());
                let head = orch
                    .dsim_cameras
                    .get("head")
                    .or_else(|| orch.dsim_cameras.get("head_camera"))
                    .or_else(|| orch.dsim_cameras.get("head_rgb"))
                    .map(|p| p.as_ref());
                let left = orch
                    .dsim_cameras
                    .get("left_wrist")
                    .or_else(|| orch.dsim_cameras.get("wrist_left"))
                    .or_else(|| orch.dsim_cameras.get("left_wrist_rgb"))
                    .map(|p| p.as_ref());
                let right = orch
                    .dsim_cameras
                    .get("right_wrist")
                    .or_else(|| orch.dsim_cameras.get("wrist_right"))
                    .or_else(|| orch.dsim_cameras.get("right_wrist_rgb"))
                    .map(|p| p.as_ref());
                let channels = [head.is_some(), left.is_some(), right.is_some()];
                self.cameras = None;
                self.frame_key = None;
                let dsim_cam_id = (u64::MAX, 1);
                if self.camera_identity != Some(dsim_cam_id) {
                    self.dsim_camera_seqs = [0; 3];
                }
                self.sync_camera_presentation(cx, dsim_cam_id, channels);
                self.root
                    .label(cx, ids!(robotics_observation_hint))
                    .set_text(cx, "");
                let light = style::theme_key(cx, &self.root).0;
                if self.root.widget(cx, ids!(robotics_scene_view)).visible() {
                    self.root
                        .robotics_viewport(cx, ids!(robotics_overview))
                        .sync_dsim_preview(
                            cx,
                            overview,
                            orch.dsim_default_orbit,
                            orch.dsim_active_orbit,
                            orch.dsim_orbit_supported,
                            light,
                            self.en,
                            &orch.dsim_backend_id,
                        );
                } else {
                    self.root
                        .robotics_viewport(cx, ids!(robotics_overview))
                        .pause_dsim_preview(cx);
                }
                if self.root.widget(cx, ids!(robotics_camera_strip)).visible() {
                    for (idx, (path, preview_opt)) in [
                        (ids!(robotics_head), head),
                        (ids!(robotics_left), left),
                        (ids!(robotics_right), right),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if let Some(p) = preview_opt {
                            let expected = (p.width as usize)
                                .checked_mul(p.height as usize)
                                .and_then(|px| px.checked_mul(3));
                            if p.width > 0 && p.height > 0 && expected == Some(p.rgb.len()) {
                                if self.dsim_camera_seqs[idx] != p.sequence {
                                    let bgra = crate::viewport::rgb8_to_bgra_u32(&p.rgb);
                                    let texture = Texture::new_with_format(
                                        cx,
                                        TextureFormat::VecBGRAu8_32 {
                                            data: Some(bgra),
                                            width: p.width as usize,
                                            height: p.height as usize,
                                            updated: TextureUpdated::Full,
                                        },
                                    );
                                    self.root.image(cx, path).set_texture(cx, Some(texture));
                                    self.dsim_camera_seqs[idx] = p.sequence;
                                    self.root.redraw(cx);
                                }
                            }
                        } else {
                            self.dsim_camera_seqs[idx] = 0;
                        }
                    }
                }
                let backend = if orch.dsim_backend_id.trim().is_empty() {
                    "dsim"
                } else {
                    orch.dsim_backend_id.trim()
                };
                let estop_tag = if orch.arp_state
                    == dorobot_studio_core::arp_backend::ArpState::Estopped
                {
                    if self.en {
                        " · E-STOP"
                    } else {
                        " · 急停锁存"
                    }
                } else {
                    ""
                };
                let heading = if self.en {
                    format!(
                        "DSIM live · {backend} · {} · tick {}{estop_tag}",
                        orch.profile_id, orch.dsim_sim_tick
                    )
                } else {
                    format!(
                        "DSIM 实时观测 · {backend} · {} · tick {}{estop_tag}",
                        orch.profile_id, orch.dsim_sim_tick
                    )
                };
                self.root
                    .label(cx, ids!(robotics_view_heading))
                    .set_text(cx, &heading);
                let active_cams = channels.iter().filter(|v| **v).count();
                let frames = orch
                    .recorder_status
                    .as_ref()
                    .map(|r| r.frame_count)
                    .unwrap_or(orch.dsim_frames);
                let dropped = orch
                    .recorder_status
                    .as_ref()
                    .map(|r| r.dropped_frames)
                    .unwrap_or(0);
                let drop_tag = if dropped > 0 {
                    if self.en {
                        format!(" · drop {dropped}")
                    } else {
                        format!(" · 丢帧 {dropped}")
                    }
                } else {
                    String::new()
                };
                let res = overview
                    .map(|p| format!("{}x{}", p.width, p.height))
                    .unwrap_or_else(|| "-".into());
                let caption = if self.en {
                    let guided_en = match orch.guided_state {
                        dorobot_studio_core::guided_session::GuidedState::Idle => "Idle",
                        dorobot_studio_core::guided_session::GuidedState::Recording => "Recording",
                        dorobot_studio_core::guided_session::GuidedState::Stopping => "Stopping",
                        dorobot_studio_core::guided_session::GuidedState::ReviewReady => "Review Ready",
                        dorobot_studio_core::guided_session::GuidedState::Uploading => "Saving",
                        dorobot_studio_core::guided_session::GuidedState::Uploaded => "Saved",
                        dorobot_studio_core::guided_session::GuidedState::Error => "Error",
                    };
                    format!(
                        "{guided_en} · frames {frames}{drop_tag} · saved {} · cams {active_cams}/3 · {res} · ARP {} / DSIM {}",
                        orch.completed_episodes,
                        orch.arp_state_label(),
                        orch.dsim_phase
                    )
                } else {
                    let guided_zh = match orch.guided_state {
                        dorobot_studio_core::guided_session::GuidedState::Idle => "空闲",
                        dorobot_studio_core::guided_session::GuidedState::Recording => "录制中",
                        dorobot_studio_core::guided_session::GuidedState::Stopping => "停止中",
                        dorobot_studio_core::guided_session::GuidedState::ReviewReady => "待确认",
                        dorobot_studio_core::guided_session::GuidedState::Uploading => "保存中",
                        dorobot_studio_core::guided_session::GuidedState::Uploaded => "已保存",
                        dorobot_studio_core::guided_session::GuidedState::Error => "错误",
                    };
                    let arp_zh = match orch.arp_state_label() {
                        "TeleopEnabled" => "遥操就绪",
                        "Estopped" => "急停",
                        "LeaseHeld" => "已租用",
                        "Connected" => "已连接",
                        "Disconnected" => "未连接",
                        other => other,
                    };
                    let dsim_zh = match orch.dsim_phase.as_str() {
                        "ready" => "就绪",
                        "paused" => "暂停",
                        "recording" => "录制中",
                        "review" => "审核",
                        "estopped" => "急停",
                        "stopped" => "已停止",
                        "disconnected" => "未连",
                        "starting" => "启动中",
                        "reset_required" => "需复位",
                        other => other,
                    };
                    format!(
                        "{guided_zh} · 帧 {frames}{drop_tag} · 已存 {} · 相机 {active_cams}/3 · {res} · {arp_zh} / {dsim_zh}",
                        orch.completed_episodes,
                    )
                };
                self.root
                    .label(cx, ids!(robotics_frame_caption))
                    .set_text(cx, &caption);
                return;
            }
        }
        self.dsim_camera_seqs = [0; 3];
        let channels = Self::live_camera_channels(s);
        self.sync_camera_presentation(
            cx,
            (s.scene_generation, frame.map(|f| f.generation).unwrap_or(0)),
            channels,
        );
        let light = style::theme_key(cx, &self.root).0;
        if self.root.widget(cx, ids!(robotics_scene_view)).visible() {
            self.root
                .robotics_viewport(cx, ids!(robotics_overview))
                .sync_snapshot(cx, s, self.lab, light, self.en);
        } else {
            self.root
                .robotics_viewport(cx, ids!(robotics_overview))
                .release(cx);
        }
        let loaded_model_tag = s.loaded_models.first().map(|r| {
            let badge = s
                .resources
                .models
                .get(&r.key())
                .and_then(|m| policy_provider_badge(m.provenance["provider"].as_str()));
            match badge {
                Some(arch) => format!("\n{}: {} ({arch})", self.tr("模型", "Model"), r.id),
                None => format!("\n{}: {}", self.tr("模型", "Model"), r.id),
            }
        }).unwrap_or_default();
        let heading = if let Some(frame) = frame {
            if asset_preview(frame) {
                self.tr("模型预览 · 未运行", "Model preview · not running")
                    .to_owned()
            } else {
                format!(
                    "{} · {:.2} sim s{loaded_model_tag}",
                    self.tr("当前观测", "Current observation"),
                    frame.simulated_s
                )
            }
        } else {
            self.tr("等待当前场景观测", "Waiting for scene observation")
                .to_owned()
        };
        self.root
            .label(cx, ids!(robotics_view_heading))
            .set_text(cx, &heading);
        if !self.root.widget(cx, ids!(robotics_camera_strip)).visible() {
            self.root.label(cx, ids!(robotics_frame_caption)).set_text(
                cx,
                &frame
                    .map(|frame| frame_caption(frame, self.en))
                    .unwrap_or_else(|| {
                        self.tr("无观测 · 未运行", "No observation · not running")
                            .into()
                    }),
            );
            self.cameras = None;
            self.frame_key = None;
            return;
        }
        let Some(frame) = frame else {
            self.root.label(cx, ids!(robotics_frame_caption)).set_text(
                cx,
                self.tr("无观测 · 未运行", "No observation · not running"),
            );
            self.cameras = None;
            self.frame_key = None;
            for path in [
                ids!(robotics_head),
                ids!(robotics_left),
                ids!(robotics_right),
            ] {
                self.root.image(cx, path).set_texture(cx, None);
            }
            return;
        };
        if self
            .frame_key
            .as_ref()
            .is_some_and(|key| key.scene_generation != s.scene_generation)
        {
            for path in [
                ids!(robotics_head),
                ids!(robotics_left),
                ids!(robotics_right),
            ] {
                self.root.image(cx, path).set_texture(cx, None);
            }
        }
        let key = crate::cameras::FrameKey {
            scene_generation: s.scene_generation,
            job_generation: frame.generation,
            frame: frame.frame_index,
            simulated_time: frame.simulated_s.to_bits(),
        };
        let reader = self
            .cameras
            .get_or_insert_with(crate::cameras::CameraFrames::new);
        if let Some(result) = reader.take() {
            if result.key.scene_generation == s.scene_generation
                && result.key.job_generation == frame.generation
            {
                for image in result.images {
                    let available = Self::camera_channel_index(&image.name)
                        .is_some_and(|index| self.camera_channels[index]);
                    if !available {
                        continue;
                    }
                    let path = match image.name.as_str() {
                        "head" | "head_camera" => ids!(robotics_head),
                        "left_wrist" | "wrist_left" => ids!(robotics_left),
                        _ => ids!(robotics_right),
                    };
                    if let Err(error) = self.root.image(cx, path).load_image_from_data_async(
                        cx,
                        &image.cache_key,
                        image.bytes,
                    ) {
                        self.notice = format!("Camera: {error:?}");
                        self.notice_error = true;
                    }
                }
                self.root.label(cx, ids!(robotics_frame_caption)).set_text(
                    cx,
                    &format!(
                        "{}{}",
                        result.caption,
                        if result.errors.is_empty() {
                            String::new()
                        } else {
                            format!("\n{}", result.errors.join(" · "))
                        }
                    ),
                );
            }
        }
        if self.frame_key.as_ref() != Some(&key) {
            let paths = frame
                .cameras
                .iter()
                .filter(|(name, _)| {
                    Self::camera_channel_index(name).is_some_and(|i| self.camera_channels[i])
                })
                .map(|(name, path)| (name.clone(), path.clone()))
                .collect();
            reader.request(key.clone(), paths, frame_caption(frame, self.en));
            self.frame_key = Some(key);
        }
    }
    fn camera_channel_index(name: &str) -> Option<usize> {
        match name {
            "head" | "head_camera" => Some(0),
            "left_wrist" | "wrist_left" => Some(1),
            "right_wrist" | "wrist_right" => Some(2),
            _ => None,
        }
    }
    fn camera_channel_mask(paths: &BTreeMap<String, PathBuf>) -> [bool; 3] {
        let mut mask = [false; 3];
        for name in paths.keys() {
            if let Some(index) = Self::camera_channel_index(name) {
                mask[index] = true;
            }
        }
        mask
    }
    fn camera_frame_matches_scene(s: &RoboticsSnapshot, frame: &FrameDescriptor) -> bool {
        let bound = s.jobs.get(&frame.job_id).and_then(|job| {
            job.request.scene.as_ref().or_else(|| {
                job.request
                    .task
                    .as_ref()
                    .and_then(|r| s.resources.tasks.get(&r.key()))
                    .map(|task| &task.scene)
            })
        });
        bound.is_none_or(|scene| Some(scene) == s.loaded_scene.as_ref())
    }
    fn live_camera_channels(s: &RoboticsSnapshot) -> [bool; 3] {
        if s.loaded_scene
            .as_ref()
            .and_then(|r| s.resources.scenes.get(&r.key()))
            .is_some_and(|scene| scene.contract.sensor_profile == "zealot.head-rgb.v1")
        {
            return [true, false, false];
        }
        s.latest_frame
            .as_ref()
            .filter(|frame| Self::camera_frame_matches_scene(s, frame))
            .map(|frame| Self::camera_channel_mask(&frame.cameras))
            .unwrap_or([false; 3])
    }
    fn sync_camera_presentation(&mut self, cx: &mut Cx, identity: (u64, u64), channels: [bool; 3]) {
        let changed = self.camera_identity != Some(identity);
        if changed || self.camera_channels != channels {
            self.cameras = None;
            self.frame_key = None;
        }
        for (index, path) in [
            ids!(robotics_head),
            ids!(robotics_left),
            ids!(robotics_right),
        ]
        .into_iter()
        .enumerate()
        {
            if changed || !channels[index] {
                self.root.image(cx, path).set_texture(cx, None);
            }
        }
        if changed {
            self.root.label(cx, ids!(robotics_frame_caption)).set_text(
                cx,
                self.tr("等待当前观测", "Waiting for current observation"),
            );
        }
        self.camera_identity = Some(identity);
        self.camera_channels = channels;
        let single = self.root.drop_down(cx, ids!(robotics_single_camera));
        let index = single.selected_item();
        if index > 0 && !channels.get(index - 1).copied().unwrap_or(false) {
            single.set_selected_item(
                cx,
                channels
                    .iter()
                    .position(|available| *available)
                    .map(|i| i + 1)
                    .unwrap_or(0),
            );
        }
        self.apply_layout(cx);
    }
    #[cfg(test)]
    fn camera_strip_width_script(vm: &mut ScriptVm, size: Size) -> ScriptMod {
        match size {
            Size::Fixed(width) => script! {__script_source__{width:#(width)}},
            // apply-eval creates its own script scope; never borrow Fill from
            // an earlier widget constructor or another panel's prelude.
            _ => script! {__script_source__{width:mod.prelude.widgets.Fill}},
        }
    }
    pub(super) fn is_model_eval_stage_active(&self) -> bool {
        self.model_registry_ui.eval_stage_open || self.arp_rollout_supervisor.active
    }
    pub(super) fn is_master_list_mode(&self) -> bool {
        (self.section == Section::Scene && self.scene_editor_ui.list_mode)
            || (self.lab == Lab::Training
                && self.section == Section::Task
                && matches!(
                    self.task_ui.hub_mode,
                    task_ui::TaskHubMode::TaskList | task_ui::TaskHubMode::TaskWorkspace(_)
                ))
            || (self.lab == Lab::Training
                && self.section == Section::Models
                && !self.is_model_eval_stage_active())
            || (self.lab == Lab::Assembly
                && self.section == Section::Device
                && !self.assembly_visual.legacy_advanced_mode)
    }
    pub(super) fn is_full_width_form_section(&self) -> bool {
        !self.is_master_list_mode()
            && ((self.lab == Lab::Training && matches!(self.section, Section::Train | Section::Rl))
                || (self.lab == Lab::Assembly && self.assembly_visual.legacy_advanced_mode))
    }
    pub(super) fn apply_master_list_visibility(&mut self, cx: &mut Cx) {
        let master = self.is_master_list_mode();
        let full_form = self.is_full_width_form_section();
        let ml = self.root.widget(cx, ids!(robotics_master_list));
        if !ml.is_empty() {
            ml.set_visible(cx, master);
        }
        let vp = self.root.widget(cx, ids!(robotics_viewport));
        if !vp.is_empty() {
            vp.set_visible(cx, !master && !full_form);
        }
        let insp = self.root.widget(cx, ids!(robotics_inspector));
        if !insp.is_empty() {
            insp.set_visible(cx, !master);
            if !master {
                let target_w = if full_form {
                    -1.0
                } else {
                    let root_w = self.root.area().clipped_rect(cx).size.x;
                    if root_w >= 1360.0 {
                        380.0
                    } else if root_w >= 1120.0 {
                        356.0
                    } else {
                        336.0
                    }
                };
                if self.inspector_width != Some(target_w) {
                    let mut inspector = insp.clone();
                    if target_w < 0.0 {
                        script_apply_eval!(cx, inspector, { width: mod.turtle.Fill });
                    } else {
                        script_apply_eval!(cx, inspector, { width: #(target_w) });
                    }
                    self.inspector_width = Some(target_w);
                }
            }
        }
        if master || full_form {
            let dr = self.root.widget(cx, ids!(robotics_drawer));
            if !dr.is_empty() {
                dr.set_visible(cx, false);
            }
        }
        let hide_toolbar_left = self.lab == Lab::Scene || master || full_form;
        let toolbar_left = self.root.widget(cx, ids!(robotics_toolbar_left));
        if !toolbar_left.is_empty() {
            toolbar_left.set_visible(cx, !hide_toolbar_left);
        }
        if hide_toolbar_left {
            let principal_lbl = self.root.widget(cx, ids!(robotics_principal_robot));
            if !principal_lbl.is_empty() {
                principal_lbl.set_visible(cx, false);
            }
        }
    }
    fn apply_layout(&mut self, cx: &mut Cx) {
        self.apply_master_list_visibility(cx);
        let mode = self
            .root
            .drop_down(cx, ids!(robotics_layout))
            .selected_item();
        let single = self
            .root
            .drop_down(cx, ids!(robotics_single_camera))
            .selected_item();
        let single_camera = mode == 3 && single > 0;
        let compare = mode == 2;
        let count = if single_camera {
            1
        } else {
            self.camera_channels.iter().filter(|v| **v).count()
        };
        self.root
            .widget(cx, ids!(robotics_single_camera))
            .set_visible(cx, mode == 3);
        let recorded = self.section == Section::Data && self.selected_episode.is_some();
        self.root
            .widget(cx, ids!(robotics_camera_back))
            .set_visible(cx, single_camera || compare || recorded);
        self.root.button(cx, ids!(robotics_camera_back)).set_text(
            cx,
            if recorded {
                self.tr("回到现场", "Return to live scene")
            } else {
                self.tr("返回场景", "Return to scene")
            },
        );
        let show_strip = count > 0 && (mode != 3 || single_camera);
        self.root
            .widget(cx, ids!(robotics_camera_dock))
            .set_visible(cx, show_strip);
        self.root
            .widget(cx, ids!(robotics_camera_strip))
            .set_visible(cx, show_strip);
        self.root
            .widget(cx, ids!(robotics_scene_view))
            .set_visible(cx, count == 0 || (!compare && !single_camera));
        for (index, path) in [
            ids!(robotics_head_view),
            ids!(robotics_left_view),
            ids!(robotics_right_view),
        ]
        .into_iter()
        .enumerate()
        {
            self.root.widget(cx, path).set_visible(
                cx,
                self.camera_channels[index] && (!single_camera || single == index + 1),
            );
        }
        let area = self
            .root
            .widget(cx, ids!(robotics_viewport))
            .area()
            .clipped_rect(cx)
            .size;
        let width = if area.x > 0. { area.x } else { 800. };
        let height = if area.y > 0. { area.y } else { 600. };
        let tools_height = self
            .root
            .widget(cx, ids!(robotics_scene_tools))
            .area()
            .clipped_rect(cx)
            .size
            .y;
        let timeline_visible = self.root.widget(cx, ids!(robotics_timeline)).visible();
        let signature = (
            width.to_bits(),
            height.to_bits(),
            tools_height.to_bits(),
            mode,
            single,
            self.camera_channels,
            self.section,
            timeline_visible,
        );
        if self.camera_geometry == Some(signature) {
            return;
        }
        self.camera_geometry = Some(signature);
        let top = tools_height.max(if width < 400. { 112. } else { 76. }) + 16.;
        let bottom = if self.section == Section::Data {
            88.
        } else {
            52.
        };
        let available_width = (width - 24.).max(1.);
        let available_height = (height - top - bottom - 8.).max(1.);
        let docked = mode == 0 && count > 0;
        let (card_width, card_height, horizontal) = if docked {
            let max_card_h = if height < 580.0 {
                (height * 0.20).clamp(80., 108.)
            } else {
                (height * 0.24).clamp(96., 132.)
            };
            let n = count.max(1) as f64;
            let max_card_w_by_w = ((available_width - (n - 1.) * 4. - 8.) / n).max(72.);
            let max_card_w_by_h = ((max_card_h - 20.) / 0.75).max(72.);
            let cw = max_card_w_by_w.min(max_card_w_by_h);
            (cw, cw * 0.75 + 20., true)
        } else {
            camera_dimensions(
                available_width,
                available_height,
                count,
                compare,
                single_camera,
            )
        };
        let n = count.max(1) as f64;
        let mut strip_width = if horizontal {
            n * card_width + (n - 1.) * 4. + 8.
        } else {
            card_width + 8.
        };
        let mut strip_height = if horizontal {
            card_height + 8.
        } else {
            n * card_height + (n - 1.) * 4. + 8.
        };
        let three_compare = compare && self.camera_channels == [true; 3];
        let mut widths = [card_width; 3];
        let mut strip_flow = if horizontal {
            Flow::right()
        } else {
            Flow::Down
        };
        let mut wrist_flow = if horizontal {
            Flow::right()
        } else {
            Flow::Down
        };
        if three_compare {
            let (large, small, w, h, side) =
                camera_comparison_dimensions(available_width, available_height);
            widths = [large, small, small];
            strip_width = w + 8.;
            strip_height = h + 8.;
            strip_flow = if side { Flow::right() } else { Flow::Down };
            wrist_flow = if side { Flow::Down } else { Flow::right() };
        }
        let mut strip = self.root.widget(cx, ids!(robotics_camera_strip));
        script_apply_eval!(cx,strip,{width:#(strip_width) height:#(strip_height) flow:#(strip_flow)});
        let mut wrists = self.root.widget(cx, ids!(robotics_wrist_views));
        wrists.set_visible(
            cx,
            (self.camera_channels[1] && (!single_camera || single == 2))
                || (self.camera_channels[2] && (!single_camera || single == 3)),
        );
        script_apply_eval!(cx,wrists,{flow:#(wrist_flow)});
        let mut layer = self.root.widget(cx, ids!(robotics_camera_layer));
        let x = if compare || single_camera || docked {
            0.5
        } else if mode == 1 {
            0.0
        } else {
            1.0
        };
        let y = if compare || single_camera {
            0.5
        } else if docked {
            1.0
        } else {
            0.0
        };
        let pad_bottom = if docked {
            if height < 580.0 { 6. } else { 10. }
        } else {
            bottom
        };
        let dock_status_reserve = if docked { 28. } else { 0. };
        let dock_reserve = if docked {
            strip_height + dock_status_reserve + 18.
        } else {
            0.
        };
        script_apply_eval!(cx,layer,{align:mod.turtle.Align{x:#(x) y:#(y)} padding:mod.turtle.Inset{left:8 right:8 top:#(top) bottom:#(pad_bottom)}});
        let mut scene_view = self.root.widget(cx, ids!(robotics_scene_view));
        script_apply_eval!(cx,scene_view,{padding:mod.turtle.Inset{left:0 right:0 top:0 bottom:#(dock_reserve)}});
        let mut caption_layer = self.root.widget(cx, ids!(robotics_frame_caption_layer));
        let caption_bottom = if self.section == Section::Data {
            (if docked { dock_reserve } else { 0. }) + 224. + 8.
        } else {
            8.
        };
        script_apply_eval!(cx,caption_layer,{padding:mod.turtle.Inset{left:8 right:8 top:8 bottom:#(caption_bottom)}});
        let mut dock_status_wrap = self.root.widget(cx, ids!(robotics_dock_status_wrap));
        dock_status_wrap.set_visible(cx, docked);
        if docked {
            let status_w = (strip_width + 180.).min((width - 24.).max(120.)).max(120.);
            script_apply_eval!(cx,dock_status_wrap,{width:#(status_w)});
        }
        self.root
            .widget(cx, ids!(robotics_frame_caption))
            .set_visible(cx, !docked && self.section != Section::Data);
        self.root
            .widget(cx, ids!(robotics_frame_caption_float))
            .set_visible(cx, self.section != Section::Data && (!docked || timeline_visible));
        for (index, path) in [
            ids!(robotics_head_view),
            ids!(robotics_left_view),
            ids!(robotics_right_view),
        ]
        .into_iter()
        .enumerate()
        {
            let mut card = self.root.widget(cx, path);
            let w = widths[index];
            let h = w * 0.75 + 20.;
            script_apply_eval!(cx,card,{width:#(w) height:#(h)});
        }
        // The source line is clamped to the actual canvas, including an open drawer.
        let caption_width = (width - 32.).clamp(1., 420.);
        let mut caption = self.root.widget(cx, ids!(robotics_frame_caption));
        script_apply_eval!(cx,caption,{width:#(caption_width)});
        let heading_width = (width - 32.).clamp(1., 300.);
        let mut heading = self.root.widget(cx, ids!(robotics_view_heading));
        script_apply_eval!(cx,heading,{width:#(heading_width)});
        let tools_width = (width - 16.).clamp(1., 320.);
        let mut tools = self.root.widget(cx, ids!(robotics_scene_tools));
        script_apply_eval!(cx,tools,{width:#(tools_width)});
        let panel_width = (width * 0.42).clamp(160., 320.).min((width - 16.).max(1.));
        let mut panel = self.root.widget(cx, ids!(robotics_workflow_panel));
        script_apply_eval!(cx,panel,{width:#(panel_width)});
        self.root.redraw(cx);
    }
}
impl PluginPanel for RoboticsPanel {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }
    fn reapply_source(&self, vm: &mut ScriptVm) -> Option<ScriptValue> {
        Some(Self::template(vm))
    }
    fn wants_periodic_sync(&self) -> bool {
        true
    }
    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        self.runtime.poll();
        let host_estop_epoch = dorobot_studio_core::whole_body::host_estop_epoch();
        if host_estop_epoch > self.last_host_estop_epoch {
            self.last_host_estop_epoch = host_estop_epoch;
            self.pending_rearm_wait = None;
            if dorobot_studio_core::whole_body::is_host_estop_latched() {
                self.runtime.with_real_capture(|rc| {
                    let now = Instant::now();
                    let f = rc.facts(now);
                    if f.connected.is_some() || f.teleop_enabled || f.enable_pending {
                        let _ = rc.emergency_stop(now);
                    }
                });
                self.runtime
                    .dispatch_orch(crate::unified_orchestration::UnifiedOrchIntent::TriggerEstop);
                let raw_reason = dorobot_studio_core::whole_body::host_estop_reason();
                let reason_label = match raw_reason.as_str() {
                    "host_hotkey_estop" => self.tr("快捷键", "hotkey"),
                    "robot_manager_teleop" => self.tr("遥操测试", "teleop"),
                    "robotics_workspace" => self.tr("工作区急停", "workspace"),
                    other if !other.trim().is_empty() => other,
                    _ => self.tr("急停请求", "E-STOP"),
                };
                self.notice = if self.en {
                    format!(
                        "Emergency stop triggered ({reason_label}): active control outputs halted."
                    )
                } else {
                    format!("已触发急停 E-STOP（{reason_label}）：控制输出已中止。")
                };
                self.notice_error = true;
            }
        }
        let host_estop_clear_epoch = dorobot_studio_core::whole_body::host_estop_clear_epoch();
        if host_estop_clear_epoch > self.last_host_estop_clear_epoch {
            self.last_host_estop_clear_epoch = host_estop_clear_epoch;
            if !dorobot_studio_core::whole_body::is_host_estop_latched() {
                self.runtime.with_real_capture(|rc| {
                    if !rc.has_pending_or_unconfirmed_stop() {
                        rc.clear_estop_if_active();
                    }
                });
                if self.pending_rearm_wait.is_none() {
                    self.clear_feedback(cx);
                }
            }
        }
        let Some(s) = context.backend.robotics() else {
            self.root
                .label(cx, ids!(robotics_notice))
                .set_text(cx, "Studio robotics service unavailable / 业务服务不可用");
            return;
        };
        if self.lab == Lab::Assembly && self.assembly_visual.legacy_advanced_mode {
            let ledger_sig = Self::assembly_ledger_content_sig(s, self.section);
            if self.last_ledger_sig != ledger_sig {
                self.last_ledger_sig = ledger_sig;
                if self.built {
                    self.remember();
                    self.build(cx, s);
                }
            }
        }
        let my_plugin_id = match self.lab {
            Lab::Scene => "robotics_scene_lab",
            Lab::Training => "robotics_training_lab",
            Lab::Assembly => "robotics_assembly_lab",
        };
        let pending_subnav = crate::take_sidebar_sub_nav_commands_for(my_plugin_id);
        if !pending_subnav.is_empty() {
            let active_reason = self.active_control_reason(Some(s), Some(context.backend));
            for cmd in pending_subnav {
                match (self.lab, cmd) {
                    (Lab::Scene, crate::SidebarSubNavCommand::SceneLibrary) => {
                        self.scene_editor_ui.list_mode = true;
                        self.scene_editor_ui.clear_scene_list_sig();
                        self.inspector_width = None;
                        self.build_scene_editor_sync_vis(cx);
                    }
                    (Lab::Training, crate::SidebarSubNavCommand::TrainingTab(idx)) => {
                        let target = if idx == 1 { Section::Rl } else { Section::Task };
                        let leaving_view = self.section != target
                            || (idx == 0 && self.task_scoped_mode);
                        if leaving_view {
                            if let Some(reason) = active_reason.as_deref() {
                                self.open_leave_section_guard(cx, Some(target), false, reason);
                                break;
                            }
                        }
                        self.task_scoped_mode = false;
                        if idx == 0 {
                            self.task_ui.hub_mode = task_ui::TaskHubMode::TaskList;
                            self.task_ui.hub_local_sig.clear();
                        }
                        if self.section != target {
                            self.switch(cx, s, target);
                        } else {
                            self.build(cx, s);
                        }
                        self.inspector_width = None;
                        self.apply_layout(cx);
                    }
                    (Lab::Assembly, crate::SidebarSubNavCommand::AssemblyTab(idx)) => {
                        let target_tab = if idx == 0 { 0u8 } else { 2u8 };
                        if target_tab != self.assembly_primary_tab_index() {
                            if let Some(reason) = active_reason.as_deref() {
                                self.pending_leave_assembly_tab = Some(target_tab);
                                self.open_leave_section_guard(cx, None, false, reason);
                                break;
                            }
                        }
                        self.remember();
                        self.apply_assembly_primary_tab(cx, s, target_tab);
                        self.inspector_width = None;
                        self.apply_layout(cx);
                    }
                    _ => {}
                }
            }
        }
        let mut handled_mode_request = false;
        if self.lab == Lab::Training
            && dorobot_studio_core::real_teleop::take_open_real_capture_request()
        {
            handled_mode_request = true;
            self.capture_mode_needs_reconcile = false;
            self.switch(cx, s, Section::Capture);
            if let Err(err) = self.try_switch_capture_env_mode(
                cx,
                crate::closed_loop::EnvironmentMode::Real,
            ) {
                let actual_sim =
                    self.real_capture_ui.env_mode == crate::closed_loop::EnvironmentMode::Sim;
                dorobot_studio_core::real_teleop::set_real_capture_active(!actual_sim);
                dorobot_studio_core::real_teleop::sync_host_simulation_mode(actual_sim);
                self.notice = err;
                self.notice_error = true;
            }
        }
        if self.lab == Lab::Training
            && dorobot_studio_core::real_teleop::take_open_sim_capture_request()
        {
            handled_mode_request = true;
            self.capture_mode_needs_reconcile = false;
            if self.section == Section::Capture {
                if let Err(err) = self.try_switch_capture_env_mode(
                    cx,
                    crate::closed_loop::EnvironmentMode::Sim,
                ) {
                    let actual_sim =
                        self.real_capture_ui.env_mode == crate::closed_loop::EnvironmentMode::Sim;
                    dorobot_studio_core::real_teleop::set_real_capture_active(!actual_sim);
                    dorobot_studio_core::real_teleop::sync_host_simulation_mode(actual_sim);
                    self.notice = err;
                    self.notice_error = true;
                }
            } else {
                let busy = self
                    .runtime
                    .with_real_capture(|rc| rc.is_busy_for_mode_switch())
                    || self.real_capture_ui.last_serial_recording
                    || self.real_capture_ui.last_serial_has_take;
                if !busy {
                    self.real_capture_ui.env_mode = crate::closed_loop::EnvironmentMode::Sim;
                    dorobot_studio_core::real_teleop::set_real_capture_active(false);
                    dorobot_studio_core::real_teleop::set_capture_effective_sim_mode(None);
                }
            }
        }
        if self.lab == Lab::Training
            && self.section == Section::Capture
            && self.capture_mode_needs_reconcile
            && !handled_mode_request
        {
            self.capture_mode_needs_reconcile = false;
            let host_sim = context.backend.workflow().simulation;
            let target_mode = if host_sim {
                crate::closed_loop::EnvironmentMode::Sim
            } else {
                crate::closed_loop::EnvironmentMode::Real
            };
            if self.real_capture_ui.env_mode != target_mode {
                let _ = self.try_switch_capture_env_mode(cx, target_mode);
            } else {
                dorobot_studio_core::real_teleop::set_capture_effective_sim_mode(Some(host_sim));
            }
        }
        if let Some((action, since)) = self.pending_stop_confirmed_leave {
            if self.active_control_reason(Some(s), Some(context.backend)).is_none() {
                self.pending_stop_confirmed_leave = None;
                self.execute_pending_leave_action(cx, s, action);
            } else if since.elapsed() >= std::time::Duration::from_secs(5) {
                self.pending_stop_confirmed_leave = None;
                self.notice = self
                    .tr(
                        "停机尚未确认，已保留当前页面。请确认机器人静止或按 F12 急停。",
                        "Stop not yet confirmed; stayed on current page. Verify stillness or press F12 E-STOP.",
                    )
                    .into();
                self.notice_error = true;
            }
        }
        let host_english = context.language == dorobot_studio_core::i18n::Language::English;
        if !self.built
            && self.lab == Lab::Training
            && self.section == Section::Task
            && self.selected(Kind::Task).is_none()
            && s.resources.tasks.is_empty()
        {
            self.section = Section::Capture;
        }
        if self.host_english != Some(host_english) {
            self.host_english = Some(host_english);
            if self.en != host_english {
                self.remember();
                self.en = host_english;
                self.build(cx, s);
            }
        }
        let scene = self
            .selected(Kind::Scene)
            .as_ref()
            .and_then(|r| s.resources.scenes.get(&r.key()));
        let principal =
            scene.and_then(|scene| s.resources.devices.get(&scene.principal_device.key()));
        let caption = principal
            .map(|device| {
                format!(
                    "{}: {} · v{} · {}",
                    self.tr("绑定机器人", "Bound robot"),
                    device.meta.name,
                    device.meta.reference.version,
                    match device.contract.base_mode {
                        BaseMode::Fixed => self.tr("固定基座", "Fixed base"),
                        BaseMode::Floating => self.tr("自由基座", "Floating base"),
                    }
                )
            })
            .unwrap_or_else(|| {
                self.tr(
                    "请选择场景；每个任务只绑定该场景的一个主机器人。",
                    "Choose a scene; each task binds its single principal robot.",
                )
                .into()
            });
        self.root
            .label(cx, ids!(robotics_principal_robot))
            .set_text(cx, &caption);
        let transfer = EDITOR_TRANSFER.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|transfer| transfer.lab == self.lab)
            {
                slot.take()
            } else {
                None
            }
        });
        if let Some(transfer) = transfer {
            self.remember();
            self.section = transfer.section;
            self.selections = transfer.selections;
            self.return_route = transfer.return_route;
            self.return_section = transfer.local_return;
            self.pending_selection = None;
            self.build(cx, s);
            if self.return_route.is_some() {
                self.inspect(cx, s);
            }
        }
        if self.lab == Lab::Training {
            let eff = if self.section == Section::Capture {
                Some(self.real_capture_ui.env_mode == crate::closed_loop::EnvironmentMode::Sim)
            } else {
                None
            };
            dorobot_studio_core::real_teleop::set_capture_effective_sim_mode(eff);
        }
        let (sub_plugin_id, sub_leaf_zh, sub_leaf_en, sub_idx, sub_item) = match self.lab {
            Lab::Scene => {
                if self.scene_editor_ui.list_mode {
                    ("robotics_scene_lab", "场景资产库", "Scene Library", 0u8, None)
                } else {
                    let item = self
                        .selected(Kind::Scene)
                        .and_then(|r| s.resources.scenes.get(&r.key()))
                        .map(|sc| sc.meta.name.clone());
                    ("robotics_scene_lab", "三维场景工作台", "3D Scene Workbench", 0u8, item)
                }
            }
            Lab::Training => (
                "robotics_training_lab",
                self.section.title(false),
                self.section.title(true),
                if self.section == Section::Rl { 1u8 } else { 0u8 },
                None,
            ),
            Lab::Assembly => {
                if self.assembly_visual.legacy_advanced_mode {
                    ("robotics_assembly_lab", "底层构件台账", "Component Ledger", 1u8, None)
                } else if matches!(
                    self.assembly_visual.project_view_mode,
                    assembly::AssemblyViewMode::ProjectWorkspace { .. }
                ) {
                    let item = self
                        .assembly_visual
                        .editing_project_ref()
                        .and_then(|r| s.resources.assembly_projects.get(&r.key()))
                        .map(|p| p.meta.name.clone());
                    ("robotics_assembly_lab", "全身装配工作台", "Assembly Workspace", 0u8, item)
                } else {
                    ("robotics_assembly_lab", "装配项目库", "Assembly Projects", 0u8, None)
                }
            }
        };
        crate::publish_host_sub_nav(crate::HostSubNavSnapshot {
            plugin_id: sub_plugin_id,
            leaf_zh: sub_leaf_zh.into(),
            leaf_en: sub_leaf_en.into(),
            active_sub_idx: sub_idx,
            active_item_label: sub_item,
        });
        if self.confirmation.is_some() {
            if !self.root.modal(cx, ids!(robotics_confirm)).is_open() {
                if let Some((_, source)) = self.confirmation.take() {
                    source.set_key_focus(cx);
                }
                self.confirmation_focus = false;
            } else if self.confirmation_focus {
                let cancel = self.root.widget(cx, ids!(robotics_confirm_cancel));
                let content = self.root.widget(cx, ids!(robotics_confirm.content));
                if !cancel.area().is_empty() && cx.key_focus() == content.area() {
                    cancel.set_key_focus(cx);
                    self.confirmation_focus = false;
                }
            }
        }
        let pending = self
            .pending_selection
            .as_ref()
            .filter(|(kind, reference, draft)| {
                *kind == self.section.resource()
                    && *draft == self.parameters()
                    && kind.records(s).iter().any(|m| m.reference == *reference)
            })
            .map(|(kind, reference, _)| (*kind, reference.clone()));
        if let Some((kind, reference)) = pending {
            self.select(kind, reference, s);
            self.pending_selection = None;
            self.inspect(cx, s);
        }
        let root_w = self.root.area().clipped_rect(cx).size.x;
        let width = if self.is_full_width_form_section() {
            -1.0
        } else if self.section == Section::Capture {
            if root_w >= 1360.0 {
                420.0
            } else if root_w >= 1120.0 {
                380.0
            } else {
                344.0
            }
        } else if root_w >= 1360.0 {
            380.0
        } else if root_w >= 1120.0 {
            356.0
        } else {
            336.0
        };
        if self.inspector_width != Some(width) {
            let mut inspector = self.root.widget(cx, ids!(robotics_inspector));
            if !inspector.is_empty() {
                if width < 0.0 {
                    script_apply_eval!(cx, inspector, { width: mod.turtle.Fill });
                } else {
                    script_apply_eval!(cx, inspector, { width: #(width) });
                }
                self.inspector_width = Some(width);
            }
        }
        if !self.built {
            self.build(cx, s);
        }
        self.apply_toolbar(cx, self.root.area().clipped_rect(cx).size.x);
        self.apply_layout(cx);
        self.update_pickers(cx, s);
        self.resource_rows(cx, s);
        self.sync_details(cx, s);
        self.sync_task_conditions(cx, s);
        self.sync_model_controls(cx, s);
        self.sync_training_controls(cx, s);
        self.refresh_rl_source(s);
        self.sync_rl_training_controls(cx);
        self.sync_training_workflow(cx, s);
        self.sync_tools(cx, s);
        let orch_snap = self.runtime.orch_snapshot();
        let cl_snap = self.runtime.closed_loop_snapshot();
        let dsim_live = self.is_dsim_live(s, Some(&orch_snap));
        self.dsim_live_cached = dsim_live;
        let principal_empty = self
            .root
            .label(cx, ids!(robotics_principal_robot))
            .text()
            .trim()
            .is_empty();
        let principal_lbl = self.root.widget(cx, ids!(robotics_principal_robot));
        if !principal_lbl.is_empty() {
            principal_lbl.set_visible(
                cx,
                !dsim_live
                    && !principal_empty
                    && self.lab != Lab::Scene
                    && !self.is_master_list_mode()
                    && !self.is_full_width_form_section(),
            );
        }
        let estopped = orch_snap.arp_state == dorobot_studio_core::arp_backend::ArpState::Estopped
            || orch_snap.dsim_phase == "estopped";
        if self.prev_estopped && !estopped && self.pending_rearm_wait.is_none() {
            self.clear_feedback(cx);
        }
        self.poll_pending_rearm_wait(estopped);
        if self.arp_rollout_supervisor.active {
            if let Err(reason) = self.arp_rollout_supervisor.check_tick(estopped, true, false) {
                self.notice = reason;
                self.notice_error = true;
            }
        }
        self.prev_estopped = estopped;
        let active_ctrl = self.active_control_reason(Some(s), Some(context.backend));
        let estop_btn_w = self.root.widget(cx, ids!(robotics_global_estop));
        estop_btn_w.set_visible(cx, active_ctrl.is_some());
        estop_btn_w
            .as_button()
            .set_text(cx, self.tr("■ 急停", "■ E-STOP"));
        self.root
            .button(cx, ids!(real_estop_btn))
            .set_text(cx, self.tr("■ 急停", "■ E-STOP"));
        let has_hw_or_dsim = orch_snap.dsim_connected
            || orch_snap.sim_loopback_active
            || orch_snap.arp_state == dorobot_studio_core::arp_backend::ArpState::Estopped
            || self.runtime.with_real_capture(|rc| {
                let f = rc.facts(Instant::now());
                f.connected.is_some() || rc.has_pending_or_unconfirmed_stop()
            });
        let needs_rearm = estopped && (has_hw_or_dsim || dorobot_studio_core::whole_body::is_host_estop_latched());
        let rc_stop_pending_or_unconfirmed = self
            .runtime
            .with_real_capture(|rc| rc.has_pending_or_unconfirmed_stop());
        let rearm_confirmed = orch_snap.stop_confirmed && !rc_stop_pending_or_unconfirmed;
        let light = style::theme_key(cx, &self.root).0;
        let estop_badge = self.root.widget(cx, ids!(robotics_estop_badge));
        if !estop_badge.is_empty() {
            let show_badge = estopped || needs_rearm;
            estop_badge.set_visible(cx, show_badge);
            if show_badge {
                style::set_chip_tone(
                    cx,
                    &estop_badge,
                    self.tr("⏸ 已急停 · 现场数据已保留", "⏸ E-STOP · Data Preserved"),
                    light,
                    2,
                );
            }
        }
        let rearm_ref = self.root.widget(cx, ids!(robotics_global_rearm));
        rearm_ref.set_visible(cx, needs_rearm);
        rearm_ref
            .as_button()
            .set_text(cx, self.tr("恢复待命", "Resume"));
        style::set_button_enabled(cx, &rearm_ref, needs_rearm && rearm_confirmed);
        let hide_toolbar_left = self.lab == Lab::Scene
            || self.is_master_list_mode()
            || self.is_full_width_form_section();
        let toolbar_left = self.root.widget(cx, ids!(robotics_toolbar_left));
        if !toolbar_left.is_empty() {
            toolbar_left.set_visible(cx, !hide_toolbar_left);
        }
        let toolbar = self.root.widget(cx, ids!(robotics_toolbar));
        if !toolbar.is_empty() {
            toolbar.set_visible(cx, !hide_toolbar_left || active_ctrl.is_some() || estopped || needs_rearm);
        }
        let root_h = self.root.area().clipped_rect(cx).size.y;
        let compact_h = root_h > 0.0 && root_h < 700.0;
        self.root
            .widget(cx, ids!(robotics_section_heading))
            .set_visible(cx, !compact_h);
        let hide_training_footer = self.lab == Lab::Training
            && self.section != Section::Rl
            && !(matches!(self.section, Section::Capture | Section::Train) && self.legacy_form_open);
        let hide_scene_footer = self.lab == Lab::Scene && self.scene_editor_ui.list_mode;
        let collapse_legacy = matches!(
            self.section,
            Section::Capture | Section::Data | Section::Train
        ) || (self.section == Section::Orchestration && self.selected(Kind::Task).is_none());
        let footer_toggle = self.root.widget(cx, ids!(robotics_legacy_footer_toggle));
        let show_footer_toggle =
            self.lab != Lab::Training && !hide_scene_footer && !collapse_legacy && compact_h;
        footer_toggle.set_visible(cx, show_footer_toggle);
        let footer_visible = if hide_training_footer || hide_scene_footer {
            false
        } else if collapse_legacy {
            self.legacy_form_open
        } else if compact_h {
            self.legacy_footer_open
        } else {
            true
        };
        if show_footer_toggle {
            let arrow = if self.legacy_footer_open { "▾" } else { "▸" };
            footer_toggle.as_button().set_text(
                cx,
                &format!(
                    "{arrow} {}",
                    self.tr("旧版资源作业", "Legacy Resource Workflow")
                ),
            );
        }
        self.root
            .widget(cx, ids!(robotics_legacy_footer))
            .set_visible(cx, footer_visible);
        self.sync_primary_footer_layout(cx);
        let show_legacy_job_controls = self.section != Section::Scene && !self.active_ids.is_empty();
        for id in [
            ids!(robotics_active),
            ids!(robotics_active_status),
            ids!(robotics_stop),
        ] {
            let w = self.root.widget(cx, id);
            if !w.is_empty() {
                w.set_visible(cx, show_legacy_job_controls);
            }
        }
        let load_btn = self.root.button(cx, ids!(robotics_load_scene));
        load_btn.set_enabled(cx, !dsim_live && self.job_reason(s, JobOperation::LoadScene).is_none());
        load_btn.set_visible(cx, !dsim_live || self.selected(Kind::Scene).is_some());
        if self.lab == Lab::Training
            && dorobot_studio_core::real_teleop::take_open_training_local_act_request()
        {
            self.sim_vr_ui.train_mode = crate::workspace::sim_vr::TrainExecutionMode::LocalNexusAct;
            self.sim_vr_ui.train_remote_mode = false;
            self.switch(cx, s, Section::Train);
            if let Some(ds) = context
                .backend
                .nexus()
                .map(|n| n.settings.dataset.clone())
                .filter(|d| !d.trim().is_empty())
            {
                if let Some(inp) = &self.sim_vr_ui.nexus_train_dataset_input {
                    inp.set_text(cx, &ds);
                }
            }
        }
        let show_nexus_stage = (self.section == Section::Capture
            && self.capture_env_mode() == crate::closed_loop::EnvironmentMode::Sim
            && orch_snap.engine == crate::unified_orchestration::ExecutionEngineKind::NexusSim)
            || (self.section == Section::Models && self.exec_target_index == 3);
        let nexus_stage = self.root.widget(cx, ids!(nexus_stage_view));
        if !nexus_stage.is_empty() {
            nexus_stage.set_visible(cx, show_nexus_stage);
            if show_nexus_stage {
                self.root
                    .widget(cx, ids!(robotics_overview))
                    .set_visible(cx, false);
                if let Some(nexus_state) = context.backend.nexus() {
                    if nexus_state.busy
                        && nexus_state.kind
                            == Some(dorobot_studio_core::api::nexus::NexusKind::Rollout)
                    {
                        self.nexus_rollout_replaying = false;
                        self.nexus_rollout_video = None;
                        self.nexus_rollout_playback_start = None;
                        self.nexus_rollout_playback_frame = 0;
                    }
                    let has_video = self.nexus_rollout_video.is_some();
                    self.nexus_view
                        .sync(cx, &nexus_stage, nexus_state, has_video);
                    if let Some(start) = self.nexus_rollout_playback_start {
                        let frame = (start.elapsed().as_secs_f64() * 20.) as u64;
                        if frame >= nexus_state.snapshot.frames {
                            self.nexus_rollout_playback_start = None;
                            self.nexus_rollout_replaying = false;
                        } else if frame != self.nexus_rollout_playback_frame {
                            let camera = dorobot_studio_core::widgets::video_player::VideoPlayerWidgetRefExt::video_player(&nexus_stage, cx, ids!(camera));
                            camera.set_frame_info(cx, frame, nexus_state.snapshot.frames);
                            camera.show_frame_at_time(cx, frame as f64 / 20.);
                            self.nexus_rollout_playback_frame = frame;
                        }
                    }
                }
            } else if !matches!(self.section, Section::Scene | Section::Data) {
                self.root
                    .widget(cx, ids!(robotics_overview))
                    .set_visible(cx, true);
            }
        }
        self.assembly_sync(cx, s);
        self.pump_assembly_activation_queue(cx, s);
        self.sync_sim_vr_panel(cx, context.backend);
        self.sync_task_ui(cx, s);
        self.sync_global_settings_modal(cx);
        self.sync_model_registry_ui(cx, s);
        self.sync_curation_ui(cx, s);
        self.sync_scene_editor_ui(cx, s);
        self.sync_help_popover(cx);
        self.sync_field_groups(cx, s);
        self.sync_business_panel(cx, s);
        self.sync_scene_tree(cx);
        self.sync_episodes(cx, s);
        self.sync_active_with_unified(
            cx,
            s,
            Some(&orch_snap),
            Some(&cl_snap),
        );
        self.sync_submission_feedback(cx, s);
        self.sync_frames(cx, s, Some(&orch_snap));
        let cap_txt = self.root.label(cx, ids!(robotics_frame_caption)).text();
        let dock_line = cap_txt.replace('\n', " · ");
        self.root
            .label(cx, ids!(robotics_dock_status))
            .set_text(cx, &dock_line);
        self.update_primary(cx, s);
        let primary_uid = self.root.widget(cx, ids!(robotics_primary)).widget_uid();
        let primary_command = self
            .actions
            .iter()
            .find(|a| a.widget.widget_uid() == primary_uid)
            .map(|a| format!("{:?}", a.command));
        let mut reasons = Vec::new();
        for action in &self.actions {
            if action.widget.widget_uid() != primary_uid {
                let duplicate = primary_command
                    .as_ref()
                    .is_some_and(|command| *command == format!("{:?}", action.command));
                if duplicate {
                    action.widget.set_visible(cx, false);
                    continue;
                }
                if !matches!(
                    action.command,
                    Command::PrepareFixedExample
                        | Command::PrepareTaskInitialState
                        | Command::SetExecutionHorizon(_)
                ) {
                    action.widget.set_visible(cx, true);
                }
            }
            if matches!(action.command, Command::SetExecutionHorizon(_))
                && self.native_rl_task_selected(s)
            {
                continue;
            }
            if matches!(action.command, Command::PrepareTaskInitialState) {
                let visible = self.task_initial_state_visible(s);
                action.widget.set_visible(cx, visible);
                if !visible {
                    continue;
                }
            }
            if matches!(action.command, Command::PrepareFixedExample) {
                let visible = self.fixed_example_visible(s);
                action.widget.set_visible(cx, visible);
                if !visible {
                    continue;
                }
            }
            let reason = self.command_reason(s, &action.command);
            action.widget.as_button().set_enabled(cx, reason.is_none());
            if let Some(reason) = reason {
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
        }
        if self
            .root
            .menu_layer(cx, ids!(robotics_actions_menu))
            .is_open()
        {
            self.root
                .menu_layer(cx, ids!(robotics_actions_menu))
                .update_rows(cx, live_id!(robotics_module_menu), self.menu_rows(s));
        }
        let primary_reason = self
            .actions
            .iter()
            .find(|action| action.widget.widget_uid() == primary_uid)
            .and_then(|action| self.command_reason(s, &action.command));
        self.root
            .label(cx, ids!(robotics_action_reasons))
            .set_text(cx, &format!("{}\n{}", self.notice, reasons.join("\n")));
        let raw_message = if !self.notice.is_empty() {
            self.notice.clone()
        } else if let Some(reason) = primary_reason {
            reason
        } else {
            s.status.lines().next().unwrap_or_default().to_owned()
        };
        let message = localize_backend_notice(
            &raw_message,
            self.en,
            dsim_live,
            matches!(
                self.section,
                Section::Capture | Section::Train | Section::Orchestration
            ) && self.selected(Kind::Task).is_none()
                && self.notice.is_empty(),
        );
        self.root
            .label(cx, ids!(robotics_notice))
            .set_text(cx, &message);
        self.root
            .widget(cx, ids!(robotics_notice))
            .set_visible(cx, !message.is_empty());
        self.apply_legacy_form_visibility(cx);
        let root = self.root.clone();
        let previous_theme = self.theme;
        style::theme(cx, &root, &mut self.theme, &[], &[]);
        if self.theme != previous_theme {
            self.restore_control_selection(cx);
            self.toolbar_narrow = None;
            self.apply_toolbar(cx, self.root.area().clipped_rect(cx).size.x);
        }
        style::notice(cx, &root, ids!(robotics_notice), self.notice_error);
        if !self.notice_error && !self.notice.is_empty() && self.last_toast != self.notice {
            self.last_toast = self.notice.clone();
            self.toast_until = Some(Instant::now() + Duration::from_secs(5));
            self.root
                .tooltip(cx, ids!(robotics_toast))
                .set_text(cx, &self.notice);
        }
        if self.toast_until.is_some_and(|until| Instant::now() < until) {
            let rect = self
                .root
                .widget(cx, ids!(robotics_viewport))
                .area()
                .clipped_rect(cx);
            if rect.size.x > 0. && rect.size.y > 0. {
                self.root.tooltip(cx, ids!(robotics_toast)).show_anchored(
                    cx,
                    tooltip::TooltipAnchor {
                        rect: Rect {
                            pos: rect.pos + dvec2(rect.size.x * 0.5, 10.),
                            size: dvec2(1., 1.),
                        },
                        side: tooltip::TooltipPosition::Bottom,
                        gap: 8.,
                        natural_width: Some(400.),
                    },
                );
            }
        } else {
            self.root.tooltip(cx, ids!(robotics_toast)).hide(cx);
            self.toast_until = None;
        }
    }
    fn handle_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
    ) -> bool {
        let page_uid = self.root.widget_uid();
        let page_actions: Vec<_> = actions
            .filter_widget_actions(page_uid)
            .filter_map(|a| {
                let act = a.cast::<style::RoboticsPageAction>();
                (!matches!(act, style::RoboticsPageAction::None)).then_some(act)
            })
            .collect();
        let page_action = page_actions.last().cloned();
        // Global E-STOP hotkey & top-bar danger button MUST bypass open modals and menus.
        let estop_hit = page_actions
            .iter()
            .any(|a| matches!(a, style::RoboticsPageAction::GlobalEstop))
            || self
                .root
                .button(cx, ids!(robotics_global_estop))
                .pressed(actions)
            || self
                .root
                .button(cx, ids!(robotics_global_estop))
                .clicked(actions)
            || self
                .root
                .button(cx, ids!(real_estop_btn))
                .pressed(actions)
            || self
                .root
                .button(cx, ids!(real_estop_btn))
                .clicked(actions);
        if estop_hit {
            let s_opt = backend.robotics().cloned();
            self.trigger_plugin_estop(cx, backend, s_opt.as_ref());
            self.notice = self
                .tr("已触发急停 E-STOP：控制输出已请求中止。", "E-STOP triggered: control outputs halted.")
                .into();
            self.notice_error = true;
            return true;
        }
        if let Some(style::RoboticsPageAction::ConfirmRecoverPrompt(prompt)) = page_action.clone()
        {
            let drawn = self
                .root
                .widget(cx, ids!(real_recover_hint))
                .borrow::<crate::real_teleop_ui::recover_hint::RecoverHint>()
                .and_then(|h| h.drawn_prompt());
            match self.runtime.with_real_capture(|rc| {
                rc.confirm_recover_prompt(&prompt, drawn.as_deref(), Instant::now())
            }) {
                Ok(_) => {
                    self.notice = self
                        .tr(
                            "已发送恢复确认急停，等待机器人确认",
                            "Recovery confirmation stop sent",
                        )
                        .into();
                    self.notice_error = false;
                }
                Err(err) => {
                    self.notice = err;
                    self.notice_error = true;
                }
            }
            return true;
        }
        let Some(s) = backend.robotics().cloned() else {
            return false;
        };
        if self.is_any_estop_latched() {
            let before = self.task_ui.pending_backend_intents.len();
            self.task_ui.pending_backend_intents.retain(|intent| {
                !matches!(
                    intent,
                    Intent::Robotics(RoboticsIntent::SubmitJob(req))
                        if matches!(
                            req.operation,
                            JobOperation::TestAgent
                                | JobOperation::InvokeSkill
                                | JobOperation::RunOrchestration
                                | JobOperation::RunModel
                                | JobOperation::TestModel
                                | JobOperation::Collect
                        )
                )
            });
            if self.task_ui.pending_backend_intents.len() < before {
                self.assembly_visual.invalidate_activation();
                let msg: String = self
                    .tr(
                        "急停已锁存 (E_ESTOP_LATCHED)：已拦截待下发运动任务，请先完成复位确认。",
                        "E-STOP latched (E_ESTOP_LATCHED): blocked queued motion job; confirm rearm first.",
                    )
                    .into();
                self.assembly_visual.ws_banner_msg = msg.clone();
                self.assembly_visual.ws_banner_error = true;
                self.notice = msg;
                self.notice_error = true;
            }
        }
        let flushed_task_intents = self.flush_pending_task_intents(backend);
        if !self.pending_nexus_intents.is_empty() {
            for n_intent in self.pending_nexus_intents.drain(..) {
                backend.dispatch(dorobot_studio_core::api::Intent::Nexus(n_intent));
            }
        }
        if !self.pending_backend_intents.is_empty() {
            for b_intent in self.pending_backend_intents.drain(..) {
                backend.dispatch(b_intent);
            }
        }
        let drain_task_intents =
            matches!(page_action, Some(style::RoboticsPageAction::DrainTaskIntents));
        // Astra P1-03: always clear pending confirm/leave targets when modal is dismissed via Esc or backdrop.
        if self.root.modal(cx, ids!(robotics_confirm)).dismissed(actions) {
            self.root
                .widget(cx, ids!(robotics_confirm_accept))
                .set_visible(cx, true);
            self.root
                .button(cx, ids!(robotics_confirm_cancel))
                .set_text(cx, self.tr("取消", "Cancel"));
            self.root
                .button(cx, ids!(robotics_confirm_accept))
                .set_text(cx, self.tr("确认", "Confirm"));
            self.task_ui.pending_delete = None;
            self.pending_resource_delete = None;
            if self.sim_vr_ui.pending_decommission.take().is_some() {
                self.reset_decommission_purge_toggle(cx);
            }
            self.pending_leave_section = None;
            self.pending_leave_assembly_list = false;
            self.pending_leave_assembly_tab = None;
            self.pending_stop_confirmed_leave = None;
            if let Some((_, source)) = self.confirmation.take() {
                source.set_key_focus(cx);
            }
        }
        if self.root.modal(cx, ids!(robotics_confirm)).is_open() {
            if self
                .root
                .button(cx, ids!(robotics_confirm_cancel))
                .clicked(actions)
            {
                self.root.modal(cx, ids!(robotics_confirm)).close(cx);
                self.root
                    .widget(cx, ids!(robotics_confirm_accept))
                    .set_visible(cx, true);
                self.root
                    .button(cx, ids!(robotics_confirm_cancel))
                    .set_text(cx, self.tr("取消", "Cancel"));
                self.root
                    .button(cx, ids!(robotics_confirm_accept))
                    .set_text(cx, self.tr("确认", "Confirm"));
                self.task_ui.pending_delete = None;
                self.pending_resource_delete = None;
                if self.sim_vr_ui.pending_decommission.take().is_some() {
                    self.reset_decommission_purge_toggle(cx);
                }
                self.pending_leave_section = None;
                self.pending_leave_assembly_list = false;
                self.pending_leave_assembly_tab = None;
                self.pending_stop_confirmed_leave = None;
                if let Some((_, source)) = self.confirmation.take() {
                    source.set_key_focus(cx);
                }
                return true;
            }
            if self
                .root
                .button(cx, ids!(robotics_confirm_accept))
                .clicked(actions)
            {
                self.root.modal(cx, ids!(robotics_confirm)).close(cx);
                self.root
                    .widget(cx, ids!(robotics_confirm_accept))
                    .set_visible(cx, true);
                self.root
                    .button(cx, ids!(robotics_confirm_cancel))
                    .set_text(cx, self.tr("取消", "Cancel"));
                self.root
                    .button(cx, ids!(robotics_confirm_accept))
                    .set_text(cx, self.tr("确认", "Confirm"));
                let leave_action = if let Some(tab) = self.pending_leave_assembly_tab.take() {
                    self.pending_leave_assembly_list = false;
                    self.pending_leave_section = None;
                    Some(PendingLeaveAction::AssemblyTab(tab))
                } else if self.pending_leave_assembly_list {
                    self.pending_leave_assembly_list = false;
                    self.pending_leave_section = None;
                    Some(PendingLeaveAction::AssemblyList)
                } else {
                    self.pending_leave_section
                        .take()
                        .map(PendingLeaveAction::Section)
                };
                if let Some(action) = leave_action {
                    self.stop_active_control_for_leave(cx, backend);
                    if self
                        .active_control_reason(backend.robotics(), Some(backend))
                        .is_none()
                    {
                        self.pending_stop_confirmed_leave = None;
                        self.execute_pending_leave_action(cx, &s, action);
                    } else {
                        self.pending_stop_confirmed_leave = Some((action, Instant::now()));
                        self.notice = self
                            .tr(
                                "已发送停机指令，等待停机确认后自动离开...",
                                "Stop requested; waiting for stop confirmation before leaving...",
                            )
                            .into();
                        self.notice_error = false;
                    }
                    return true;
                }
                if let Some(pending) = self.task_ui.pending_delete.take() {
                    self.execute_pending_task_delete(cx, backend, pending);
                    return true;
                }
                if let Some(pending_res) = self.pending_resource_delete.take() {
                    self.execute_pending_resource_delete(cx, backend, pending_res);
                    return true;
                }
                if let Some((data_root, node_id, cancel_confirmed, purge_work_history)) =
                    self.sim_vr_ui.pending_decommission.take()
                {
                    self.reset_decommission_purge_toggle(cx);
                    self.runtime.dispatch_closed_loop(
                        crate::closed_loop::ClosedLoopIntent::DecommissionComputeNode {
                            data_root,
                            node_id,
                            cancel_confirmed,
                            purge_work_history,
                        },
                    );
                    self.root.redraw(cx);
                    return true;
                }
                if let Some((command, source)) = self.confirmation.take() {
                    if let Err(error) = self.run_command(cx, backend, command) {
                        self.notice = error;
                        self.notice_error = true;
                    }
                    source.set_key_focus(cx);
                }
                return true;
            }
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_global_rearm))
            .clicked(actions)
        {
            self.request_host_rearm(cx);
            return true;
        }
        if matches!(page_action, Some(style::RoboticsPageAction::ToggleHelp))
            || self.root.button(cx, ids!(robotics_help_btn)).clicked(actions)
        {
            let topic = crate::help_cards::default_topic_for_section_key(self.section_key());
            self.open_help_topic(cx, topic);
            return true;
        }
        if self.root.button(cx, ids!(robotics_help_estop)).clicked(actions) {
            self.open_help_topic(cx, crate::help_cards::HelpTopic::EstopAndRearm);
            return true;
        }
        if self.root.button(cx, ids!(robotics_help_close)).clicked(actions) {
            self.help_open = false;
            self.param_help_override = None;
            self.sync_help_popover(cx);
            self.root.redraw(cx);
            return true;
        }
        if self.handle_global_settings_actions(cx, actions) {
            return true;
        }
        if self.root.button(cx, ids!(robotics_btn_copy_id)).clicked(actions) {
            if let Some(id) = self.active_or_minted_stable_id("") {
                cx.copy_to_clipboard(&id);
                self.notice = format!(
                    "{}: {id}",
                    self.tr("已复制唯一 ID", "Copied ID")
                );
                self.notice_error = false;
                self.root.redraw(cx);
            }
            return true;
        }
        if self.root.button(cx, ids!(task_btn_pick_scene)).clicked(actions) {
            self.scene_picker_open = true;
            self.scene_picker_modal_opened = false;
            self.sync_scene_picker_modal(cx, &s);
            self.root.redraw(cx);
            return true;
        }
        if self.root.button(cx, ids!(cloud_subform_close)).clicked(actions)
            || self.root.modal(cx, ids!(cloud_subform_modal)).dismissed(actions)
        {
            self.close_cloud_subform_modal(cx);
            cx.set_key_focus(Area::Empty);
            self.root.redraw(cx);
            return true;
        }
        if self.root.button(cx, ids!(scene_picker_close)).clicked(actions)
            || self.root.modal(cx, ids!(scene_picker_modal)).dismissed(actions)
        {
            self.scene_picker_open = false;
            self.scene_picker_modal_opened = false;
            self.sync_scene_picker_modal(cx, &s);
            cx.set_key_focus(Area::Empty);
            self.root.redraw(cx);
            return true;
        }
        if let Some(q) = self
            .root
            .text_input(cx, ids!(scene_picker_search))
            .changed(actions)
        {
            self.scene_picker_search = q;
            self.sync_scene_picker_modal(cx, &s);
            return true;
        }
        if let Some((_, scene_ref)) = self
            .scene_picker_rows
            .iter()
            .find(|(btn, _)| btn.as_button().clicked(actions))
            .cloned()
        {
            self.selections.insert(Kind::Scene, scene_ref);
            self.scene_picker_open = false;
            self.scene_picker_modal_opened = false;
            self.sync_scene_picker_modal(cx, &s);
            cx.set_key_focus(Area::Empty);
            self.update_pickers(cx, &s);
            self.root.redraw(cx);
            return true;
        }
        if let Some((_, key)) = self
            .cond_help_btns
            .iter()
            .find(|(btn, _)| btn.as_button().clicked(actions))
            .cloned()
        {
            if let Some((title, body)) = crate::help_cards::condition_param_help(&key, self.en) {
                self.help_open = true;
                self.param_help_override = Some((title.to_string(), body.to_string()));
                self.sync_help_popover(cx);
                self.root.redraw(cx);
                return true;
            }
        }
        for (i, &tab_path) in [
            ids!(robotics_help_tab_0),
            ids!(robotics_help_tab_1),
            ids!(robotics_help_tab_2),
            ids!(robotics_help_tab_3),
            ids!(robotics_help_tab_4),
            ids!(robotics_help_tab_5),
            ids!(robotics_help_tab_6),
        ]
        .iter()
        .enumerate()
        {
            if self.root.button(cx, tab_path).clicked(actions) {
                self.help_open = true;
                self.param_help_override = None;
                self.help_topic = crate::help_cards::ALL_HELP_TOPICS[i];
                self.sync_help_popover(cx);
                self.root.redraw(cx);
                return true;
            }
        }
        if let Some(ref act) = page_action {
            match act {
                style::RoboticsPageAction::SceneEditorKey(sk) => {
                    if self.handle_scene_editor_key(cx, sk.clone()) {
                        return true;
                    }
                }
                style::RoboticsPageAction::SceneEditorPointer {
                    kind,
                    abs,
                    secondary,
                    shift,
                } => {
                    if self.handle_scene_editor_pointer(cx, *kind, *abs, *secondary, *shift) {
                        return true;
                    }
                }
                _ => {
                    if self.handle_curation_page_action(cx, act.clone()) {
                        return true;
                    }
                }
            }
        }
        if self.handle_scene_editor_actions(cx, actions, backend, &s) {
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_legacy_footer_toggle))
            .clicked(actions)
        {
            self.legacy_footer_open = !self.legacy_footer_open;
            let arrow = if self.legacy_footer_open { "▾" } else { "▸" };
            self.root
                .button(cx, ids!(robotics_legacy_footer_toggle))
                .set_text(
                    cx,
                    &format!(
                        "{arrow} {}",
                        self.tr("旧版资源作业", "Legacy Resource Workflow")
                    ),
                );
            self.root
                .widget(cx, ids!(robotics_legacy_footer))
                .set_visible(cx, self.legacy_footer_open);
            self.root.redraw(cx);
            return true;
        }
        if self
            .legacy_form_toggle
            .as_ref()
            .is_some_and(|w| w.as_button().clicked(actions))
        {
            self.legacy_form_open = !self.legacy_form_open;
            self.apply_legacy_form_visibility(cx);
            self.root.redraw(cx);
            return true;
        }
        if self.section == Section::Capture {
            if let Some(act) = page_action {
                if self.real_capture_ui.env_mode
                    == crate::closed_loop::EnvironmentMode::Real
                    && self.real_capture_ui.driver_mode
                        == crate::real_teleop_ui::real_capture_panel::RealCaptureDriverMode::SerialDirectLeRobot
                {
                    match act {
                        style::RoboticsPageAction::CapturePrimarySpace => {
                            if self.real_capture_ui.last_serial_recording {
                                self.pending_backend_intents.push(Intent::RecordStop);
                            } else if self.real_capture_ui.last_serial_calibrated {
                                self.pending_backend_intents.push(Intent::RecordStart);
                            }
                            return true;
                        }
                        style::RoboticsPageAction::CaptureAcceptNext => {
                            self.pending_backend_intents.push(Intent::SaveEpisode);
                            return true;
                        }
                        _ => {}
                    }
                }
                let snap = self.runtime.orch_snapshot();
                if self.real_capture_ui.env_mode
                    == crate::closed_loop::EnvironmentMode::Sim
                    && snap.engine
                        == crate::unified_orchestration::ExecutionEngineKind::NexusSim
                {
                    if let Some(nx) = backend.nexus() {
                        match act {
                            style::RoboticsPageAction::CapturePrimarySpace => {
                                if nx.allows(&dorobot_studio_core::api::nexus::NexusIntent::Finish) {
                                    self.pending_nexus_intents.push(
                                        dorobot_studio_core::api::nexus::NexusIntent::Finish,
                                    );
                                    return true;
                                } else if nx
                                    .allows(&dorobot_studio_core::api::nexus::NexusIntent::Record)
                                {
                                    self.pending_nexus_intents.push(
                                        dorobot_studio_core::api::nexus::NexusIntent::Record,
                                    );
                                    return true;
                                }
                            }
                            style::RoboticsPageAction::CaptureAcceptNext => {
                                if nx.allows(&dorobot_studio_core::api::nexus::NexusIntent::Save) {
                                    self.pending_nexus_intents.push(
                                        dorobot_studio_core::api::nexus::NexusIntent::Save,
                                    );
                                    return true;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                {
                    use crate::unified_orchestration::{SimVrGesture, UnifiedOrchIntent};
                    use dorobot_studio_core::guided_session::GuidedState;
                    let estopped = snap.arp_state
                        == dorobot_studio_core::arp_backend::ArpState::Estopped
                        || snap.dsim_phase == "estopped";
                    match act {
                        style::RoboticsPageAction::CapturePrimarySpace if !estopped => {
                            let gesture = if snap.guided_state == GuidedState::Recording {
                                Some(SimVrGesture::StopEpisode)
                            } else if matches!(
                                snap.guided_state,
                                GuidedState::Idle | GuidedState::Uploaded
                            ) {
                                Some(SimVrGesture::StartEpisode)
                            } else {
                                None
                            };
                            if let Some(g) = gesture {
                                self.runtime
                                    .dispatch_orch(UnifiedOrchIntent::SimVrTriggerGesture(g));
                                return true;
                            }
                        }
                        style::RoboticsPageAction::CaptureMarkStep
                            if !estopped && snap.guided_state == GuidedState::Recording =>
                        {
                            self.runtime.dispatch_orch(
                                UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::MarkStep),
                            );
                            return true;
                        }
                        style::RoboticsPageAction::CaptureAcceptNext
                            if !estopped && snap.guided_state == GuidedState::ReviewReady =>
                        {
                            self.runtime.dispatch_orch(
                                UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::KeepAndSave),
                            );
                            return true;
                        }
                        _ => {}
                    }
                }
            }
        }
        if self
            .root
            .button(cx, ids!(robotics_assembly_cancel_btn))
            .clicked(actions)
        {
            if let Some(job) = self.business_job(&s).filter(|j| !j.phase.terminal()) {
                backend.dispatch(Intent::Robotics(RoboticsIntent::StopJob(job.id.clone())));
                self.notice = self
                    .tr(
                        "已向运行端发送取消请求，等待终态确认。",
                        "Cancellation sent to runtime; awaiting terminal confirmation.",
                    )
                    .into();
                self.notice_error = false;
            }
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_workflow_toggle))
            .clicked(actions)
        {
            self.workflow_panel_open = !self.workflow_panel_open;
            self.root
                .widget(cx, ids!(robotics_workflow_body))
                .set_visible(cx, self.workflow_panel_open);
            return true;
        }
        if let Some(index) = self
            .sequence_nodes
            .iter()
            .find(|(node, _)| node.as_button().clicked(actions))
            .map(|(_, index)| *index)
        {
            self.selected_step = index;
            self.sequence_node_signature.clear();
            self.sync_business_panel(cx, &s);
            self.root
                .view(cx, ids!(robotics_form_scroll))
                .set_scroll_pos(cx, dvec2(0., 0.));
            self.restore_control_selection(cx);
            return true;
        }
        if self.handle_local_task_editor_modal_actions(cx, actions, backend, &s) {
            return true;
        }
        if let Some(back_btn) = self.task_breadcrumb_back_btn.clone() {
            if back_btn.as_button().clicked(actions) {
                if let Some(reason) = self.active_control_reason(Some(&s), Some(backend)) {
                    self.open_leave_section_guard(cx, Some(Section::Task), false, &reason);
                    return true;
                }
                self.task_scoped_mode = false;
                self.task_ui.hub_mode = task_ui::TaskHubMode::TaskList;
                self.task_ui.hub_local_sig.clear();
                self.switch(cx, &s, Section::Task);
                return true;
            }
        }
        for (button, tab_idx) in self.training_top_tabs.clone() {
            if button.as_button().clicked(actions) {
                let target = if tab_idx == 1 {
                    Section::Rl
                } else {
                    Section::Task
                };
                if target != self.section {
                    if let Some(reason) = self.active_control_reason(Some(&s), Some(backend)) {
                        self.open_leave_section_guard(cx, Some(target), false, &reason);
                        return true;
                    }
                    self.task_scoped_mode = false;
                    if target == Section::Task {
                        self.task_ui.hub_mode = task_ui::TaskHubMode::TaskList;
                    }
                    self.switch(cx, &s, target);
                }
                return true;
            }
        }
        for (button, tab_idx) in &self.assembly_primary_tabs {
            if button.as_button().clicked(actions) {
                let tab = *tab_idx;
                if tab != self.assembly_primary_tab_index() {
                    if let Some(reason) = self.active_control_reason(Some(&s), Some(backend)) {
                        self.pending_leave_assembly_tab = Some(tab);
                        self.open_leave_section_guard(cx, None, false, &reason);
                        return true;
                    }
                    self.apply_assembly_primary_tab(cx, &s, tab);
                }
                return true;
            }
        }
        for (button, section) in &self.steps {
            if button.as_button().clicked(actions) {
                let section = *section;
                if section != self.section {
                    if let Some(reason) = self.active_control_reason(Some(&s), Some(backend)) {
                        self.open_leave_section_guard(cx, Some(section), false, &reason);
                        return true;
                    }
                }
                self.switch(cx, &s, section);
                return true;
            }
        }
        for index in 0..self.fold_widgets.len() {
            if self.fold_widgets[index].0.as_button().clicked(actions) {
                let state = self.folds.entry(self.section).or_default();
                state[index] = !state[index];
                self.fold_widgets[index].1.set_visible(cx, state[index]);
                let text = self.fold_widgets[index].0.text();
                self.fold_widgets[index].0.set_text(
                    cx,
                    &format!(
                        "{}{}",
                        if state[index] { "▾" } else { "▸" },
                        text.chars().skip(1).collect::<String>()
                    ),
                );
                self.restore_control_selection(cx);
                self.root.redraw(cx);
                return true;
            }
        }
        for (index, path) in [
            ids!(robotics_head_focus),
            ids!(robotics_left_focus),
            ids!(robotics_right_focus),
        ]
        .into_iter()
        .enumerate()
        {
            if self.root.button(cx, path).clicked(actions) && self.camera_channels[index] {
                let mode = self
                    .root
                    .drop_down(cx, ids!(robotics_layout))
                    .selected_item();
                if mode != 3 {
                    self.camera_return = mode;
                }
                self.root
                    .drop_down(cx, ids!(robotics_layout))
                    .set_selected_item(cx, 3);
                self.root
                    .drop_down(cx, ids!(robotics_single_camera))
                    .set_selected_item(cx, index + 1);
                self.apply_layout(cx);
                return true;
            }
        }
        if self
            .root
            .button(cx, ids!(robotics_camera_back))
            .clicked(actions)
        {
            let recorded = self.section == Section::Data && self.selected_episode.is_some();
            if recorded {
                self.selected_episode = None;
                self.data_generation = self.data_generation.wrapping_add(1);
                self.frame_key = None;
                self.cameras = None;
                self.camera_identity = None;
                self.clear_feedback(cx);
            }
            self.root
                .drop_down(cx, ids!(robotics_layout))
                .set_selected_item(
                    cx,
                    if recorded {
                        0
                    } else if self.camera_return == 4 {
                        4
                    } else {
                        self.camera_return.min(2)
                    },
                );
            self.apply_layout(cx);
            return true;
        }
        if self.handle_assembly_project_actions(cx, actions, backend, &s) {
            return true;
        }
        if self.assembly_handle_actions(cx, actions) {
            return true;
        }
        if self.handle_task_ui_actions(cx, actions, backend, &s) {
            return true;
        }
        if self.handle_model_registry_actions(cx, actions, backend, &s) {
            return true;
        }
        if self.handle_curation_actions(cx, actions, &s) {
            return true;
        }
        if self.handle_real_capture_actions(cx, actions) {
            for b_intent in self.pending_backend_intents.drain(..) {
                backend.dispatch(b_intent);
            }
            return true;
        }
        if self.handle_sim_vr_actions(cx, actions, backend) {
            for n_intent in self.pending_nexus_intents.drain(..) {
                backend.dispatch(dorobot_studio_core::api::Intent::Nexus(n_intent));
            }
            for b_intent in self.pending_backend_intents.drain(..) {
                backend.dispatch(b_intent);
            }
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_load_scene))
            .clicked(actions)
        {
            if let Err(error) = self.run_command(cx, backend, Command::Job(JobOperation::LoadScene))
            {
                self.notice = error;
                self.notice_error = true;
            }
            return true;
        }
        if let Some(index) = self
            .root
            .drop_down(cx, ids!(robotics_sections))
            .selected(actions)
        {
            if let Some(section) = self.sections().get(index).copied() {
                if section != self.section {
                    if let Some(reason) = self.active_control_reason(Some(&s), Some(backend)) {
                        self.open_leave_section_guard(cx, Some(section), false, &reason);
                        return true;
                    }
                }
                self.switch(cx, &s, section);
                return true;
            }
        }
        if self
            .root
            .button(cx, ids!(robotics_resources))
            .clicked(actions)
        {
            let drawer = self.root.widget(cx, ids!(robotics_drawer));
            drawer.set_visible(cx, !drawer.visible());
            self.root.redraw(cx);
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_language))
            .clicked(actions)
        {
            self.remember();
            self.en = !self.en;
            self.build(cx, &s);
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_appearance))
            .clicked(actions)
        {
            let root = self.root.clone();
            let light = !style::theme_key(cx, &root).0;
            style::apply_theme(cx, &root, light);
            self.theme = None;
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_refresh))
            .clicked(actions)
        {
            backend.dispatch(Intent::Robotics(RoboticsIntent::Refresh));
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_module_menu))
            .clicked(actions)
        {
            let source = self.root.widget(cx, ids!(robotics_module_menu));
            self.root.menu_layer(cx, ids!(robotics_actions_menu)).open(
                cx,
                live_id!(robotics_module_menu),
                self.menu_rows(&s),
                source.area().rect(cx),
                MenuPlace::Below,
            );
            return true;
        }
        if let Some(id) = menu::menu_actions(actions).find_map(|action| {
            if let MenuAction::Picked { owner, id } = action {
                (*owner == live_id!(robotics_module_menu)).then_some(*id)
            } else {
                None
            }
        }) {
            if let Some(command) =
                self.module_commands
                    .iter()
                    .enumerate()
                    .find_map(|(index, command)| {
                        (id == LiveId::from_str(&format!("robotics_module_command_{index}")))
                            .then_some(command.clone())
                    })
            {
                if let Some(reason) = self.command_reason(&s, &command) {
                    self.notice = reason;
                    return true;
                }
                if matches!(command, Command::Native("reset")) {
                    let source = self.root.widget(cx, ids!(robotics_module_menu));
                    self.root
                        .label(cx, ids!(robotics_confirm_message))
                        .set_text(
                            cx,
                            self.tr(
                                "复位将还原场景并卸载当前模型。继续执行？",
                                "Reset restores the scene and unloads the model. Continue?",
                            ),
                        );
                    self.confirmation = Some((command, source));
                    self.confirmation_focus = true;
                    self.root.modal(cx, ids!(robotics_confirm)).open(cx);
                } else if let Err(error) = self.run_command(cx, backend, command) {
                    self.notice = error;
                    self.notice_error = true;
                }
                return true;
            }
        }
        let viewport_uid = self.root.widget(cx, ids!(robotics_overview)).widget_uid();
        if let Some(cmd) = actions
            .filter_widget_actions(viewport_uid)
            .filter_map(|a| match a.cast::<crate::viewport::RoboticsViewportAction>() {
                crate::viewport::RoboticsViewportAction::DsimOrbit(cmd) => Some(cmd),
                crate::viewport::RoboticsViewportAction::None => None,
            })
            .last()
        {
            let _ = self
                .root
                .robotics_viewport(cx, ids!(robotics_overview))
                .take_pending_dsim_orbit();
            self.runtime.dispatch_orch(
                crate::unified_orchestration::UnifiedOrchIntent::SetDsimOrbit {
                    azimuth: cmd.azimuth,
                    elevation: cmd.elevation,
                    distance: cmd.distance,
                    lookat: cmd.lookat,
                    reset: cmd.reset,
                },
            );
            return true;
        }
        if self.root.button(cx, ids!(robotics_fit)).clicked(actions) {
            if self.section == Section::Scene && !self.scene_editor_ui.list_mode {
                self.focus_selected_in_viewport(cx);
                return true;
            }
            if self.section == Section::Data {
                if let Some(mut rv) = self
                    .root
                    .widget(cx, ids!(curation_robot_viewport))
                    .borrow_mut::<dorobot_studio_core::api::robotics::robot_assets::robot_view::RobotView>()
                {
                    if let Some((bmin, bmax)) = rv.robot().map(|r| r.bounds_world()) {
                        rv.focus_world_bounds(cx, [bmin.x, bmin.y, bmin.z], [bmax.x, bmax.y, bmax.z]);
                    }
                }
                return true;
            }
            self.root
                .robotics_viewport(cx, ids!(robotics_overview))
                .fit(cx);
            if let Some(cmd) = self
                .root
                .robotics_viewport(cx, ids!(robotics_overview))
                .take_pending_dsim_orbit()
            {
                self.runtime.dispatch_orch(
                    crate::unified_orchestration::UnifiedOrchIntent::SetDsimOrbit {
                        azimuth: cmd.azimuth,
                        elevation: cmd.elevation,
                        distance: cmd.distance,
                        lookat: cmd.lookat,
                        reset: cmd.reset,
                    },
                );
            }
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_reset_view))
            .clicked(actions)
        {
            if self.section == Section::Scene && !self.scene_editor_ui.list_mode {
                self.scene_editor_ui.pending_auto_frame = true;
                self.root.redraw(cx);
                return true;
            }
            if self.section == Section::Data {
                if let Some(mut rv) = self
                    .root
                    .widget(cx, ids!(curation_robot_viewport))
                    .borrow_mut::<dorobot_studio_core::api::robotics::robot_assets::robot_view::RobotView>()
                {
                    rv.reset_view(cx);
                }
                return true;
            }
            self.root
                .robotics_viewport(cx, ids!(robotics_overview))
                .reset(cx);
            if let Some(cmd) = self
                .root
                .robotics_viewport(cx, ids!(robotics_overview))
                .take_pending_dsim_orbit()
            {
                self.runtime.dispatch_orch(
                    crate::unified_orchestration::UnifiedOrchIntent::SetDsimOrbit {
                        azimuth: cmd.azimuth,
                        elevation: cmd.elevation,
                        distance: cmd.distance,
                        lookat: cmd.lookat,
                        reset: cmd.reset,
                    },
                );
            }
            return true;
        }
        if let Some(value) = self
            .root
            .check_box(cx, ids!(robotics_reset_before_test))
            .changed(actions)
        {
            self.reset_before_test = value;
            return true;
        }
        if let Some(index) = self
            .root
            .drop_down(cx, ids!(robotics_capture_method))
            .selected(actions)
        {
            self.capture_method = ["agent", "manual", "external"]
                .get(index)
                .copied()
                .unwrap_or("agent");
            return true;
        }
        if let Some(index) = self
            .root
            .drop_down(cx, ids!(robotics_policy_provider))
            .selected(actions)
        {
            self.remember();
            self.policy_provider = ["act", "diffusion", "vqbet", "hil_serl", "smolvla"]
                .get(index)
                .copied()
                .unwrap_or("act");
            self.build(cx, &s);
            let (steps, batch, micro) = match self.policy_provider {
                "diffusion" => ("3000", "16", "16"),
                "vqbet" => ("2500", "16", "16"),
                "hil_serl" => ("6000", "32", "32"),
                "smolvla" => ("1500", "4", "4"),
                _ => ("1000", "4", "1"),
            };
            self.set_field(cx, "steps", steps);
            self.set_field(cx, "batch_size", batch);
            self.set_field(cx, "microbatch_size", micro);
            return true;
        }
        if self.section == Section::Models {
            for (idx, path) in [
                ids!(exec_target_btn_local) as &[LiveId],
                ids!(exec_target_btn_remote_sim),
                ids!(exec_target_btn_real_vla),
                ids!(exec_target_btn_nexus),
            ]
            .into_iter()
            .enumerate()
            {
                if self.root.button(cx, path).clicked(actions) {
                    self.exec_target_index = idx;
                    self.sync_training_workflow(cx, &s);
                    self.root.redraw(cx);
                    return true;
                }
            }
        }
        if let Some(index) = self
            .root
            .drop_down(cx, ids!(robotics_rl_initialization))
            .selected(actions)
        {
            self.set_field(
                cx,
                "rl_mode",
                ["fresh", "warm_start", "optimizer_resume_new_episodes"]
                    .get(index)
                    .copied()
                    .unwrap_or("fresh"),
            );
            self.sync_rl_training_controls(cx);
            return true;
        }
        if let Some(value) = self
            .root
            .check_box(cx, ids!(robotics_full_resume))
            .changed(actions)
        {
            if let Err(reason) = self.set_full_resume(&s, value) {
                self.notice = reason;
                self.notice_error = true;
            }
            return true;
        }
        if let Some(value) = self
            .root
            .check_box(cx, ids!(robotics_fixed_example_mode))
            .changed(actions)
        {
            self.fixed_example_mode = value
                && self
                    .model_metadata(&s)
                    .is_some_and(|metadata| metadata.fixed_example_available());
            return true;
        }
        if let Some(index) = self
            .root
            .drop_down(cx, ids!(robotics_diagnostic_episode))
            .selected(actions)
        {
            self.diagnostic_episode = self.diagnostic_episodes.get(index.wrapping_sub(1)).cloned();
            return true;
        }
        if self
            .root
            .drop_down(cx, ids!(robotics_layout))
            .selected(actions)
            .is_some()
            || self
                .root
                .drop_down(cx, ids!(robotics_single_camera))
                .selected(actions)
                .is_some()
        {
            self.apply_layout(cx);
            self.root.redraw(cx);
            return true;
        }
        if let Some(index) = self
            .root
            .drop_down(cx, ids!(robotics_active))
            .selected(actions)
        {
            self.active_id = self.active_ids.get(index).cloned();
            return true;
        }
        if self.root.button(cx, ids!(robotics_stop)).clicked(actions) {
            let cl_now = self.runtime.closed_loop_snapshot();
            if cl_now.busy {
                self.runtime.dispatch_closed_loop(
                    crate::closed_loop::ClosedLoopIntent::CancelRemoteTraining,
                );
            } else if cl_now.last_error.is_some() {
                self.runtime.dispatch_closed_loop(
                    crate::closed_loop::ClosedLoopIntent::ClearError,
                );
            }
            let orch_now = self.runtime.orch_snapshot();
            if orch_now.guided_state == dorobot_studio_core::guided_session::GuidedState::Recording
                || orch_now.recorder_status.as_ref().is_some_and(|r| {
                    r.state == dorobot_studio_core::guided_session::RecorderState::Recording
                })
            {
                self.runtime.dispatch_orch(
                    crate::unified_orchestration::UnifiedOrchIntent::SimVrTriggerGesture(
                        crate::unified_orchestration::SimVrGesture::StopEpisode,
                    ),
                );
            } else if orch_now.sequence_run.phase
                == crate::unified_orchestration::SequenceRunPhase::Running
            {
                self.runtime.dispatch_orch(
                    crate::unified_orchestration::UnifiedOrchIntent::CancelSkillSequence,
                );
            }
            if let Some(id) = self
                .active_id
                .as_ref()
                .filter(|id| s.jobs.get(*id).is_some_and(|j| !j.phase.terminal()))
                .cloned()
            {
                self.clear_feedback(cx);
                self.track_existing_job(&s.jobs[&id]);
                backend.dispatch(Intent::Robotics(RoboticsIntent::StopJob(id.clone())));
                self.notice = self
                    .tr(
                        "取消已请求；等待运行端确认终态。",
                        "Cancellation requested; awaiting runtime terminal state.",
                    )
                    .into();
            }
            return true;
        }
        let pick = self.pickers.iter().find_map(|(kind, picker)| {
            picker.widget.as_drop_down().selected(actions).map(|index| {
                (
                    *kind,
                    picker
                        .records
                        .get(index.wrapping_sub(1))
                        .map(|m| m.reference.clone()),
                )
            })
        });
        if let Some((kind, reference)) = pick {
            self.pending_selection = None;
            if let Some(reference) = reference {
                self.select(kind, reference, &s);
            } else {
                self.selections.remove(&kind);
            }
            if kind == self.section.resource() {
                self.inspect(cx, &s);
            }
            if kind == Kind::Device && self.section == Section::Scene {
                self.scene_editor_ui.loaded_robot_key = None;
                self.scene_editor_ui.clear_scene_list_sig();
                self.update_pickers(cx, &s);
            }
            if kind == Kind::Task {
                if let Some(draft) = self
                    .selected(Kind::Task)
                    .and_then(|task| self.task_drafts.get(&(self.section, task.key())))
                {
                    for (key, value) in draft {
                        self.set_field(cx, key, value);
                    }
                }
            }
            self.clear_feedback(cx);
            self.close_compact_drawer(cx);
            return true;
        }
        if let Some(reference) = self
            .rows
            .iter()
            .find(|(widget, _)| widget.as_button().clicked(actions))
            .map(|(_, reference)| reference.clone())
        {
            self.pending_selection = None;
            self.select(self.section.resource(), reference, &s);
            self.inspect(cx, &s);
            self.clear_feedback(cx);
            self.close_compact_drawer(cx);
            return true;
        }
        if let Some(id) = self
            .history
            .iter()
            .find(|(widget, _)| widget.as_button().clicked(actions))
            .map(|(_, id)| id.clone())
        {
            self.selected_job = Some(id);
            return true;
        }
        if let Some(row) = self
            .episode_rows
            .iter()
            .find(|(widget, _)| widget.as_button().clicked(actions))
            .map(|(_, row)| row.clone())
        {
            self.set_field(
                cx,
                "frame",
                row["review"]["frame_range"][0].as_u64().unwrap_or(0),
            );
            self.selected_episode = Some(row);
            self.clear_feedback(cx);
            self.data_generation = self.data_generation.wrapping_add(1);
            self.frame_key = None;
            self.cameras = None;
            self.root
                .drop_down(cx, ids!(robotics_layout))
                .set_selected_item(cx, 2);
            self.apply_layout(cx);
            return true;
        }
        if let Some(row) = self
            .scene_rows
            .iter()
            .find(|(widget, _)| widget.as_button().clicked(actions))
            .map(|(_, row)| row.clone())
        {
            self.set_field(cx, "instance_id", row["id"].as_str().unwrap_or_default());
            self.set_field(
                cx,
                "position",
                serde_json::to_string(&row["position"]).unwrap_or_default(),
            );
            self.set_field(
                cx,
                "rotation",
                serde_json::to_string(&row["rotation"]).unwrap_or_default(),
            );
            return true;
        }
        if let Some(reference) = self
            .tool_rows
            .iter()
            .find(|(widget, _)| widget.as_button().clicked(actions))
            .map(|(_, reference)| reference.clone())
        {
            let mut selected: Vec<ResourceRef> = self.parse("tools").unwrap_or_default();
            if selected.contains(&reference) {
                selected.retain(|r| r != &reference);
            } else {
                selected.push(reference);
            }
            self.set_field(
                cx,
                "tools",
                serde_json::to_string_pretty(&selected).unwrap_or_default(),
            );
            self.tool_signature.clear();
            return true;
        }
        if let Some((command, source)) = self
            .actions
            .iter()
            .find(|action| action.widget.as_button().clicked(actions))
            .map(|a| (a.command.clone(), a.widget.clone()))
        {
            if matches!(
                command,
                Command::Skill("remove")
                    | Command::PrepareFixedExample
                    | Command::PrepareTaskInitialState
            ) {
                if let Err(reason) = self.confirm_resource_action(cx, &s, command, source) {
                    self.notice = reason;
                    self.notice_error = true;
                }
                return true;
            }
            if matches!(command, Command::Job(JobOperation::LoadModel)) && self.fixed_example_mode {
                if let Some(reason) = self.command_reason(&s, &command) {
                    self.notice = reason;
                    self.notice_error = true;
                    return true;
                }
                let model = self
                    .required(Kind::Model)
                    .map(|reference| reference.key())
                    .unwrap_or_default();
                let metadata = self.model_metadata(&s).unwrap_or_default();
                let horizon = if self.input("n_action_steps").trim().is_empty() {
                    format!(
                        "{} ({})",
                        metadata.source_n_action_steps.unwrap_or(0),
                        self.tr("沿用来源", "source value")
                    )
                } else {
                    self.input("n_action_steps")
                };
                let message=format!("{}\n{model}\n{}: {}\nn_action_steps: {horizon}\n{}",self.tr("确认按固定初态诊断模式加载？","Load in fixed-initial-state diagnostic mode?"),self.tr("实际来源回合","Actual source episode"),self.diagnostic_episode.as_deref().unwrap_or("unknown"),self.tr("仅验证该来源范围，泛化未验证。加载不会执行或复位场景。","Only the retained source scope is tested; generalization is unverified. Loading does not execute or reset the scene."));
                self.root
                    .label(cx, ids!(robotics_confirm_message))
                    .set_text(cx, &message);
                self.confirmation = Some((command, source));
                self.confirmation_focus = true;
                self.root.modal(cx, ids!(robotics_confirm)).open(cx);
                return true;
            }
            if matches!(
                command,
                Command::Capture("episode_discard") | Command::Native("reset")
            ) {
                self.root
                    .label(cx, ids!(robotics_confirm_message))
                    .set_text(
                    cx,
                    self.tr(
                        "此操作会丢弃未保存的片段或复位当前场景。继续执行？",
                        "This discards an unsaved episode or resets the current scene. Continue?",
                    ),
                );
                self.confirmation = Some((command, source));
                self.confirmation_focus = true;
                self.root.modal(cx, ids!(robotics_confirm)).open(cx);
                return true;
            }
            if let Err(error) = self.run_command(cx, backend, command) {
                self.notice = error;
                self.notice_error = true;
            }
            return true;
        }
        flushed_task_intents || drain_task_intents
    }
    fn on_disable(&mut self, cx: &mut Cx) {
        // UI subscriptions/textures are disposable. Never cancel service-owned jobs.
        self.remember();
        self.frame_key = None;
        self.cameras = None;
        self.dsim_camera_seqs = [0; 3];
        self.theme = None;
        self.notice.clear();
        self.root.modal(cx, ids!(robotics_confirm)).close(cx);
        self.root
            .widget(cx, ids!(robotics_confirm_accept))
            .set_visible(cx, true);
        self.task_ui.pending_delete = None;
        self.pending_resource_delete = None;
        self.sim_vr_ui.pending_decommission = None;
        self.reset_decommission_purge_toggle(cx);
        self.close_cloud_subform_modal(cx);
        self.confirmation = None;
        self.root.tooltip(cx, ids!(robotics_toast)).hide(cx);
        self.toast_until = None;
        self.last_toast.clear();
        self.root
            .robotics_viewport(cx, ids!(robotics_overview))
            .release(cx);
        for path in [
            ids!(robotics_head),
            ids!(robotics_left),
            ids!(robotics_right),
        ] {
            self.root.image(cx, path).set_texture(cx, None);
        }
    }
    fn take_navigation(&mut self) -> Option<String> {
        self.navigation.take()
    }
    fn on_navigation_error(&mut self, _cx: &mut Cx, message: &str) {
        EDITOR_TRANSFER.with(|slot| *slot.borrow_mut() = None);
        self.notice = message.into();
        self.notice_error = true;
    }
    fn active_control_guard(&self, context: &PanelContext<'_>) -> Option<String> {
        self.active_control_reason(context.backend.robotics(), Some(context.backend))
    }
    fn stop_active_control(&mut self, cx: &mut Cx, backend: &mut dyn Backend) {
        self.stop_active_control_for_leave(cx, backend);
    }
    fn emergency_stop_active_control(
        &mut self,
        cx: &mut Cx,
        backend: &mut dyn Backend,
        _reason: &str,
    ) {
        self.pending_stop_confirmed_leave = None;
        self.trigger_plugin_estop_no_disconnect(cx, backend);
    }
    fn has_open_modal(&self, cx: &Cx) -> bool {
        self.root.modal(cx, ids!(robotics_confirm)).is_open()
            || self.root.modal(cx, ids!(local_task_editor_modal)).is_open()
            || self.root.modal(cx, ids!(cloud_subform_modal)).is_open()
            || self.root.modal(cx, ids!(global_settings_modal)).is_open()
            || self.root.modal(cx, ids!(scene_picker_modal)).is_open()
    }
}

impl RoboticsPanel {
    fn execute_pending_leave_action(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        action: PendingLeaveAction,
    ) {
        match action {
            PendingLeaveAction::AssemblyTab(tab) => {
                self.apply_assembly_primary_tab(cx, s, tab);
            }
            PendingLeaveAction::AssemblyList => {
                self.assembly_visual.project_view_mode = assembly::AssemblyViewMode::ProjectList;
                self.assembly_visual.proj_list_sig.clear();
                self.restore_control_selection(cx);
            }
            PendingLeaveAction::Section(target_section) => {
                if self.lab == Lab::Training
                    && matches!(target_section, Section::Task | Section::Rl)
                {
                    self.task_scoped_mode = false;
                    if target_section == Section::Task {
                        self.task_ui.hub_mode = task_ui::TaskHubMode::TaskList;
                        self.task_ui.hub_local_sig.clear();
                    }
                }
                self.switch(cx, s, target_section);
            }
        }
    }

    fn trigger_plugin_estop_no_disconnect(
        &mut self,
        _cx: &mut Cx,
        backend: &mut dyn Backend,
    ) {
        let rc_active = self.runtime.with_real_capture(|rc| {
            let now = Instant::now();
            let f = rc.facts(now);
            rc.is_busy_for_mode_switch() || f.connected.is_some() || f.teleop_enabled || f.enable_pending
        });
        if rc_active {
            let _ = self
                .runtime
                .with_real_capture(|rc| rc.emergency_stop(Instant::now()));
        }
        // Send CancelSkillSequence + TriggerEstop ONLY — never Disconnect — so ARP/DSIM
        // backend attachment and stop-confirmation observation stay intact.
        self.runtime
            .dispatch_orch(crate::unified_orchestration::UnifiedOrchIntent::CancelSkillSequence);
        self.runtime
            .dispatch_orch(crate::unified_orchestration::UnifiedOrchIntent::TriggerEstop);
        self.last_host_estop_epoch = dorobot_studio_core::whole_body::host_estop_epoch();
        self.arp_rollout_supervisor.active = false;
        if backend.record().recording {
            backend.dispatch(Intent::RecordStop);
        }
        if backend.hardware().nano.as_ref().is_some_and(|n| n.active) {
            backend.dispatch(Intent::DisconnectNanoBase);
        }
        if backend.workflow().simulation && backend.workflow().ready {
            backend.dispatch(Intent::StopSimulation);
        }
        if backend.eval().driving {
            backend.dispatch(Intent::StopRollout);
        }
        if backend.nexus().is_some_and(|n| n.busy) {
            backend.dispatch(Intent::Nexus(
                dorobot_studio_core::api::nexus::NexusIntent::Stop,
            ));
        }
        if let Some(snap) = backend.robotics().cloned() {
            for job in snap.jobs.values() {
                if !job.phase.terminal() && Self::is_motion_job_op(job.request.operation) {
                    backend.dispatch(Intent::Robotics(RoboticsIntent::StopJob(job.id.clone())));
                }
            }
        }
        self.notice = self
            .tr(
                "已触发急停 E-STOP：控制输出已中止，保持观测等待停机确认。",
                "Emergency stop triggered: control halted while keeping observation for stop confirmation.",
            )
            .into();
        self.notice_error = true;
    }
    fn is_motion_job_op(op: JobOperation) -> bool {
        matches!(
            op,
            JobOperation::Collect
                | JobOperation::TestModel
                | JobOperation::RunModel
                | JobOperation::InvokeSkill
                | JobOperation::TestAgent
                | JobOperation::RunOrchestration
        )
    }

    pub(crate) fn active_control_reason(
        &self,
        s: Option<&RoboticsSnapshot>,
        backend: Option<&dyn Backend>,
    ) -> Option<String> {
        let orch = self.runtime.orch_snapshot();
        let estopped = orch.arp_state == dorobot_studio_core::arp_backend::ArpState::Estopped
            || orch.dsim_phase == "estopped";
        let active_orch = (!estopped
            && (orch.sim_loopback_active
                || orch.dsim_connected
                || matches!(
                    orch.arp_state,
                    dorobot_studio_core::arp_backend::ArpState::Connected
                        | dorobot_studio_core::arp_backend::ArpState::LeaseHeld
                        | dorobot_studio_core::arp_backend::ArpState::TeleopEnabled
                        | dorobot_studio_core::arp_backend::ArpState::ReleasePending
                )
                || orch.sequence_run.phase
                    == crate::unified_orchestration::SequenceRunPhase::Running))
            || (estopped && !orch.stop_confirmed && !orch.sim_loopback_active);
        if active_orch {
            return Some(
                self.tr(
                    "正在运行仿真/遥操或技能序列控制会话",
                    "An active simulation/teleop or skill-sequence control session is running",
                )
                .into(),
            );
        }
        let rc_active = self.runtime.with_real_capture(|rc| {
            let f = rc.facts(Instant::now());
            rc.is_busy_for_mode_switch() || f.teleop_enabled || f.enable_pending
        });
        if rc_active {
            return Some(
                self.tr(
                    "正在运行实机控制或采集会话",
                    "An active real-hardware control or capture session is running",
                )
                .into(),
            );
        }
        if self.arp_rollout_supervisor.active {
            return Some(
                self.tr("正在运行实机策略推理", "Live policy rollout is active")
                    .into(),
            );
        }
        if let Some(b) = backend {
            if b.record().recording {
                return Some(
                    self.tr("正在录制串口机械臂数据", "Serial robot capture is recording")
                        .into(),
                );
            }
            if b.nexus().is_some_and(|n| {
                n.busy
                    && matches!(
                        n.kind,
                        Some(
                            dorobot_studio_core::api::nexus::NexusKind::Capture
                                | dorobot_studio_core::api::nexus::NexusKind::Rollout
                        )
                    )
            }) {
                return Some(
                    self.tr("正在运行 Nexus 仿真控制会话", "A Nexus control/rollout session is active")
                        .into(),
                );
            }
        }
        if let Some(snap) = s {
            if snap
                .jobs
                .values()
                .any(|j| !j.phase.terminal() && Self::is_motion_job_op(j.request.operation))
            {
                return Some(
                    self.tr("正在执行机器人运动/智能体作业", "A robot motion or agent job is running")
                        .into(),
                );
            }
        }
        None
    }

    pub(crate) fn open_leave_section_guard(
        &mut self,
        cx: &mut Cx,
        target_section: Option<Section>,
        back_to_assembly_list: bool,
        reason: &str,
    ) {
        self.pending_leave_section = target_section;
        self.pending_leave_assembly_list = back_to_assembly_list;
        self.root
            .label(cx, ids!(robotics_confirm_title))
            .set_text(cx, self.tr("正在运行机器人控制任务", "Active Robot Control"));
        self.root.label(cx, ids!(robotics_confirm_message)).set_text(
            cx,
            &format!(
                "{reason}\n{}",
                self.tr(
                    "操作中不能直接离开页面。请选择取消留在当前页，或按顺序停机后再离开。",
                    "Cannot leave while active. Stay on this page or stop the operation before leaving."
                )
            ),
        );
        self.root
            .widget(cx, ids!(robotics_confirm_accept))
            .set_visible(cx, true);
        self.root
            .button(cx, ids!(robotics_confirm_cancel))
            .set_text(cx, self.tr("取消离页", "Cancel"));
        self.root
            .button(cx, ids!(robotics_confirm_accept))
            .set_text(cx, self.tr("停机并离开", "Stop & Leave"));
        self.root.modal(cx, ids!(robotics_confirm)).open(cx);
        self.root.redraw(cx);
    }

    pub(crate) fn trigger_plugin_estop(
        &mut self,
        _cx: &mut Cx,
        backend: &mut dyn Backend,
        s: Option<&RoboticsSnapshot>,
    ) {
        let rc_has_hw = self.runtime.with_real_capture(|rc| {
            let now = Instant::now();
            let active = {
                let f = rc.facts(now);
                f.connected.is_some() || f.teleop_enabled || f.enable_pending
            };
            if active {
                let _ = rc.emergency_stop(now);
            }
            active
        });
        let orch = self.runtime.orch_snapshot();
        let has_real_hardware = rc_has_hw
            || matches!(
                orch.arp_state,
                dorobot_studio_core::arp_backend::ArpState::Connected
                    | dorobot_studio_core::arp_backend::ArpState::LeaseHeld
                    | dorobot_studio_core::arp_backend::ArpState::TeleopEnabled
                    | dorobot_studio_core::arp_backend::ArpState::ReleasePending
                    | dorobot_studio_core::arp_backend::ArpState::Estopped
            ) && !orch.sim_loopback_active
            || backend.hardware().nano.as_ref().is_some_and(|n| n.active)
            || backend.record().recording;
        self.runtime
            .dispatch_orch(crate::unified_orchestration::UnifiedOrchIntent::TriggerEstop);
        self.arp_rollout_supervisor.active = false;
        backend.dispatch(Intent::RecordStop);
        backend.dispatch(Intent::DisconnectNanoBase);
        backend.dispatch(Intent::StopSimulation);
        if backend.eval().driving {
            backend.dispatch(Intent::StopRollout);
        }
        backend.dispatch(Intent::Nexus(
            dorobot_studio_core::api::nexus::NexusIntent::Stop,
        ));
        if let Some(snap) = s {
            for job in snap.jobs.values() {
                if !job.phase.terminal() && Self::is_motion_job_op(job.request.operation) {
                    backend.dispatch(Intent::Robotics(RoboticsIntent::StopJob(job.id.clone())));
                }
            }
        }
        if has_real_hardware {
            let epoch = dorobot_studio_core::whole_body::trigger_host_estop("workspace_estop");
            self.last_host_estop_epoch = epoch;
        }
    }

    pub(super) fn open_resource_delete_confirm(
        &mut self,
        cx: &mut Cx,
        target: PendingResourceDelete,
        title: &str,
        message: &str,
    ) {
        self.pending_resource_delete = Some(target);
        self.root.label(cx, ids!(robotics_confirm_title)).set_text(cx, title);
        self.root
            .label(cx, ids!(robotics_confirm_message))
            .set_text(cx, message);
        self.root
            .widget(cx, ids!(robotics_confirm_accept))
            .set_visible(cx, true);
        self.root
            .button(cx, ids!(robotics_confirm_cancel))
            .set_text(cx, self.tr("取消", "Cancel"));
        self.root
            .button(cx, ids!(robotics_confirm_accept))
            .set_text(cx, self.tr("确认删除", "Delete"));
        self.root.modal(cx, ids!(robotics_confirm)).open(cx);
        self.root.redraw(cx);
    }

    fn execute_pending_resource_delete(
        &mut self,
        cx: &mut Cx,
        backend: &mut dyn Backend,
        target: PendingResourceDelete,
    ) {
        match target {
            PendingResourceDelete::Scene(sc_ref) => {
                backend.dispatch(Intent::Robotics(RoboticsIntent::DeleteScene {
                    scene: sc_ref.clone(),
                }));
                if self.scene_editor_ui.inspected_scene.as_ref() == Some(&sc_ref) {
                    self.scene_editor_ui.inspected_scene = None;
                }
                self.scene_editor_ui.last_scene_list_sig.clear();
                self.notice = if self.en {
                    format!("Requested safe delete for scene {}", sc_ref.key())
                } else {
                    format!("已请求安全删除场景 {}（若被任务引用将自动阻断）", sc_ref.key())
                };
                self.notice_error = false;
            }
            PendingResourceDelete::AssemblyProject(pref) => {
                backend.dispatch(Intent::Robotics(RoboticsIntent::DeleteAssemblyProject {
                    project: pref.clone(),
                }));
                if self.assembly_visual.inspected_project.as_ref() == Some(&pref) {
                    self.assembly_visual.inspected_project = None;
                }
                if matches!(
                    &self.assembly_visual.project_view_mode,
                    assembly::AssemblyViewMode::ProjectWorkspace { project } if project == &pref
                ) {
                    self.assembly_visual.project_view_mode = assembly::AssemblyViewMode::ProjectList;
                    self.assembly_visual.editing_project = None;
                    self.assembly_visual.editing_project_key = None;
                    self.restore_control_selection(cx);
                }
                self.assembly_visual.proj_list_sig.clear();
                self.notice = if self.en {
                    format!("Requested delete for assembly project {}", pref.key())
                } else {
                    format!("已请求删除装配项目 {}", pref.key())
                };
                self.notice_error = false;
            }
        }
    }

    fn reset_decommission_purge_toggle(&mut self, cx: &mut Cx) {
        self.sim_vr_ui.cl_node_purge_work_history = false;
        if let Some(btn) = &self.sim_vr_ui.btn_cl_node_purge_toggle {
            btn.as_button().set_text(
                cx,
                self.tr("保留远端历史 (默认)", "Keep remote history (default)"),
            );
        }
    }

    fn poll_pending_rearm_wait(&mut self, _estopped: bool) {
        let Some(wait) = self.pending_rearm_wait.as_ref() else {
            return;
        };
        let host_epoch = dorobot_studio_core::whole_body::host_estop_epoch();
        let is_our_notice = self.notice_epoch == wait.notice_epoch
            && matches!(
                self.notice.as_str(),
                WORKSPACE_REARM_WAIT_ZH
                    | WORKSPACE_REARM_WAIT_EN
                    | WORKSPACE_REARM_TIMEOUT_ZH
                    | WORKSPACE_REARM_TIMEOUT_EN
            );
        if host_epoch > wait.epoch {
            self.pending_rearm_wait = None;
            return;
        }
        match wait.ticket.try_result() {
            Some(Ok(())) => {
                self.pending_rearm_wait = None;
                // Do not report failure solely because this frame's `estopped` snapshot
                // has not yet caught up to the worker's success reply.
                if is_our_notice {
                    self.notice.clear();
                    self.notice_error = false;
                    self.toast_until = None;
                    self.last_toast.clear();
                }
            }
            Some(Err(err)) => {
                self.pending_rearm_wait = None;
                // Surface authoritative worker errors even when the UI frame still shows
                // `!host_latched && !estopped` (e.g., VerifyAlreadyCleared behind a paused stop).
                if is_our_notice {
                    self.notice = if self.en {
                        format!("Backend rearm failed: {err}")
                    } else {
                        format!("后端复位失败：{err}")
                    };
                    self.notice_error = true;
                }
            }
            None if !wait.timed_out && wait.since.elapsed() >= WORKSPACE_REARM_WAIT_TIMEOUT => {
                if let Some(w) = self.pending_rearm_wait.as_mut() {
                    w.timed_out = true;
                }
                if is_our_notice {
                    self.notice = self
                        .tr(WORKSPACE_REARM_TIMEOUT_ZH, WORKSPACE_REARM_TIMEOUT_EN)
                        .into();
                    self.notice_error = true;
                }
            }
            None => {}
        }
    }

    pub(super) fn request_host_rearm(&mut self, cx: &mut Cx) {
        self.clear_feedback(cx);
        match self
            .runtime
            .request_tracked_host_rearm(self.last_host_estop_epoch)
        {
            Ok(None) => {
                self.pending_rearm_wait = None;
                self.last_host_estop_clear_epoch =
                    dorobot_studio_core::whole_body::host_estop_clear_epoch();
                self.notice_error = false;
            }
            Ok(Some(ticket)) => {
                self.notice = self
                    .tr(WORKSPACE_REARM_WAIT_ZH, WORKSPACE_REARM_WAIT_EN)
                    .into();
                self.notice_error = false;
                self.pending_rearm_wait = Some(PendingWorkspaceRearm {
                    epoch: self.last_host_estop_epoch,
                    ticket,
                    since: Instant::now(),
                    timed_out: false,
                    notice_epoch: self.notice_epoch,
                });
            }
            Err(err) => {
                self.pending_rearm_wait = None;
                self.notice = if err.contains("E_STOP_UNCONFIRMED") {
                    self.tr(
                        "急停尚未收到后端确认，禁止解除全局急停 (E_STOP_UNCONFIRMED)",
                        "Cannot clear host E-STOP before stop is confirmed (E_STOP_UNCONFIRMED)",
                    )
                    .into()
                } else if err.contains("E_ESTOP_LATCHED") {
                    self.tr(
                        "检测到新的急停事件，已拒绝本次复位，请重新确认后再解除急停 (E_ESTOP_LATCHED)",
                        "A newer E-STOP occurred; rearm rejected. Review and retry (E_ESTOP_LATCHED)",
                    )
                    .into()
                } else {
                    err
                };
                self.notice_error = true;
            }
        }
    }

    pub(crate) fn stop_active_control_for_leave(
        &mut self,
        _cx: &mut Cx,
        backend: &mut dyn Backend,
    ) {
        let s_opt = backend.robotics().cloned();
        let rc_active = self.runtime.with_real_capture(|rc| {
            let f = rc.facts(Instant::now());
            rc.is_busy_for_mode_switch() || f.teleop_enabled || f.enable_pending
        });
        if rc_active {
            let _ = self
                .runtime
                .with_real_capture(|rc| rc.emergency_stop(Instant::now()));
        }
        let orch = self.runtime.orch_snapshot();
        if orch.sim_loopback_active
            || orch.dsim_connected
            || orch.arp_state != dorobot_studio_core::arp_backend::ArpState::Disconnected
            || orch.sequence_run.phase
                == crate::unified_orchestration::SequenceRunPhase::Running
        {
            self.runtime
                .dispatch_orch(crate::unified_orchestration::UnifiedOrchIntent::CancelSkillSequence);
            self.runtime
                .dispatch_orch(crate::unified_orchestration::UnifiedOrchIntent::Disconnect);
        }
        self.arp_rollout_supervisor.active = false;
        if backend.record().recording {
            backend.dispatch(Intent::RecordStop);
        }
        if backend.hardware().nano.as_ref().is_some_and(|n| n.active) {
            backend.dispatch(Intent::DisconnectNanoBase);
        }
        if backend.workflow().simulation && backend.workflow().ready {
            backend.dispatch(Intent::StopSimulation);
        }
        if backend.eval().driving {
            backend.dispatch(Intent::StopRollout);
        }
        if backend.nexus().is_some_and(|n| n.busy) {
            backend.dispatch(Intent::Nexus(
                dorobot_studio_core::api::nexus::NexusIntent::Stop,
            ));
        }
        if let Some(snap) = &s_opt {
            for job in snap.jobs.values() {
                if !job.phase.terminal() && Self::is_motion_job_op(job.request.operation) {
                    backend.dispatch(Intent::Robotics(RoboticsIntent::StopJob(job.id.clone())));
                }
            }
        }
        self.notice = self
            .tr("已按顺序停止当前控制操作。", "Stopped active control operation.")
            .into();
        self.notice_error = false;
    }
}

fn validation_receipt<'a>(
    snapshot: &'a RoboticsSnapshot,
    request: &JobRequest,
) -> Option<&'a ValidationReceipt> {
    let (kind, subject) = match request.operation {
        JobOperation::TestAgent | JobOperation::ValidateAgent => {
            (ValidationKind::Agent, request.agent.as_ref()?)
        }
        JobOperation::RunOrchestration | JobOperation::ValidateOrchestration => (
            ValidationKind::Orchestration,
            request.orchestration.as_ref()?,
        ),
        _ => return None,
    };
    let context = validation_context(&snapshot.resources, kind, subject).ok()?;
    snapshot.validations.values().find(|receipt| {
        receipt.valid
            && receipt.kind == kind
            && receipt.subject == *subject
            && receipt.subject_fingerprint == context.fingerprint
    })
}
fn finite_vector(value: Value) -> Result<[f64; 3], String> {
    let vector: [f64; 3] =
        serde_json::from_value(value).map_err(|_| "Expected [x,y,z] with three numbers")?;
    if vector.iter().all(|v| v.is_finite()) {
        Ok(vector)
    } else {
        Err("Transform must contain finite numbers".into())
    }
}

#[cfg(test)]
pub(crate) fn tests_support_check_transfer() -> Option<(Lab, Section, Option<ResourceRef>)> {
    EDITOR_TRANSFER.with(|slot| {
        slot.borrow().as_ref().map(|t| {
            (
                t.lab,
                t.section,
                t.selections.get(&Kind::Model).cloned(),
            )
        })
    })
}

#[cfg(test)]
impl RoboticsPanel {
    pub(crate) fn set_section_for_test(&mut self, section: Section) {
        self.section = section;
    }
    pub(crate) fn set_lang_for_test(&mut self, en: bool) {
        self.en = en;
    }
    pub(crate) fn root_ref(&self) -> &WidgetRef {
        &self.root
    }
    pub(crate) fn build_for_test(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        self.build(cx, s);
    }
}

#[cfg(test)]
mod tests;
