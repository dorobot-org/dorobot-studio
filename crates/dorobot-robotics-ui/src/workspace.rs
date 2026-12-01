mod assembly;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lab {
    Training,
    Assembly,
}
#[derive(Clone)]
struct ReturnRoute {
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
pub fn select_robot_scene(lab:Lab,scene:ResourceRef,device:ResourceRef) {
    EDITOR_TRANSFER.with(|slot|*slot.borrow_mut()=Some(EditorTransfer {lab,section:Section::Task,
        selections:BTreeMap::from([(Kind::Scene,scene),(Kind::Device,device)]),return_route:None,local_return:None}));
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Section {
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
            (Self::Train, false) => "ACT 训练",
            (Self::Train, true) => "ACT training",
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
            (Self::Agent, false) => "Agent 测试",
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
enum Kind {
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

fn submitted_operation_title(operation:JobOperation,en:bool)->String {
    let (zh,english)=match operation {
        JobOperation::LoadModel=>("加载模型","Load model"),JobOperation::UnloadModel=>("卸载模型","Unload model"),
        JobOperation::LoadScene=>("加载场景","Load scene"),JobOperation::Collect=>("采集","Capture"),
        JobOperation::TrainAct=>("ACT训练","ACT training"),JobOperation::TrainRl=>("RL训练","RL training"),
        JobOperation::RunModel=>("运行模型","Run model"),JobOperation::TestModel=>("测试模型","Test model"),
        JobOperation::LoadSkill=>("加载能力","Load skill"),JobOperation::UnloadSkill=>("卸载能力","Unload skill"),
        JobOperation::InvokeSkill=>("调用能力","Invoke skill"),JobOperation::TestAgent=>("Agent测试","Agent test"),
        JobOperation::RunOrchestration=>("执行编排","Run sequence"),
        _=>return format!("{operation:?}"),
    };
    if en {english}else{zh}.into()
}

fn submitted_job_feedback(job:&JobRecord,s:&RoboticsSnapshot,en:bool)->(String,bool) {
    let tr=|zh:&'static str,english:&'static str|if en {english}else{zh};
    let mut error=false;
    let status=match job.phase {
        JobPhase::Failed|JobPhase::Unavailable=>{error=true;tr("失败","Failed")},
        JobPhase::Cancelled=>tr("已取消 · 结果未评估","Cancelled · outcome unassessed"),
        JobPhase::Cancelling=>tr("已请求取消 · 等待终态","Cancellation requested · awaiting terminal state"),
        JobPhase::Queued=>tr("已排队","Queued"),JobPhase::Starting=>tr("启动中","Starting"),JobPhase::Running=>tr("运行中","Running"),
        JobPhase::Completed=>match job.request.operation {
            JobOperation::LoadModel if job.request.model.as_ref().is_some_and(|r|s.loaded_models.contains(r))=>tr("模型已加载","Model loaded"),
            JobOperation::UnloadModel if job.request.model.as_ref().is_some_and(|r|!s.loaded_models.contains(r))=>tr("模型已卸载","Model unloaded"),
            JobOperation::LoadSkill if job.request.skill.as_ref().is_some_and(|r|s.loaded_skills.contains_key(&r.key()))=>tr("能力资源已加载","Skill resources loaded"),
            JobOperation::UnloadSkill if job.request.skill.as_ref().is_some_and(|r|!s.loaded_skills.contains_key(&r.key()))=>tr("能力资源已卸载","Skill resources unloaded"),
            JobOperation::LoadScene if job.request.scene==s.loaded_scene=>tr("场景已加载","Scene loaded"),
            JobOperation::LoadModel|JobOperation::UnloadModel|JobOperation::LoadSkill|JobOperation::UnloadSkill|JobOperation::LoadScene=>tr("作业结束 · 资源状态尚未确认","Job finished · resource state unconfirmed"),
            JobOperation::TrainAct|JobOperation::TrainRl=>tr("训练结束 · 技能质量未评估","Training finished · skill quality unassessed"),
            JobOperation::RunModel|JobOperation::TestModel|JobOperation::InvokeSkill|JobOperation::TestAgent|JobOperation::RunOrchestration=>match job.success {
                Some(true)=>tr("实测成功","Measured success"),Some(false)=>{error=true;tr("已结束 · 实测未达标","Finished · measured outcome unmet")},
                None=>tr("已结束 · 业务结果未评估","Finished · business outcome unassessed"),
            },
            _=>tr("作业已结束","Job finished"),
        }
    };
    (format!("{} · {} · {}\n{}",submitted_operation_title(job.request.operation,en),status,short_id(&job.id),job.message),error)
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
    if chars.len() <= 16 { return id.into(); }
    format!("{}…{}", chars[..8].iter().collect::<String>(), chars[chars.len()-6..].iter().collect::<String>())
}

fn resource_picker_labels(records: &[ResourceMeta]) -> Vec<String> {
    let mut counts=BTreeMap::new();
    for meta in records {*counts.entry((meta.name.clone(),meta.reference.version)).or_insert(0usize)+=1;}
    records.iter().map(|meta| {
        let label=format!("{} · v{}",meta.name,meta.reference.version);
        if counts[&(meta.name.clone(),meta.reference.version)]<2 {return label;}
        let short=short_id(&meta.reference.id);
        let collision=records.iter().filter(|other|other.name==meta.name && other.reference.version==meta.reference.version && short_id(&other.reference.id)==short).count()>1;
        format!("{label} · {}",if collision {meta.reference.id.clone()}else{short})
    }).collect()
}

fn agent_measurement_summary(job:&JobRecord,en:bool)->String {
    let missing=if en {"not provided"}else{"未提供"};
    let assessment=&job.evidence["observations"]["task_observation"]["assessment"];
    let number=|value:&Value,scale:f64| value.as_f64().filter(|v|v.is_finite()).map(|v|format!("{:.2}",v*scale)).unwrap_or_else(||missing.into());
    let calls=job.evidence["trace"].as_array().map(|trace|trace.len().to_string()).unwrap_or_else(||missing.into());
    format!("{} {} · {} {} s\nXY {} mm · {} {} s\n{} {} mm",
        if en {"Calls"}else{"调用"},calls,if en {"Job sim time"}else{"作业模拟时间"},number(&assessment["sim_time"],1.),
        number(&assessment["distance_m"],1000.),if en {"Stable"}else{"稳定"},number(&assessment["held_seconds"],1.),
        if en {"Observed penetration"}else{"实测穿透"},number(&assessment["geometry_quality"]["max_observed_penetration_m"],1000.))
}

fn frame_caption(frame: &FrameDescriptor, en: bool) -> String {
    if asset_preview(frame) {
        format!("{} · {}", if en { "Model preview · not running" } else { "模型预览 · 未运行" }, short_id(&frame.job_id))
    } else {
        format!("{} · {} · frame {} · {:.2} sim s", if en {"Live observation"}else{"实况观测"}, short_id(&frame.job_id), frame.frame_index, frame.simulated_s)
    }
}

/// These are the maintained locomotion adapters, not a rule about all RL tasks.
fn locomotion_task(task: &TaskDefinition) -> bool {
    matches!(task.configuration["profile"].as_str().unwrap_or(&task.contract.robot_profile),
        "zealot-g1-stand23" | "zealot-g1-walk23" | "zealot-g1-walk23-straight")
}

/// Read the same versioned specifications used by the native runner.
fn native_specification(profile: &str) -> Option<(Value, Value)> {
    let walk: Value = serde_json::from_str(include_str!("../../../data/zealot_walk23/profile.json")).ok()?;
    let spec: Value = match profile {
        "zealot-g1-stand23" => serde_json::from_str(include_str!("../../../data/zealot_stand23/profile.json")).ok()?,
        "zealot-g1-walk23" => walk.clone(),
        "zealot-g1-walk23-straight" => serde_json::from_str(include_str!("../../../data/zealot_straight23/profile.json")).ok()?,
        _ => return None,
    };
    Some((spec, walk))
}

/// Image area excludes the fixed single-line title; cards never divide Fill height.
fn camera_dimensions(width: f64, height: f64, count: usize, compare: bool, single: bool) -> (f64, f64, bool) {
    let width = width.max(1.);
    let height = height.max(1.);
    let count = count.max(1) as f64;
    let horizontal = compare && width >= 560.;
    let image_width = if single {
        width.min((height-20.).max(1.)*4./3.)
    } else if horizontal {
        ((width-(count-1.)*4.)/count).min((height-20.).max(1.)*4./3.)
    } else {
        let available=((height-(count-1.)*4.)/count-20.).max(1.)*4./3.;
        width.min(available).min(if compare {width} else {(width*0.28).clamp(112.,192.)})
    }.max(1.);
    (image_width, image_width*0.75+20., horizontal)
}

fn camera_comparison_dimensions(width:f64,height:f64)->(f64,f64,f64,f64,bool) {
    if width>=560. {
        let small=((width-36.)/3.).min((height-44.)/1.5).max(1.);
        let large=small*2.+32.;
        (large,small,large+small+4.,large*0.75+20.,true)
    } else {
        let large=width.min((height-42.5)/1.125).max(6.);
        let small=(large-4.)/2.;
        (large,small,large,large*0.75+20.+small*0.75+20.+4.,false)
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
    root: WidgetRef,
    lab: Lab,
    section: Section,
    en: bool,
    selections: BTreeMap<Kind, ResourceRef>,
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
    notice: String,
    built: bool,
    notice_error: bool,
    cameras: Option<crate::cameras::CameraFrames>,
    camera_channels: [bool;3],
    camera_identity: Option<(u64,u64)>,
    pending_selection: Option<(Kind, ResourceRef, Value)>,
    reset_before_test: bool,
    capture_method: &'static str,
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
    folds: BTreeMap<Section, [bool; 3]>,
    fold_widgets: Vec<(WidgetRef, WidgetRef)>,
    camera_return: usize,
    camera_geometry: Option<(u64, u64, u64, usize, usize, [bool; 3])>,
    workflow_native: bool,
    workflow_selections: BTreeMap<bool, BTreeMap<Kind, ResourceRef>>,
    task_selections: BTreeMap<String, BTreeMap<Kind, ResourceRef>>,
    task_drafts: BTreeMap<(Section, String), BTreeMap<String, String>>,
    toolbar_narrow: Option<bool>,
    layouts: BTreeMap<Section, (usize, usize)>,
    host_english: Option<bool>,
    sequence_nodes: Vec<(WidgetRef,usize)>,
    sequence_node_signature: String,
    selected_step: usize,
    workflow_panel_open: bool,
    layout_section: Option<Section>,
    recent_submissions: BTreeMap<Section,TrackedSubmission>,
    notice_epoch: u64,
}
impl RoboticsPanel {
    pub fn create(vm: &mut ScriptVm, lab: Lab) -> Self {
        let value = script_eval!(vm,{
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Page{flow:Down spacing:0
                robotics_steps := View{width:Fill height:Fit flow:Right{wrap:true} spacing:2}
                robotics_toolbar := View{width:Fill height:Fit min_height:32 flow:Right spacing:4 align:Align{y:0.5}
                    robotics_sections := mod.widgets.robotics.Pick{visible:false width:0 height:0}
                    robotics_toolbar_left := View{width:Fill height:30 flow:Right spacing:4 align:Align{y:0.5}
                        robotics_resources := mod.widgets.robotics.Action{text:"资源"}
                        robotics_layout := mod.widgets.robotics.Pick{width:Fit labels:["场景优先","三摄在左","三摄比较","单视图"]}
                        robotics_single_camera := mod.widgets.robotics.Pick{width:Fit visible:false labels:["总览","头部","左腕","右腕"]}
                    }
                    robotics_toolbar_right := View{width:Fit height:30 flow:Right spacing:4 align:Align{x:1.0 y:0.5}
                        robotics_module_menu := mod.widgets.robotics.Action{width:Fit text:"更多操作"}
                        robotics_language := mod.widgets.robotics.Action{text:"EN"}
                        robotics_appearance := mod.widgets.robotics.Action{text:"日 / 夜"}
                        robotics_refresh := mod.widgets.robotics.Action{text:"刷新"}
                    }
                }
                robotics_principal_robot := mod.widgets.robotics.Caption{width:Fill max_lines:2 text:""}
                View{width:Fill height:Fill flow:Right spacing:0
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
                            View{width:Fill height:Fill align:Align{x:0.5 y:0.5} padding:16
                                robotics_observation_hint := mod.widgets.robotics.Caption{width:Fill max_lines:6 text:""}
                            }
                        }
                        robotics_camera_layer := View{width:Fill height:Fill flow:Overlay align:Align{x:1.0 y:0.0} padding:Inset{left:8 right:8 top:76 bottom:52}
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
                        }
                        View{width:Fill height:Fill flow:Overlay padding:8 align:Align{x:0.0 y:0.0}
                            robotics_scene_tools := mod.widgets.robotics.FloatSurface{width:300 height:Fit flow:Down
                                View{width:Fill height:Fit flow:Right{wrap:true} spacing:4
                                    robotics_camera_back := mod.widgets.robotics.Action{text:"返回场景" visible:false}
                                    robotics_fit := mod.widgets.robotics.Action{text:"聚焦 F"}
                                    robotics_reset_view := mod.widgets.robotics.Action{text:"重置视角 R"}
                                    robotics_load_scene := mod.widgets.robotics.Action{text:"加载所选场景" enabled:false}
                                }
                                robotics_view_heading := mod.widgets.robotics.Caption{width:240 max_lines:1 text:"未加载场景"}
                            }
                        }
                        View{width:Fill height:Fill flow:Overlay padding:8 align:Align{x:0.0 y:1.0}
                            mod.widgets.robotics.FloatSurface{width:Fit height:Fit flow:Down
                                robotics_frame_caption := mod.widgets.robotics.Caption{width:280 max_lines:2 text:"无观测 · 未运行"}
                                robotics_timeline := View{width:Fit height:30 flow:Right spacing:4 visible:false}
                            }
                        }
                        View{width:Fill height:Fill flow:Overlay padding:Inset{left:8 right:8 top:112 bottom:88} align:Align{x:0.0 y:0.0}
                            robotics_workflow_panel := mod.widgets.robotics.FloatSurface{visible:false width:280 height:Fit flow:Down
                                robotics_workflow_toggle := mod.widgets.robotics.Disclosure{width:Fill text:"顺序步骤"}
                                robotics_workflow_body := View{width:Fill height:Fit flow:Down spacing:4
                                    robotics_workflow_summary := mod.widgets.robotics.Caption{max_lines:7 text:""}
                                    robotics_sequence_nodes := View{width:Fill height:Fit flow:Down spacing:4}
                                }
                            }
                        }
                    }
                    robotics_inspector := mod.widgets.robotics.Page{width:320 height:Fill padding:8 spacing:8
                        robotics_section_heading := mod.widgets.robotics.Title{text:"训练"}
                        robotics_form_scroll := ScrollYView{width:Fill height:Fill flow:Down
                            robotics_form := View{width:Fill height:Fit flow:Down spacing:8}
                        }
                        robotics_primary := mod.widgets.robotics.Primary{width:Fill text:"保存"}
                        robotics_notice := mod.widgets.robotics.Notice{max_lines:3 text:""}
                        robotics_active := mod.widgets.robotics.Pick{width:Fill labels:["无活动作业"]}
                        robotics_active_status := mod.widgets.robotics.Caption{max_lines:3 text:"空闲"}
                        robotics_stop := mod.widgets.robotics.Action{width:Fill text:"停止 / 取消活动作业" enabled:false}
                    }
                }
                View{width:0 height:0 flow:Overlay
                    robotics_toast := Tooltip{content+:{padding:12 draw_bg+:{color:#x323740 border_color:#x4779B8} tooltip_label+:{width:288 max_lines:4 draw_text+:{color:#xECEFF4 text_style:mod.widgets.robotics.Text{font_size:12.0}}}}}
                    robotics_menu_host := OverlayLayers{robotics_actions_menu := mod.widgets.robotics.Menu{}}
                    robotics_confirm := Modal{fade_ms:100
                        content+:{width:420 height:Fit flow:Down padding:20 spacing:16 show_bg:true
                            draw_bg+:{color:uniform(#xF0F1F3) border_color:uniform(#xAAB0B8) pixel:fn(){let sdf=Sdf2d.viewport(self.pos*self.rect_size) sdf.box(0.5,0.5,self.rect_size.x-1.,self.rect_size.y-1.,3.) sdf.fill_keep(self.color) sdf.stroke(self.border_color,1.) return sdf.result}}
                            robotics_confirm_title := mod.widgets.robotics.Section{text:"确认操作"}
                            robotics_confirm_message := mod.widgets.robotics.Body{width:Fill max_lines:14}
                            View{width:Fill height:30 flow:Right spacing:8
                                robotics_confirm_cancel := mod.widgets.robotics.Action{width:Fill text:"取消"}
                                robotics_confirm_accept := mod.widgets.robotics.Primary{width:Fill text:"确认"}
                            }
                        }
                    }
                }
            }
        });
        Self {
            root: WidgetRef::script_from_value(vm, value),
            lab,
            section: if lab == Lab::Training {
                Section::Task
            } else {
                Section::Device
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
            camera_channels: [true;3],
            camera_identity: None,
            pending_selection: None,
            reset_before_test: false,
            capture_method: "agent",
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
            host_english:None,
            sequence_nodes:Vec::new(),
            sequence_node_signature:String::new(),
            selected_step:0,
            workflow_panel_open:true,
            layout_section:None,
            recent_submissions:BTreeMap::new(),
            notice_epoch:0,
        }
    }
    fn tr<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        if self.en {
            en
        } else {
            zh
        }
    }
    fn sections(&self) -> &'static [Section] {
        if self.lab == Lab::Training {
            &[
                Section::Task,
                Section::Capture,
                Section::Data,
                Section::Train,
                Section::Models,
                Section::Rl,
            ]
        } else {
            &[
                Section::Device,
                Section::Scene,
                Section::Task,
                Section::Skill,
                Section::Agent,
                Section::Orchestration,
                Section::Models,
            ]
        }
    }
    fn selected(&self, kind: Kind) -> Option<ResourceRef> {
        self.selections.get(&kind).cloned()
    }
    fn model_section(&self) -> bool {
        self.section == Section::Models || (self.lab == Lab::Assembly && self.section == Section::Skill)
    }
    fn column(&self, cx: &mut Cx) -> WidgetRef {
        cx.with_vm(|vm| {
            let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down spacing:6}});
            WidgetRef::script_from_value(vm,value)
        })
    }
    fn clear_feedback(&mut self,cx:&mut Cx) {
        self.notice_epoch=self.notice_epoch.wrapping_add(1);
        self.notice.clear();self.notice_error=false;self.toast_until=None;self.last_toast.clear();
        self.root.tooltip(cx,ids!(robotics_toast)).hide(cx);
    }
    fn submit_job(&mut self,backend:&mut dyn Backend,s:&RoboticsSnapshot,request:JobRequest) {
        self.recent_submissions.insert(self.section,TrackedSubmission {
            request:request.clone(),context:self.selections.clone(),generation_floor:s.jobs.values().map(|job|job.generation).max().unwrap_or(0),
            job_id:None,notice_epoch:self.notice_epoch,last_feedback:None,cancel_requested:false,
        });
        backend.dispatch(Intent::Robotics(RoboticsIntent::SubmitJob(request)));
    }
    fn track_existing_job(&mut self,job:&JobRecord) {
        self.recent_submissions.insert(self.section,TrackedSubmission {
            request:job.request.clone(),context:self.selections.clone(),generation_floor:job.generation.saturating_sub(1),
            job_id:Some(job.id.clone()),notice_epoch:self.notice_epoch,last_feedback:None,cancel_requested:true,
        });
    }
    fn sync_submission_feedback(&mut self,cx:&mut Cx,s:&RoboticsSnapshot) {
        let Some(submission)=self.recent_submissions.get_mut(&self.section) else{return;};
        if submission.context!=self.selections {return;}
        if submission.job_id.is_none() {
            let expected=serde_json::to_value(&submission.request).ok();
            submission.job_id=s.jobs.values().filter(|job|job.generation>submission.generation_floor
                && serde_json::to_value(&job.request).ok()==expected).min_by_key(|job|job.generation).map(|job|job.id.clone());
        }
        let feedback=submission.job_id.as_ref().and_then(|id|s.jobs.get(id)).map(|job| {
            if submission.cancel_requested && !job.phase.terminal() {
                (format!("{} · {}\n{}",submitted_operation_title(job.request.operation,self.en),
                    if self.en {"Cancellation requested · awaiting runtime terminal confirmation"}else{"取消已请求 · 等待运行端确认终态"},short_id(&job.id)),false)
            }else{submitted_job_feedback(job,s,self.en)}
        })
            .unwrap_or_else(||(format!("{} · {}",submitted_operation_title(submission.request.operation,self.en),
                if self.en {"Awaiting a matching job receipt; outcome unconfirmed"}else{"等待匹配作业回执 · 结果尚未确认"}),false));
        if self.notice_epoch!=submission.notice_epoch && !self.notice.is_empty() {return;}
        if submission.last_feedback.as_ref()!=Some(&feedback) || self.notice.is_empty() {
            submission.last_feedback=Some(feedback.clone());
            self.notice=feedback.0;self.notice_error=feedback.1;
            self.toast_until=None;self.last_toast.clear();
            self.root.tooltip(cx,ids!(robotics_toast)).hide(cx);
        }
    }
    fn close_compact_drawer(&self,cx:&mut Cx) {
        if self.root.area().clipped_rect(cx).size.x<1152. {self.root.widget(cx,ids!(robotics_drawer)).set_visible(cx,false);}
    }
    fn sync_field_groups(&self,cx:&mut Cx,s:&RoboticsSnapshot) {
        if !matches!(self.section,Section::Task|Section::Skill|Section::Agent|Section::Orchestration|Section::Device|Section::Scene) {return;}
        let existing=self.selected_record(s).is_some();
        let form=self.root.widget(cx,ids!(robotics_form));let advanced=self.root.widget(cx,ids!(robotics_advanced));
        for key in ["id","name","description"] {
            let id=LiveId::from_str(&format!("robotics_field_row_{key}"));
            let target=if existing {&advanced}else{&form};
            if target.borrow::<View>().is_some_and(|view|view.children.iter().any(|(child,_)|*child==id)) {continue;}
            let row=self.root.widget(cx,&[id]);if row.is_empty(){continue;}
            for parent in [&form,&advanced] {if let Some(mut view)=parent.borrow_mut::<View>() {view.children.retain(|(child,_)|*child!=id);}}
            if let Some(mut view)=target.borrow_mut::<View>() {
                let at=if existing {view.children.len()}else{view.children.iter().position(|(id,_)|*id==live_id!(robotics_field_row_device)||*id==live_id!(robotics_advanced_toggle)).unwrap_or(view.children.len())};
                view.children.insert(at,(id,row));
            }
            cx.widget_tree_mark_dirty(target.widget_uid());
        }
        if self.section==Section::Skill {
            if let Some(skill)=self.selected(Kind::Skill).and_then(|r|s.resources.skill_instances.get(&r.key())) {
                let status=format!("{} · v{} · {}",skill.meta.name,skill.meta.reference.version,
                    if s.loaded_skills.contains_key(&skill.meta.reference.key()) {self.tr("资源已加载", "Resources loaded")}
                    else if s.resources.skill_is_enabled(&skill.meta.reference) {self.tr("已启用 · 待加载", "Enabled · awaiting resources")}
                    else {self.tr("未启用", "Disabled")});
                self.root.label(cx,ids!(robotics_assembly_status)).set_text(cx,&status);
            }
        }
        if self.section==Section::Orchestration {
            let id=live_id!(robotics_assembly_sequence_help);
            let details=self.root.widget(cx,ids!(robotics_details_group));
            if !details.borrow::<View>().is_some_and(|view|view.children.iter().any(|(child,_)|*child==id)) {
                let help=self.root.widget(cx,&[id]);
                if !help.is_empty() {
                    if let Some(mut view)=form.borrow_mut::<View>() {view.children.retain(|(child,_)|*child!=id);}
                    Self::append(cx,&details,"robotics_assembly_sequence_help",help);
                }
            }
        }
    }
    fn business_job<'a>(&self,s:&'a RoboticsSnapshot)->Option<&'a JobRecord> {
        s.jobs.values().filter(|job|job.request.scene==self.selected(Kind::Scene) && match self.section {
            Section::Agent=>matches!(job.request.operation,JobOperation::TestAgent|JobOperation::ValidateAgent)
                && job.request.agent.is_some() && job.request.agent==self.selected(Kind::Agent) && job.request.task==self.selected(Kind::Task),
            Section::Orchestration=>matches!(job.request.operation,JobOperation::RunOrchestration|JobOperation::ValidateOrchestration)
                && job.request.orchestration.is_some() && job.request.orchestration==self.selected(Kind::Orchestration),
            _=>false,
        }).max_by_key(|job|job.generation)
    }
    fn sync_business_panel(&mut self,cx:&mut Cx,s:&RoboticsSnapshot) {
        let visible=self.lab==Lab::Assembly && matches!(self.section,Section::Agent|Section::Orchestration);
        self.root.widget(cx,ids!(robotics_workflow_panel)).set_visible(cx,visible);
        if !visible {return;}
        self.root.widget(cx,ids!(robotics_workflow_body)).set_visible(cx,self.workflow_panel_open);
        let job=self.business_job(s);
        self.root.button(cx,ids!(robotics_workflow_toggle)).set_text(cx,if job.is_some_and(|job|!job.phase.terminal()) {
            self.tr("本次执行", "Current execution")
        }else{self.tr("最近执行 / 实测结果", "Latest execution / measurements")});
        let summary=job.map(|job|format!("{} · {}\n{}",short_id(&job.id),
            if matches!(job.request.operation,JobOperation::ValidateAgent|JobOperation::ValidateOrchestration) {
                self.tr("配置校验 · 业务尚未执行", "Configuration validation · business not executed")
            }else{assembly::outcome(job,self.en)},
            if job.request.operation==JobOperation::TestAgent {
                format!("{}\n{}",if job.phase.terminal() {self.tr("该作业结果 · 不改变当前现场", "Job result · current scene unchanged")}else{self.tr("该作业观测", "Job observations")},agent_measurement_summary(job,self.en))
            }else{self.tr("该作业结果 · 不改变当前现场", "Job result · current scene unchanged").into()}))
            .unwrap_or_else(||self.tr("当前配置尚无调用或测量结果。", "No call or measurement for this configuration yet.").into());
        self.root.label(cx,ids!(robotics_workflow_summary)).set_text(cx,&summary);
        self.root.label(cx,ids!(robotics_assembly_report)).set_text(cx,&summary);
        if self.section!=Section::Orchestration {self.root.widget(cx,ids!(robotics_sequence_nodes)).set_visible(cx,false);return;}
        self.root.widget(cx,ids!(robotics_sequence_nodes)).set_visible(cx,true);
        let steps:Vec<OrchestrationStep>=self.parse("steps").unwrap_or_default();
        self.selected_step=self.selected_step.min(steps.len().saturating_sub(1));
        for index in 0..steps.len() {
            self.root.widget(cx,&[LiveId::from_str(&format!("assembly_step_editor_{index}"))]).set_visible(cx,index==self.selected_step);
        }
        let signature=format!("{}|{:?}|{}|{}",self.input("steps"),job.map(|job|(&job.id,&job.phase,&job.evidence)),self.selected_step,self.en);
        if signature==self.sequence_node_signature {return;}
        self.sequence_node_signature=signature;self.sequence_nodes.clear();
        let parent=self.root.widget(cx,ids!(robotics_sequence_nodes));
        if let Some(mut view)=parent.borrow_mut::<View>() {view.children.clear();}
        for (index,step) in steps.iter().enumerate() {
            let name=s.resources.skill_instances.get(&step.skill.key()).map(|skill|skill.meta.name.as_str()).unwrap_or("Missing skill");
            let measured=job.and_then(|job|job.evidence["steps"].as_array()).and_then(|rows|rows.get(index));
            let state=match measured.and_then(|row|row["evidence"]["assessment"]["success"].as_bool()) {
                Some(true)=>self.tr("实测成功", "Measured success"),Some(false)=>self.tr("实测未达标", "Measured unmet"),
                None if measured.is_some()=>self.tr("已有回执 · 未评估", "Receipt · unassessed"),
                _=>self.tr("待执行", "Pending"),
            };
            let node=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Disclosure{width:Fill}});WidgetRef::script_from_value(vm,value)});
            node.set_text(cx,&format!("{} → {} · {}",index+1,name,state));
            Self::append(cx,&parent,&format!("robotics_sequence_node_{index}"),node.clone());self.sequence_nodes.push((node,index));
        }
        self.theme=None;
    }
    fn apply_toolbar(&mut self,cx:&mut Cx,width:f64) {
        let narrow=width>0. && width<640.;
        if self.toolbar_narrow==Some(narrow) {return;}
        self.toolbar_narrow=Some(narrow);
        let mut toolbar=self.root.widget(cx,ids!(robotics_toolbar));
        let mut right=self.root.widget(cx,ids!(robotics_toolbar_right));
        let flow=if narrow {Flow::Down}else{Flow::right()};
        script_apply_eval!(cx,toolbar,{flow:#(flow)});
        if narrow {script_apply_eval!(cx,right,{width:mod.prelude.widgets.Fill});}
        else {script_apply_eval!(cx,right,{width:mod.prelude.widgets.Fit});}
    }
    fn restore_control_selection(&self,cx:&mut Cx) {
        for (button,section) in &self.steps {
            let mut button=button.clone();let on=if *section==self.section {1.}else{0.};
            script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
        for (index,(button,_)) in self.fold_widgets.iter().enumerate() {
            let mut button=button.clone();let on=if self.folds.get(&self.section).is_some_and(|state|state[index]) {1.}else{0.};
            script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
        for (button,reference) in &self.rows {
            let mut button=button.clone();let on=if self.selected(self.section.resource()).as_ref()==Some(reference) {1.}else{0.};
            script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
        for (button,index) in &self.sequence_nodes {
            let mut button=button.clone();let on=if *index==self.selected_step {1.}else{0.};
            script_apply_eval!(cx,button,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
        }
    }
    fn advanced_field(section: Section, key: &str) -> bool {
        matches!(key, "id"|"release_id"|"instance_id"|"call_schema"|"contract"|"configuration"|"layout"|"props"|
            "preconditions"|"observables"|"recipe"|"episode_selection"|"tools"|"rules"|"bindings"|"template"|"native_operation"|
            "microbatch_size"|"seed"|"credential_env"|"provider"|"system_prompt"|"command")
            || (key=="path" && section!=Section::Data)
            || (key=="steps" && section==Section::Orchestration)
    }
    fn mount_fold(&mut self, cx: &mut Cx, parent: &WidgetRef, index: usize, id: &str, title: &str, content: WidgetRef) {
        let button=cx.with_vm(|vm| {
            let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Disclosure{width:Fill}});
            WidgetRef::script_from_value(vm,value)
        });
        let open=self.folds.get(&self.section).is_some_and(|state|state[index]);
        button.set_text(cx,&format!("{} {title}",if open {"▾"}else{"▸"}));
        Self::append(cx,parent,&format!("{id}_toggle"),button.clone());
        content.set_visible(cx,open);
        Self::append(cx,parent,id,content.clone());
        self.fold_widgets.push((button,content));
    }
    fn build_steps(&mut self, cx: &mut Cx) {
        let parent=self.root.widget(cx,ids!(robotics_steps));
        if let Some(mut view)=parent.borrow_mut::<View>() {view.children.clear();}
        self.steps.clear();
        for (index,section) in self.sections().iter().copied().enumerate() {
            let widget=cx.with_vm(|vm| {
                let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.WorkspaceTab{width:Fit padding:Inset{left:6 right:6 top:0 bottom:0}}});
                WidgetRef::script_from_value(vm,value)
            });
            let label=match section {
                Section::Task=>self.tr("任务","Task setup"), Section::Capture=>self.tr("采集","Capture"),
                Section::Train=>"ACT",Section::Rl=>"RL",Section::Data=>self.tr("数据","Data"),
                Section::Models=>self.tr("模型 / 测试","Models / test"),Section::Device=>self.tr("本体","Body"),
                Section::Scene=>self.tr("场景","Scene"),Section::Skill=>self.tr("能力","Skills"),
                Section::Agent=>"Agent",Section::Orchestration=>self.tr("编排","Sequence"),
            };
            widget.set_text(cx,label);
            let on=if section==self.section {1.}else{0.};
            let mut styled=widget.clone();
            script_apply_eval!(cx,styled,{draw_bg+:{on:#(on)} draw_text+:{on:#(on)}});
            Self::append(cx,&parent,&format!("robotics_step_{index}"),widget.clone());
            self.steps.push((widget,section));
        }
    }
    fn job_title(&self, s: &RoboticsSnapshot, job: &JobRecord) -> String {
        job.request.task.as_ref().and_then(|r|s.resources.tasks.get(&r.key()))
            .map(|t|format!("{} · {:?}",t.meta.name,job.request.operation))
            .unwrap_or_else(||format!("{:?}",job.request.operation))
    }
    fn restore_workflow(&mut self, native: bool) {
        if self.lab!=Lab::Training || native==self.workflow_native {return;}
        self.workflow_selections.insert(self.workflow_native,self.selections.clone());
        self.selections=self.workflow_selections.get(&native).cloned().unwrap_or_default();
        self.workflow_native=native;
        self.selected_episode=None;
        self.episode_signature.clear();
    }
    fn training_record_visible(&self, kind: Kind, reference: &ResourceRef, s: &RoboticsSnapshot) -> bool {
        if self.lab!=Lab::Training {return true;}
        let task=self.selected(Kind::Task).and_then(|r|s.resources.tasks.get(&r.key()));
        match kind {
            Kind::Task=>s.resources.tasks.get(&reference.key()).is_none_or(|candidate| {
                self.section==Section::Task || locomotion_task(candidate)==self.workflow_native
            }),
            Kind::Model=>s.resources.models.get(&reference.key()).is_none_or(|model| {
                task.is_none_or(|task|task.contract.incompatibilities(&model.contract).is_empty())
                    && matches!(model.contract.robot_profile.as_str(),"zealot-g1-stand23"|"zealot-g1-walk23"|"zealot-g1-walk23-straight")==self.workflow_native
            }),
            Kind::Dataset=>s.resources.datasets.get(&reference.key()).is_none_or(|data| {
                task.is_none_or(|task|data.task==task.meta.reference && task.contract.incompatibilities(&data.contract).is_empty())
            }),
            _=>true,
        }
    }
    fn select(&mut self, kind: Kind, reference: ResourceRef, s: &RoboticsSnapshot) {
        if kind==Kind::Task {
            if let Some(previous)=self.selected(Kind::Task).filter(|previous|*previous!=reference) {
                self.task_selections.insert(previous.key(),self.selections.clone());
                if self.built {
                    self.task_drafts.insert((self.section,previous.key()),self.fields.iter().map(|(key,widget)|(key.clone(),widget.text())).collect());
                }
            }
            if let Some(task)=s.resources.tasks.get(&reference.key()) {
                self.restore_workflow(locomotion_task(task));
                let stored=self.task_selections.get(&reference.key());
                for target in [Kind::Model,Kind::Dataset] {
                    if let Some(selected)=stored.and_then(|stored|stored.get(&target)) {
                        self.selections.insert(target,selected.clone());
                    } else {
                        let compatible=self.selected(target).is_none_or(|selected|match target {
                            Kind::Model=>s.resources.models.get(&selected.key()).is_some_and(|model|task.contract.incompatibilities(&model.contract).is_empty()),
                            Kind::Dataset=>s.resources.datasets.get(&selected.key()).is_some_and(|data|data.task==reference),
                            _=>true,
                        });
                        if !compatible {self.selections.remove(&target);}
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
    fn append(cx: &mut Cx, parent: &WidgetRef, id: &str, child: WidgetRef) {
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.push((LiveId::from_str(id), child));
        }
        cx.widget_tree_mark_dirty(parent.widget_uid());
        parent.redraw(cx);
    }
    fn label(cx: &mut Cx, parent: &WidgetRef, id: &str, text: &str, caption: bool) -> WidgetRef {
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
            let draft:BTreeMap<_,_>=self.fields.iter().map(|(k,v)|(k.clone(),v.text())).collect();
            if let Some(task)=self.selected(Kind::Task) {
                self.task_drafts.insert((self.section,task.key()),draft.clone());
            }
            self.drafts.insert(self.section,draft);
        }
    }
    fn set_field(&self, cx: &mut Cx, key: &str, value: impl ToString) {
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
                field("id", "稳定 ID", "Stable ID", ""),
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
                    field("device", "推理设备 cpu / cuda", "Inference device cpu / cuda", "cpu"),
                    field("n_action_steps", "每次推理执行步数（留空沿用来源）", "Execution horizon (blank uses source)", ""),
                    document(
                    "arguments",
                    "类型化调用参数",
                    "Typed invocation arguments",
                    json!({"side":"left","translation":[0.0,0.0,0.0],"rotation":[0.0,0.0,0.0]}),
                )]);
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
                field("id", "导入数据稳定 ID", "Imported dataset ID", ""),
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
                field("batch_size", "有效批量", "Effective batch size", 4),
                field(
                    "microbatch_size",
                    "微批量（梯度累积；≤有效批量）",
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
                field("id", "导入模型稳定 ID", "Imported model ID", ""),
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
                    "开始 ACT 训练",
                    "Start ACT training",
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
                (Command::EditTask, "编辑任务", "Edit task", false),
            ],
            Section::Models => vec![
                (Command::PrepareTaskInitialState, "准备任务初态（首个样例）", "Prepare task initial state (first example)", false),
                (
                    Command::Job(JobOperation::TestModel),
                    "批量测试固定模型",
                    "Batch test pinned model",
                    true,
                ),
                (Command::Job(JobOperation::TestModel), "测试所选模型", "Test selected model", false),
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
                (Command::Save, "导入模型记录", "Import model record", false),
                (
                    Command::EditTask,
                    "编辑验收任务版本",
                    "Edit task acceptance version",
                    false,
                ),
            ],
            Section::Skill => vec![
                (Command::PrepareTaskInitialState, "准备任务初态（首个样例）", "Prepare task initial state (first example)", false),
                (
                    Command::Save,
                    "添加能力 / 保存新修订",
                    "Add skill / save revision",
                    true,
                ),
                (Command::Save, "保存能力配置修订", "Save skill configuration revision", false),
                (Command::Job(JobOperation::LoadModel), "加载所选模型", "Load selected model", false),
                (Command::Job(JobOperation::UnloadModel), "卸载所选模型", "Unload selected model", false),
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
                (Command::ValidateOrchestration,"校验编排","Validate orchestration",false),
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
        if self.layout_section!=Some(self.section) {
            self.layout_section=Some(self.section);
            if matches!(self.section,Section::Capture|Section::Train|Section::Rl|Section::Models) {
                self.root.drop_down(cx,ids!(robotics_layout)).set_selected_item(cx,0);
                self.root.drop_down(cx,ids!(robotics_single_camera)).set_selected_item(cx,0);
            }
        }
        if self.section == Section::Models {
            self.diagnostic_episodes.clear();
        }
        let parent = self.form(cx);
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear();
        }
        let timeline=self.root.widget(cx,ids!(robotics_timeline));
        timeline.set_visible(cx,self.section==Section::Data);
        if let Some(mut view)=timeline.borrow_mut::<View>() {view.children.clear();}
        self.fold_widgets.clear();
        let advanced = self.column(cx);
        let details_parent = self.column(cx);
        let more = self.column(cx);
        let task_examples=if self.section==Section::Task {
            let group=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down spacing:6}});WidgetRef::script_from_value(vm,value)});
            Self::append(cx,&more,"robotics_task_examples",group.clone());Some(group)
        }else{None};
        self.build_steps(cx);
        self.build_training_workflow(cx, &parent);
        let mut workflow_details=Self::label(cx, &details_parent, "robotics_training_workflow_details", "", true);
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
                if self.section==Section::Rl && kind==Kind::Model {self.tr("训练来源 / 测试模型版本", "Training source / test model version")}else{kind.title(self.en)},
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
            let diagnostic=self.column(cx);
            Self::append(cx,&parent,"robotics_model_diagnostic",diagnostic.clone());
            let fixed=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* CheckBox{width:Fill height:30 draw_text+:{text_style:mod.widgets.robotics.Text{font_size:12.0}}}});WidgetRef::script_from_value(vm,value)});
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
            let resume=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* CheckBox{width:Fill height:30 draw_text+:{text_style:mod.widgets.robotics.Text{font_size:12.0}}}});WidgetRef::script_from_value(vm,value)});
            resume
                .as_check_box()
                .set_text(self.tr("从所选模型完整续训", "Fully resume from the selected model"));
            Self::append(cx, &parent, "robotics_full_resume", resume);
            Self::label(cx, &parent, "robotics_resume_source", "", true);
            Self::label(cx,&advanced,"robotics_training_device_help",self.tr("Auto 按实际可用性依次选择 CUDA、MPS、CPU；实际设备见作业报告。完整续训还会核对源设备、优化器 / RNG、配方与发布数据。","Auto selects available CUDA, MPS, then CPU; the job report records the actual device. Full continuation also checks source device, optimizer/RNG, recipe and released data."),true);
        }
        if matches!(self.section, Section::Capture | Section::Models | Section::Task | Section::Rl | Section::Skill) {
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
            if self.section==Section::Data && f.key=="frame" {
                Self::label(cx,&timeline,"robotics_timeline_label",self.tr("帧", "Frame"),true);
                let label=self.root.widget(cx,ids!(robotics_timeline_label));
                let mut label=label.clone();script_apply_eval!(cx,label,{width:mod.prelude.widgets.Fit max_lines:1});
                let widget=cx.with_vm(|vm| {let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{width:72}});WidgetRef::script_from_value(vm,value)});
                widget.set_text(cx,&f.initial);Self::append(cx,&timeline,"robotics_field_frame",widget.clone());self.fields.insert("frame".into(),widget);
                continue;
            }
            let row = self.column(cx);
            // New IDs are required by the existing resource contract. Keep the
            // blank required field in the main form until its draft has a value.
            let target = if (self.section==Section::Data && matches!(f.key,"id"|"path"|"title"|"release_id"))
                || (self.section==Section::Models && matches!(f.key,"id"|"path")) {&more}
                else if Self::advanced_field(self.section, f.key) && !(f.key=="id" && f.initial.trim().is_empty()) { &advanced } else { &parent };
            Self::append(cx, target, &format!("robotics_field_row_{}", f.key), row.clone());
            Self::label(
                cx,
                &row,
                &format!("robotics_label_{}", f.key),
                if self.en { f.en } else { f.zh },
                false,
            );
            let widget=cx.with_vm(|vm|{let value=if f.multiline{script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{width:Fill height:96 is_multiline:true}})}else{script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{width:Fill}})};WidgetRef::script_from_value(vm,value)});
            widget.set_text(cx, &f.initial);
            if f.key == "rl_mode" {
                widget.set_visible(cx,false);
                let mode=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Pick{width:Fill}});WidgetRef::script_from_value(vm,value)});
                mode.as_drop_down().set_labels(cx,if self.en {vec!["Fresh · no source weights", "Warm start · selected weights", "Resume optimizer · new episodes"]}else{vec!["全新训练 · 不使用来源权重", "权重初始化 · 所选模型", "优化器续训 · 新物理回合"]}.into_iter().map(String::from).collect());
                Self::append(cx,&row,"robotics_rl_initialization",mode);
                Self::label(cx,&row,"robotics_rl_training_source","",true);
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
            let widget=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* CheckBox{width:Fill height:30 draw_text+:{text_style:mod.widgets.robotics.Text{font_size:12.0}}}});WidgetRef::script_from_value(vm,value)});
            widget.as_check_box().set_text(self.tr(
                "测试每回合显式初始化场景",
                "Initialize scene for each test episode",
            ));
            widget
                .as_check_box()
                .set_active(cx, self.reset_before_test, Animate::No);
            Self::append(cx, &parent, "robotics_reset_before_test", widget);
        }
        if self.section==Section::Rl {
            self.root.widget(cx,ids!(robotics_field_row_device)).set_visible(cx,false);
            Self::label(cx,&parent,"robotics_native_device_status",self.tr("WebGPU · 自动选择 GPU", "WebGPU · automatic GPU selection"),true);
        }
        self.assembly_build(cx, &parent);
        let mut action_reasons=Self::label(cx,&details_parent,"robotics_action_reasons","",true);
        script_apply_eval!(cx,action_reasons,{max_lines:0});
        Self::label(cx, &details_parent, "robotics_context_help", self.help(), true);
        for (index, (command, zh, en, primary)) in self.commands().into_iter().enumerate() {
            let widget = if primary {
                self.root.widget(cx, ids!(robotics_primary))
            } else {
                cx.with_vm(|vm| {
                    let value = if matches!(command,Command::SeekFrame(_)) {script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Action{width:Fit}})}else{script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Action{width:Fill}})};
                    WidgetRef::script_from_value(vm, value)
                })
            };
            widget.set_text(cx, self.tr(zh, en));
            if let Command::SeekFrame(delta)=command {
                widget.set_text(cx,match delta {-1=>"‹",1=>"›",_=>self.tr("定位","Go")});
                if let Some(mut button)=widget.borrow_mut::<Button>() {button.description=self.tr(zh,en).into();}
            }
            if !primary {
                let command_parent=if matches!(&command,Command::SeekFrame(_)) {&timeline}
                else if matches!(&command,Command::New|Command::Example(_)|Command::Template(_)|Command::DevicePreset(_)) {
                    task_examples.as_ref().unwrap_or(&more)
                } else if matches!(&command, Command::SetExecutionHorizon(_)|Command::EditTask|Command::EditScene|Command::Save|Command::Job(JobOperation::PublishDataset)) {
                    &more
                } else { &parent };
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
        self.mount_fold(cx, &parent, 0, "robotics_advanced", if matches!(self.section,Section::Task|Section::Skill|Section::Device|Section::Scene|Section::Agent|Section::Orchestration) {self.tr("配置编辑 / 高级设置", "Edit configuration / advanced")}else{self.tr("高级设置", "Advanced settings")}, advanced);
        self.mount_fold(cx, &parent, 1, "robotics_more", if self.section==Section::Data {self.tr("导入 / 发布", "Import / publish")}
            else if self.section==Section::Models {self.tr("导入 / 其他操作", "Import / other actions")}
            else {self.tr("新建 / 导入 / 其他操作", "Create / import / more actions")}, more);
        self.mount_fold(cx, &parent, 2, "robotics_details_group", self.tr("详情与历史", "Details and history"), details_parent);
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
        self.root.view(cx,ids!(robotics_form_scroll)).set_scroll_pos(cx,dvec2(0.,0.));
        self.update_module_menu(cx);
        self.row_signature.clear();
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
        Section::Models=>self.tr("验收取所选任务版本。运行模型仅单次当前世界；ACT 多回合测试只在训练页明确勾选每回合初始化后执行。诊断模型仍限单一来源回合；不沿用旧基准结论。","Acceptance uses the selected task version. Run model executes once in the current world. Multi-episode ACT testing requires explicit per-episode initialization in Training. Diagnostic models remain single-source-episode only; no inherited benchmark claim."),
        _=>self.tr("输入固定版本；后台作业在切页后继续。进度、设备与结果由服务快照确认。","Inputs are pinned versions. Jobs continue when hidden. Service snapshots confirm progress, device and results."),
    }
    }
    fn localize(&self, cx: &mut Cx) {
        for (title,focus,zh,en) in [
            (ids!(robotics_head_title) as &[LiveId],ids!(robotics_head_focus) as &[LiveId],"头部 RGB","Head RGB"),
            (ids!(robotics_left_title),ids!(robotics_left_focus),"左腕 RGB","Left wrist RGB"),
            (ids!(robotics_right_title),ids!(robotics_right_focus),"右腕 RGB","Right wrist RGB"),
        ] {self.root.widget(cx,title).set_text(cx,self.tr(zh,en));self.root.widget(cx,focus).set_text(cx,self.tr(zh,en));}
        self.root.text_input(cx,ids!(robotics_search)).set_empty_text(cx,self.tr("搜索", "Search").into());
        self.root.button(cx,ids!(robotics_load_scene)).set_text(cx,self.tr("加载所选场景","Load selected scene"));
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
                    "Scene priority",
                    "Three cameras left",
                    "Camera comparison",
                    "Single view",
                ]
            } else {
                vec!["场景优先", "三摄在左", "三摄比较", "单视图"]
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
        let visible: BTreeMap<Kind, Vec<ResourceMeta>>=Kind::ALL.into_iter().map(|kind| {
            (kind,kind.records(s).into_iter().filter(|meta|self.training_record_visible(kind,&meta.reference,s)).collect())
        }).collect();
        for (kind, picker) in &mut self.pickers {
            let records = Self::assembly_records(self.lab, self.section, &self.selections, *kind, s, visible[kind].clone());
            let labels = std::iter::once(if self.en {
                "Select…".to_owned()
            } else {
                "请选择…".to_owned()
            })
            .chain(
                resource_picker_labels(&records),
            )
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
        self.remember();self.close_compact_drawer(cx);
        self.layouts.insert(self.section,(self.root.drop_down(cx,ids!(robotics_layout)).selected_item(),self.root.drop_down(cx,ids!(robotics_single_camera)).selected_item()));
        match section {
            Section::Rl=>self.restore_workflow(true),
            Section::Capture|Section::Data|Section::Train=>self.restore_workflow(false),
            _=>{},
        }
        self.pending_selection = None;
        self.section = section;
        self.clear_feedback(cx);
        let (mode,single)=if matches!(section,Section::Capture|Section::Train|Section::Rl|Section::Models) {(0,0)}else{self.layouts.get(&section).copied().unwrap_or((0,0))};
        self.root.drop_down(cx,ids!(robotics_layout)).set_selected_item(cx,mode);
        self.root.drop_down(cx,ids!(robotics_single_camera)).set_selected_item(cx,single);
        self.build(cx, s);
        if let Some(task)=self.selected(Kind::Task) {
            if let Some(draft)=self.task_drafts.get(&(section,task.key())) {
                for (key,value) in draft {self.set_field(cx,key,value);}
            } else if matches!(section,Section::Task|Section::Rl) {
                self.inspect(cx,s);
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
    fn inspect(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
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
        self.row_signature.clear();
    }
    fn resource_rows(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let kind = self.section.resource();
        let query = self
            .root
            .text_input(cx, ids!(robotics_search))
            .text()
            .to_lowercase();
        let records:Vec<_> = kind.records(s).into_iter().filter(|meta|self.training_record_visible(kind,&meta.reference,s)).collect();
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
        let id = self.input("id").trim().to_owned();
        let name = self.input("name").trim().to_owned();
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
                Ok(RoboticsIntent::SaveScene(SceneDefinition {
                    meta: self.version_meta(s, Kind::Scene)?,
                    principal_device: device,
                    contract: definition.contract.clone(),
                    layout: self.json("layout")?,
                    props: self.json("props")?,
                }))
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
                Ok(RoboticsIntent::SaveTask(TaskDefinition {
                    meta: self.version_meta(s, Kind::Task)?,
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
            if key.starts_with("assembly_") || key == "sequence_timeout" || key == "rl_mode" { continue; }
            let text = widget.text();
            let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
            parameters.insert(key.clone(), value);
        }
        Value::Object(parameters)
    }
    fn request(&self, operation: JobOperation) -> JobRequest {
        let native_rl = self.native_rl_model_context.as_ref().is_some_and(|(task, device)| {
            self.selected(Kind::Task).as_ref() == Some(task) && self.selected(Kind::Device).as_ref() == Some(device)
        });
        let mut parameters = if matches!(
            operation,
            JobOperation::ValidateOrchestration | JobOperation::RunOrchestration
        ) {
            self.assembly_sequence_parameters().unwrap_or_else(|_| json!({}))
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
        if native_rl || operation != JobOperation::LoadModel || self.input("n_action_steps").trim().is_empty() {
            parameters.as_object_mut().unwrap().remove("n_action_steps");
        }
        if operation == JobOperation::LoadModel && self.fixed_example_mode && !native_rl {
            parameters["fixed_example_mode"] = json!(true);
            if let Some(episode) = &self.diagnostic_episode {
                parameters["diagnostic_episode"] = json!(episode);
            }
        }
        if self.section==Section::Skill && matches!(operation,JobOperation::LoadModel|JobOperation::UnloadModel) {
            parameters.as_object_mut().unwrap().retain(|key,_|matches!(key.as_str(),"device"|"n_action_steps"|"fixed_example_mode"|"diagnostic_episode"));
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
            let values=parameters.as_object_mut().unwrap();
            for key in ["resume_mode","checkpoint","source_archive"] {values.remove(key);}
            // Dispatch is gated by rl_training_parameters; an invalid draft never
            // silently falls back to an old checkpoint in the serialized request.
            if let Ok(source)=self.rl_training_parameters() {values.extend(source);}
        }
        if operation == JobOperation::TrainAct {
            let values = parameters.as_object_mut().unwrap();
            values.remove("checkpoint");
            values.remove("resume_mode");
            if let Some((_, path)) = &self.full_resume_source {
                values.insert("checkpoint".into(), json!(path));
                values.insert("resume_mode".into(), json!("full"));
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
        if native_rl && matches!(operation, JobOperation::LoadModel | JobOperation::RunModel | JobOperation::TestModel) {
            for key in ["device", "n_action_steps", "fixed_example_mode", "diagnostic_episode", "diagnostic_source_episode"] {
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
            || (operation == TrainRl && self.rl_training_parameters().ok().is_some_and(|p|p.contains_key("checkpoint")) && self.rl_source.as_ref().is_some_and(|(model,_)|self.selected(Kind::Model).as_ref()==Some(&model.meta.reference))))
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
            let profile=task.configuration["profile"].as_str().unwrap_or(&task.contract.robot_profile);
            let Some((spec,walk))=native_specification(profile) else {
                return self.tr("原生任务验收配方未确认", "Native task evaluation specification unavailable").into();
            };
            let default_gate=if profile=="zealot-g1-stand23" {&spec["evaluation"]} else {&walk["promotion"]};
            let recorded_gate=self.selected(Kind::Model).and_then(|r|s.resources.models.get(&r.key()))
                .filter(|model|model.contract==task.contract)
                .map(|model|&model.provenance["native_job"]["config"]["native_reference"]["threshold"]);
            let gate=recorded_gate.filter(|gate|gate["seconds"].is_number()).unwrap_or(default_gate);
            let command=&task.configuration["command"];
            if !command.as_array().is_some_and(|values|values.len()==3 && values.iter().all(Value::is_number)) {
                return self.tr("原生任务缺少冻结目标速度；请核对任务版本。", "Native task has no pinned velocity command; inspect its saved version.").into();
            }
            return format!("{} · {} sim s\n{}: {} m/s · yaw {} rad/s\n{}",
                task.meta.name,gate["seconds"].as_f64().unwrap_or_default(),self.tr("目标速度", "Target velocity"),
                serde_json::to_string(&json!([command[0],command[1]])).unwrap_or_default(),command[2],
                if profile=="zealot-g1-stand23" {
                    self.tr("站立：速度 / 转向 / 倾斜 / 漂移实测；无跌倒或重置。", "Standing: measured velocity / yaw / tilt / drift; no falls or resets.")
                } else if profile=="zealot-g1-walk23-straight" {
                    self.tr("直行：原运动 / 力矩门禁及朝向 / 横向偏差联合判定。", "Straight walk: motion / torque gates plus heading / cross-track assessment.")
                } else {
                    self.tr("行走：实测运动跟踪与力矩门禁；无跌倒或重置。", "Walking: measured tracking and torque gates; no falls or resets.")
                });
        }
        let c = &task.conditions;
        format!("{} · {}: {} sim s · XY: {} mm\n{} {} mm · {} {} s · {} {} mm",
            self.tr("任务验收", "Task acceptance"),self.tr("时限", "Timeout"),c.timeout_sim_s,c.xy_tolerance_mm,
            self.tr("最低抬升", "Minimum lift"),c.minimum_lift_mm,
            self.tr("稳定", "Stable"),c.continuous_stable_s,
            self.tr("最大穿透", "Maximum penetration"),c.maximum_penetration_mm)
    }

    fn sync_task_conditions(&self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section==Section::Task {
            let native=self.selected(Kind::Task).and_then(|r|s.resources.tasks.get(&r.key())).is_some_and(locomotion_task);
            for key in ["timeout_sim_s","xy_tolerance_mm","minimum_lift_mm","continuous_stable_s","maximum_penetration_mm"] {
                self.root.widget(cx,&[LiveId::from_str(&format!("robotics_field_row_{key}"))]).set_visible(cx,!native);
            }
        }
        if matches!(self.section, Section::Capture | Section::Models | Section::Task | Section::Rl | Section::Skill) {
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
            matches!(metadata.provider.as_deref(), Some("act" | "lerobot-act"))
        }) || self
            .selected(Kind::Task)
            .and_then(|reference| s.resources.tasks.get(&reference.key()))
            .is_some_and(|task| task.contract.base_mode == BaseMode::Fixed);
        if act && (self.lab != Lab::Training || !self.reset_before_test) {
            return Some(self.tr("ACT 多回合测试须在训练页明确勾选“每回合初始化”；装配不隐式复位。","Multi-episode ACT testing requires explicit per-episode initialization in Training; Assembly does not reset implicitly.").into());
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
        self.selected(Kind::Task).and_then(|r| s.resources.tasks.get(&r.key()))
            .zip(self.selected(Kind::Device).and_then(|r| s.resources.devices.get(&r.key())))
            .is_some_and(|(task, device)| task.contract == device.contract
                && task.contract.base_mode == BaseMode::Floating
                && matches!(task.contract.robot_profile.as_str(), "zealot-g1-stand23" | "zealot-g1-walk23" | "zealot-g1-walk23-straight"))
    }
    fn sync_model_controls(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if !self.model_section() {
            return;
        }
        let selected = self.selected(Kind::Model);
        let native_rl = self.native_rl_task_selected(s);
        if native_rl && self.native_rl_model_context.is_none() && (self.act_model_draft.is_none()
            || self.diagnostic_model.as_ref().and_then(|r| s.resources.models.get(&r.key()))
                .is_some_and(|model| model.contract.base_mode == BaseMode::Fixed))
        {
            self.act_model_draft = Some(ActModelDraft { model:self.diagnostic_model.clone(),
                horizon:self.input("n_action_steps"), device:self.input("device"), fixed_example_mode:self.fixed_example_mode,
                diagnostic_episode:self.diagnostic_episode.clone() });
        }
        if selected != self.diagnostic_model {
            self.diagnostic_model = selected.clone();
            self.fixed_example_mode = false;
            self.diagnostic_episode = None;
            self.diagnostic_episodes.clear();
            self.set_field(cx, "n_action_steps", "");
        }
        if !native_rl && self.act_model_draft.as_ref().is_some_and(|draft| draft.model == selected) {
            let draft = self.act_model_draft.take().unwrap();
            self.set_field(cx, "n_action_steps", draft.horizon);
            self.set_field(cx, "device", draft.device);
            self.fixed_example_mode = draft.fixed_example_mode;
            self.diagnostic_episode = draft.diagnostic_episode;
        }
        self.native_rl_model_context = native_rl.then(|| (self.selected(Kind::Task).unwrap(), self.selected(Kind::Device).unwrap()));
        let metadata = self.model_metadata(s).unwrap_or_default();
        self.root.widget(cx,ids!(robotics_model_diagnostic)).set_visible(cx,!native_rl && metadata.diagnostic_only==Some(true));
        for path in [ids!(robotics_fixed_example_mode) as &[LiveId], ids!(robotics_diagnostic_episode_label),
            ids!(robotics_diagnostic_episode), ids!(robotics_diagnostic_notice), ids!(robotics_label_n_action_steps),
            ids!(robotics_field_row_n_action_steps), ids!(robotics_field_row_device), ids!(robotics_label_device)]
        {
            self.root.widget(cx, path).set_visible(cx, !native_rl);
        }
        for key in ["n_action_steps", "device"] {
            if let Some(field) = self.fields.get(key) { field.set_visible(cx, !native_rl); }
        }
        for action in &self.actions {
            if matches!(action.command, Command::SetExecutionHorizon(_)) {
                action.widget.set_visible(cx, !native_rl);
            } else if matches!(action.command, Command::PrepareFixedExample) {
                action.widget.set_visible(cx, !native_rl && self.fixed_example_visible(s));
            }
        }
        if native_rl {
            self.fixed_example_mode = false;
            self.diagnostic_episode = None;
            self.diagnostic_episodes.clear();
            self.set_field(cx, "n_action_steps", "");
            let profile = &s.resources.tasks[&self.selected(Kind::Task).unwrap().key()].contract.robot_profile;
            let scope = format!("{}: {}\n{}", self.tr("原生 RL 任务", "Native RL task"), profile,
                self.tr("按冻结 runner 与实际报告验收；ACT 执行分块和固定示例不适用。", "Assessment follows the frozen runner and actual reports; ACT chunks and fixed examples do not apply."));
            self.root.label(cx, ids!(robotics_model_scope)).set_text(cx, &scope);
            self.root.label(cx, ids!(robotics_diagnostic_notice)).set_text(cx, "");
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
        let scoped = !imported_unknown && !scope.is_null()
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
                    "批量须满足 1 ≤ 微批量 ≤ 有效批量 ≤ 256，且均为整数。",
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
                model.path.display(),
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
        if self.section!=Section::Rl {return;}
        let selected=self.selected(Kind::Model).and_then(|r|s.resources.models.get(&r.key()));
        if selected.map(|m|(&m.meta.reference,&m.path))==self.rl_source.as_ref().map(|(m,_)|(&m.meta.reference,&m.path)) {return;}
        self.rl_source=selected.map(|model| {
            let sidecar=model.path.with_extension("json");
            let metadata=std::fs::metadata(&sidecar).ok().filter(|m|m.len()<=1_048_576)
                .and_then(|_|std::fs::read(&sidecar).ok()).and_then(|bytes|serde_json::from_slice(&bytes).ok()).unwrap_or(Value::Null);
            (model.clone(),metadata)
        });
    }
    fn rl_mode(&self) -> String {
        let explicit=self.input("rl_mode");
        if !explicit.is_empty() {return explicit;}
        self.json("recipe").ok().and_then(|v|v["resume_mode"].as_str().map(String::from)).unwrap_or_else(||"fresh".into())
    }
    fn rl_training_parameters(&self) -> Result<serde_json::Map<String,Value>,String> {
        let fail=|zh,en|self.tr(zh,en).to_string();
        let recipe=self.json("recipe")?;
        let recipe=recipe.as_object().ok_or_else(||fail("RL 高级配方须为 JSON 对象。","RL advanced recipe must be a JSON object."))?;
        let mode=self.rl_mode();
        if !matches!(mode.as_str(),"fresh"|"warm_start"|"optimizer_resume_new_episodes") {
            return Err(fail("请选择全新训练、权重初始化或优化器续训；旧配方模式无效。","Choose fresh, warm start or optimizer continuation; the legacy recipe mode is invalid."));
        }
        let explicit=!self.input("rl_mode").is_empty();
        if explicit && recipe.get("resume_mode").is_some_and(|v|v.as_str()!=Some(mode.as_str())) {
            return Err(fail("训练方式与高级配方 resume_mode 冲突；请删除重复项或明确改为相同方式。","Training initialization conflicts with recipe resume_mode. Remove the duplicate or make both modes agree."));
        }
        let mut values=serde_json::Map::from_iter([("resume_mode".into(),json!(mode))]);
        if mode=="fresh" {
            if ["checkpoint","source_archive"].iter().any(|key|recipe.get(*key).is_some_and(|v|!v.is_null() && v.as_str()!=Some(""))) {
                return Err(fail("全新训练不能携带高级配方来源；请清除 checkpoint / source_archive 或明确选择续训方式。","Fresh training cannot consume recipe sources. Clear checkpoint / source_archive or explicitly choose a continuation mode."));
            }
            return Ok(values);
        }
        let selected=self.rl_source.as_ref().filter(|(m,_)|self.selected(Kind::Model).as_ref()==Some(&m.meta.reference));
        let legacy_checkpoint=recipe.get("checkpoint").and_then(Value::as_str).filter(|v|!v.is_empty());
        let legacy_archive=recipe.get("source_archive").and_then(Value::as_str).filter(|v|!v.is_empty());
        if explicit && selected.is_none() {
            return Err(fail("请选择训练来源模型的确切版本；选择版本不会自动加载或训练。","Select the exact training source model version. Selection does not load or train it."));
        }
        if let Some((model,_))=selected {
            if legacy_checkpoint.is_some_and(|path|PathBuf::from(path)!=model.path) {
                return Err(fail("所选训练来源与高级配方 checkpoint 不同；请清除重复来源后重试。","The selected source differs from recipe checkpoint. Clear the duplicate source before submitting."));
            }
            values.insert("checkpoint".into(),json!(model.path));
        } else if let Some(path)=legacy_checkpoint {values.insert("checkpoint".into(),json!(path));}
        if mode=="warm_start" {
            if !values.contains_key("checkpoint") {return Err(fail("权重初始化需要明确的模型来源。","Warm start requires an explicit source checkpoint."));}
            if legacy_archive.is_some() {return Err(fail("权重初始化不使用优化器存档；请清除高级配方 source_archive。","Warm start does not consume optimizer state. Clear recipe source_archive."));}
            return Ok(values);
        }
        let declared=selected.and_then(|(_,metadata)|metadata["training_archive"].as_str()).filter(|v|!v.is_empty());
        if let (Some(actual),Some(legacy))=(declared,legacy_archive) {
            if PathBuf::from(actual)!=PathBuf::from(legacy) {return Err(fail("所选模型的续训存档与高级配方 source_archive 冲突。","Selected model continuation archive conflicts with recipe source_archive."));}
        }
        // An explicit model choice must have a declared archive, not a guessed
        // sibling directory or an unrelated hand-written path. Legacy recipes
        // remain usable until the user explicitly switches initialization.
        let archive=if explicit {declared}else{declared.or(legacy_archive)}
            .ok_or_else(||fail("所选模型没有已提交的优化器存档；可改用权重初始化。","The source has no committed optimizer archive. Use warm start for weights only."))?;
        let manifest_path=PathBuf::from(archive).join("manifest.json");
        let manifest:Value=std::fs::metadata(&manifest_path).ok().filter(|m|m.len()<=65_536)
            .and_then(|_|std::fs::read(&manifest_path).ok()).and_then(|bytes|serde_json::from_slice(&bytes).ok())
            .ok_or_else(||fail("无法读取来源优化器存档；后端仍会校验完整存档、哈希和配方。","Cannot read the source optimizer archive. The backend also verifies the complete archive, hashes and recipe."))?;
        let seed=manifest["seed"].as_u64().filter(|v|*v<=u32::MAX as u64);
        let horizon=manifest["schedule_horizon"].as_u64().filter(|v|(1..=500).contains(v));
        let completed=manifest["completed_updates"].as_u64();
        let (Some(seed),Some(horizon),Some(completed))=(seed,horizon,completed) else {
            return Err(fail("续训存档缺少有效种子或计划计数。","Continuation archive lacks valid seed or schedule counters."));
        };
        let seeds=self.json("seeds")?;
        let requested_horizon=self.input("schedule_horizon").parse::<u64>().ok();
        let iterations=self.input("iterations").parse::<u64>().ok().filter(|v|(1..=500).contains(v));
        if seeds!=json!([seed]) || requested_horizon!=Some(horizon) || iterations.is_none_or(|n|completed.checked_add(n).is_none_or(|total|total>horizon)) {
            return Err(format!("{} seed={seed} · schedule_horizon={horizon} · completed={completed}",self.tr("优化器续训必须沿用原种子与计划终点，新增迭代不能超过剩余预算：","Optimizer continuation must retain the original seed and horizon, within its remaining update budget:")));
        }
        values.insert("source_archive".into(),json!(archive));
        Ok(values)
    }
    fn rl_training_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        if let Err(reason)=self.rl_training_parameters() {return Some(reason);}
        if self.rl_mode()!="fresh" {
            if let Some(model)=self.selected(Kind::Model).and_then(|r|s.resources.models.get(&r.key())) {
                if self.rl_source.as_ref().is_none_or(|(cached,_)|cached.path!=model.path || cached.meta.reference!=model.meta.reference) {
                    return Some(self.tr("训练来源已变化，请重新选择模型版本。","Training source changed. Select the model version again.").into());
                }
                if let Some(task)=self.selected(Kind::Task).and_then(|r|s.resources.tasks.get(&r.key())) {
                    if !task.contract.incompatibilities(&model.contract).is_empty() {
                        return Some(self.tr("训练来源模型与当前任务合同不兼容。","Training source model is incompatible with the current task contract.").into());
                    }
                }
            }
        }
        None
    }
    fn sync_rl_training_controls(&mut self, cx: &mut Cx) {
        if self.section!=Section::Rl {return;}
        let mode=self.rl_mode();
        let index=match mode.as_str(){"warm_start"=>1,"optimizer_resume_new_episodes"=>2,_=>0};
        let picker=self.root.drop_down(cx,ids!(robotics_rl_initialization));
        if picker.selected_item()!=index {picker.set_selected_item(cx,index);}
        let summary=if mode=="fresh" {self.tr("全新权重；上方模型仅用于测试，不作为训练底模。","Fresh weights. The model above is for testing and is not used as a training source.").into()}
            else if let Some((model,_))=self.rl_source.as_ref().filter(|(m,_)|self.selected(Kind::Model).as_ref()==Some(&m.meta.reference)) {
                format!("{} · {} v{}\n{}",self.tr("训练来源","Training source"),model.meta.name,model.meta.reference.version,model.path.file_name().unwrap_or_default().to_string_lossy())
            } else if self.input("rl_mode").is_empty() {self.tr("使用高级配方明确记录的训练来源；切换方式后需选择模型版本。","Using the source explicitly recorded in the advanced recipe. Selecting an initialization requires a model version.").into()}
            else {self.tr("请选择训练来源模型版本；仅选择不会加载或执行。","Select a training source model version. Selection does not load or execute it.").into()};
        self.root.label(cx,ids!(robotics_rl_training_source)).set_text(cx,&summary);
    }
    fn job_reason(&self, s: &RoboticsSnapshot, operation: JobOperation) -> Option<String> {
        if let Some(reason) = self.training_workflow_reason(s, operation) {
            return Some(reason);
        }
        if let Some(reason) = self.assembly_job_reason(s, operation) { return Some(reason); }
        let imported=self.selected(Kind::Scene).as_ref().and_then(|r|s.resources.scenes.get(&r.key())).is_some_and(|scene|scene.contract.robot_profile.starts_with("imported:"));
        if imported {return Some(self.tr("导入本体尚未完成仿真、采集和训练适配；可在机器人管理中预览和配置。","Imported robot adapters for simulation, capture and training are not qualified. Preview and configure it in Robots.").into());}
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
            if let Some(reason)=self.rl_training_reason(s) {return Some(reason);}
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
        Command::SetExecutionHorizon(steps)=>if self.model_metadata(s).is_some_and(|metadata|metadata.provider.as_deref()==Some("act")&&metadata.chunk_size.is_some_and(|chunk|*steps>=1&&*steps<=chunk)){None}else{Some(self.tr("来源元数据未确认 ACT chunk_size，无法设置此执行步数。","Source metadata does not confirm an ACT chunk_size that permits this horizon.").into())},
        Command::Job(op)=>self.job_reason(s,*op),Command::LoadScene=>self.job_reason(s,JobOperation::LoadScene),
        Command::Capture("start")if self.input("episodes").parse::<u64>().ok().is_none_or(|episodes|episodes<1)=>Some(self.tr("采集片段目标必须为正整数。","Capture episode target must be a positive integer.").into()),
        Command::Capture(action)=>self.job_reason(s,JobOperation::Collect).or_else(||{let active=s.jobs.values().any(|j|j.request.operation==JobOperation::Collect&&!j.phase.terminal()&&j.request.task==self.selected(Kind::Task));if *action=="start"&&active{Some(self.tr("当前任务已有活动采集；请使用片段控制。","This task already has an active capture session. Use episode controls.").into())}else if *action!="start"&&!active{Some(self.tr("没有当前任务的活动采集会话。","No active capture session for this task.").into())}else{None}}),
        Command::Skill(action)=>if matches!(*action,"enable"|"disable"){self.skill_activation_reason(s,*action=="enable")}else if *action=="pause"{self.native_reason(s,"pause").or_else(||if s.jobs.values().any(|job|job.request.skill==self.selected(Kind::Skill)&&!job.phase.terminal()){None}else{Some(self.tr("当前能力没有活动调用。","This skill has no active invocation.").into())})}else{self.job_reason(s,match *action{"load"=>JobOperation::LoadSkill,"unload"=>JobOperation::UnloadSkill,_=>JobOperation::InvokeSkill})},
        Command::Native(action)=>self.native_reason(s,action),Command::ValidateAgent|Command::CompileCondition=>self.job_reason(s,JobOperation::ValidateAgent),Command::ValidateOrchestration=>self.job_reason(s,JobOperation::ValidateOrchestration),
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
                    "{} {} ({:?})",
                    self.tr(
                        "请先停止或取消此任务，等待结束后再禁用：",
                        "Stop or cancel this job and wait for it to finish before disabling:"
                    ),
                    job.id,
                    job.phase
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
        matches!(self.section, Section::Models | Section::Skill) && self.selected(Kind::Task)
            .and_then(|r|s.resources.tasks.get(&r.key())).is_some_and(|task|
                task.contract.base_mode==BaseMode::Fixed && task.contract.robot_profile=="g1-23dof-rev-1-0-dex1-3cam-candidate-v1")
    }
    fn task_initial_state_reason(&self, s: &RoboticsSnapshot) -> Option<String> {
        if !self.task_initial_state_visible(s) {
            return Some(self.tr("仅已适配的固定 G1 木块任务可准备首个样例。", "Only adapted fixed G1 woodblock tasks support first-example preparation.").into());
        }
        let task=&s.resources.tasks[&self.selected(Kind::Task).unwrap().key()];
        let workflow=&task.configuration["workflow"];
        let variation=&workflow["collection"]["variation"];
        if workflow["template_id"]!="pick-place-left" || workflow["success"]["kind"]!="pick-place"
            || variation["position_jitter_m"].as_f64()!=Some(0.) || variation["yaw_jitter_rad"].as_f64()!=Some(0.)
            || task.configuration["native_operation"].as_str().is_some_and(|v|!v.is_empty())
        { return Some(self.tr("首例准备仅支持冻结的零抖动木块抓放任务。", "First-example preparation requires the frozen zero-jitter woodblock pick-place task.").into()); }
        let Some(scene)=s.resources.scenes.get(&task.scene.key()) else {
            return Some(self.tr("任务绑定场景版本不可用。", "The task's scene version is unavailable.").into());
        };
        if self.selected(Kind::Scene).as_ref()!=Some(&task.scene) || s.loaded_scene.as_ref()!=Some(&task.scene)
            || self.selected(Kind::Device).as_ref()!=Some(&scene.principal_device)
            || s.resources.devices.get(&scene.principal_device.key()).is_none_or(|d|d.contract!=task.contract)
            || scene.contract!=task.contract
        { return Some(self.tr("请加载任务绑定的同一场景与唯一机器人版本。", "Load the task's exact scene and principal robot versions.").into()); }
        if !s.loaded_models.is_empty() || !s.loaded_skills.is_empty() || !s.controller_owners.is_empty()
            || s.jobs.values().any(|j|!j.phase.terminal())
        { return Some(self.tr("请停止所有作业和控制，并卸载全部模型与能力后再准备初态。", "Stop all jobs/controllers and unload all models and skills before preparation.").into()); }
        self.job_reason(s,JobOperation::NativeOperation)
    }
    fn task_initial_state_request(&self) -> JobRequest {
        let mut request=self.request(JobOperation::NativeOperation);
        request.task=self.selected(Kind::Task);
        request.parameters=json!({"operation":"prepare_task_initial_state","confirmed_task_initial_state":true});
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
            let task=&s.resources.tasks[&self.selected(Kind::Task).unwrap().key()];
            let collection=&task.configuration["workflow"]["collection"];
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
        if self.section==Section::Orchestration {
            let (command,zh,en)=if self.frozen_draft_changed(s) {
                (Command::Save,"保存编排版本","Save orchestration version")
            } else if validation_receipt(s,&self.request(JobOperation::RunOrchestration)).is_some() {
                (Command::Job(JobOperation::RunOrchestration),"运行已校验编排","Run validated orchestration")
            } else {
                (Command::ValidateOrchestration,"校验编排","Validate orchestration")
            };
            let primary=self.root.widget(cx,ids!(robotics_primary));
            if let Some(action)=self.actions.iter_mut().find(|action|action.widget.widget_uid()==primary.widget_uid()) {action.command=command;}
            primary.set_text(cx,self.tr(zh,en));
            return;
        }
        if self.section==Section::Skill {
            let skill=self.selected(Kind::Skill).and_then(|r|s.resources.skill_instances.get(&r.key()));
            let unchanged=skill.is_some_and(|skill| {
                self.input("id")==skill.meta.reference.id && self.input("name")==skill.meta.name
                    && self.input("description")==skill.meta.description && self.json("arguments").ok().as_ref()==Some(&skill.arguments)
                    && self.selected(Kind::Model)==skill.model
                    && s.resources.skill_definitions.get(&skill.definition.key()).is_some_and(|definition|self.selected(Kind::Task).as_ref()==Some(&definition.task))
            });
            let (command,zh,en)=if !unchanged {
                (Command::Save,"保存能力配置修订","Save skill configuration revision")
            } else if self.selected(Kind::Scene)!=s.loaded_scene {
                (Command::Job(JobOperation::LoadScene),"加载所选场景","Load selected scene")
            } else if skill.and_then(|skill|skill.model.as_ref()).is_some_and(|model|!s.loaded_models.contains(model)) {
                (Command::Job(JobOperation::LoadModel),"加载所选模型","Load selected model")
            } else if !s.resources.skill_is_enabled(&skill.unwrap().meta.reference) {
                (Command::Skill("enable"),"启用能力","Enable skill")
            } else if !s.loaded_skills.contains_key(&skill.unwrap().meta.reference.key()) {
                (Command::Skill("load"),"加载能力资源","Load skill resources")
            } else {
                (Command::Skill("invoke"),"测试当前能力","Test current skill")
            };
            let primary=self.root.widget(cx,ids!(robotics_primary));
            if let Some(action)=self.actions.iter_mut().find(|a|a.widget.widget_uid()==primary.widget_uid()) {action.command=command;}
            primary.set_text(cx,self.tr(zh,en));
            return;
        }
        if self.section==Section::Models {
            let needs_scene=self.selected(Kind::Scene).is_some() && self.selected(Kind::Scene)!=s.loaded_scene;
            let needs_model=self.selected(Kind::Model).is_some_and(|r|!s.loaded_models.contains(&r));
            let (operation,zh,en)=if needs_scene {
                (JobOperation::LoadScene,"加载所选场景","Load selected scene")
            } else if needs_model || self.selected(Kind::Model).is_none() {
                (JobOperation::LoadModel,"加载所选模型","Load selected model")
            } else {
                (JobOperation::TestModel,"测试所选模型","Test selected model")
            };
            let primary=self.root.widget(cx,ids!(robotics_primary));
            if let Some(action)=self.actions.iter_mut().find(|a|a.widget.widget_uid()==primary.widget_uid()) {
                action.command=Command::Job(operation);
            }
            primary.set_text(cx,self.tr(zh,en));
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
    fn run_command(
        &mut self,
        cx: &mut Cx,
        backend: &mut dyn Backend,
        command: Command,
    ) -> Result<(), String> {
        self.notice_epoch=self.notice_epoch.wrapping_add(1);
        self.notice_error = false;
        let s = backend
            .robotics()
            .ok_or("Studio robotics service unavailable")?
            .clone();
        if let Some(reason) = self.command_reason(&s, &command) {
            return Err(reason);
        }
        self.clear_feedback(cx);
        if matches!(command,Command::Job(JobOperation::RunModel|JobOperation::TrainAct|JobOperation::TrainRl)|Command::Capture("start"|"resume")) {
            self.root.drop_down(cx,ids!(robotics_layout)).set_selected_item(cx,0);
            self.root.drop_down(cx,ids!(robotics_single_camera)).set_selected_item(cx,0);
            self.apply_layout(cx);
        }
        let intent = match command {
            Command::Assembly(action) => return self.assembly_action(cx, &s, action),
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
                if self.lab == Lab::Training {
                    self.remember();
                    let route = ReturnRoute {
                        lab: self.lab,
                        section: self.section,
                        selections: self.selections.clone(),
                        local_return: self.return_section,
                    };
                    self.navigate(
                        Lab::Assembly,
                        Section::Scene,
                        self.selections.clone(),
                        Some(route),
                        None,
                    );
                } else {
                    self.return_section = Some(self.section);
                    self.switch(cx, &s, Section::Scene);
                    self.inspect(cx, &s);
                }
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
                self.submit_job(backend,&s,request);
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
                self.submit_job(backend,&s,self.fixed_example_request());
                self.notice = self.tr("固定示例准备已提交；运行端将显式初始化场景，实际 ready 残差见报告。", "Fixed example preparation submitted; the runtime will explicitly initialize the scene. See the report for measured ready residuals.").into();
                return Ok(());
            }
            Command::PrepareTaskInitialState => {
                self.submit_job(backend,&s,self.task_initial_state_request());
                self.notice=self.tr("任务首例准备已提交；仅初始化，实测残差见报告。", "Task first-example preparation submitted; initialization only. See measured residuals in the report.").into();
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
            RoboticsIntent::SubmitJob(request)=>self.submit_job(backend,&s,request),
            other=>backend.dispatch(Intent::Robotics(other)),
        }
        self.notice = self
            .tr(
                "请求已提交；等待服务快照确认。",
                "Request submitted; awaiting service snapshot.",
            )
            .into();
        Ok(())
    }
    fn navigate(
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
            if lab == Lab::Training {
                "robotics_training_lab"
            } else {
                "robotics_assembly_lab"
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
            self.submit_job(backend,s,self.request(JobOperation::Collect));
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
            self.submit_job(backend,s,request);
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
        self.submit_job(backend,s,request);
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
        self.submit_job(backend,s,request);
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
        self.submit_job(backend,s,self.request(JobOperation::ValidateOrchestration));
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
                    let model = skill.model.as_ref().map(ResourceRef::key).unwrap_or_else(|| {
                        let native = s.resources.skill_definitions.get(&skill.definition.key())
                            .and_then(|definition| s.resources.tasks.get(&definition.task.key()))
                            .is_some_and(|task| task.configuration["native_operation"].as_str().is_some_and(|value| !value.is_empty()));
                        if native {
                            self.tr("原生动作无需模型", "Native operation requires no model").into()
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
                                "{:?} / {}",
                                j.phase,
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
                        "{:?} · {} · {}{}",
                        job.phase,
                        self.job_title(s, job),
                        short_id(&job.id),
                        if s.resources
                            .request_skill_refs(&job.request)
                            .iter()
                            .any(|r| s.resources.removed_skill_ids.contains(&r.id))
                        {
                            self.tr(" · 能力已移除", " · Skill removed")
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
                    "{}\n{:?} · {}\n{}\n{}",
                    j.id,
                    j.phase,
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
        if !matches!(job.request.operation, JobOperation::TrainAct | JobOperation::TrainRl)
            || !matches!(job.phase, JobPhase::Starting | JobPhase::Running)
        {
            return job.message.clone();
        }
        let Ok(progress) = serde_json::from_str::<Value>(&job.message) else {
            return job.message.clone();
        };
        let (Some(step), Some(total)) = (progress["step"].as_u64(), progress["total"].as_u64()) else {
            return job.message.clone();
        };
        if progress["phase"] != "training" || total == 0 || step > total {
            return job.message.clone();
        }
        let mut message = format!("{} {step}/{total}", self.tr("本轮更新", "Updates this run"));
        if let Some(loss) = progress["loss"].as_f64().filter(|value| value.is_finite()) {
            message.push_str(&format!(" · loss {loss:.4}"));
        }
        message.push_str(self.tr("\n技能质量待测试", "\nSkill quality requires testing"));
        message
    }
    fn sync_active(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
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
        if ids != self.active_ids {
            self.active_ids = ids;
            let labels = if jobs.is_empty() {
                vec![self.tr("无活动作业", "No active jobs").into()]
            } else {
                jobs.iter()
                    .map(|j| format!("{:?} · {}", j.request.operation, j.id))
                    .collect()
            };
            self.root
                .drop_down(cx, ids!(robotics_active))
                .set_labels(cx, labels);
        }
        let current = self.active_id.as_ref().and_then(|id| s.jobs.get(id));
        self.root
            .button(cx, ids!(robotics_stop))
            .set_enabled(cx, current.is_some_and(|j| j.phase != JobPhase::Cancelling));
        if let Some(index) = self
            .active_id
            .as_ref()
            .and_then(|id| self.active_ids.iter().position(|v| v == id))
        {
            self.root
                .drop_down(cx, ids!(robotics_active))
                .set_selected_item(cx, index);
        }
        let status = current
            .map(|j| format!("{:?}: {}\n{}", j.phase, self.active_job_message(j), j.id))
            .unwrap_or_else(|| {
                self.tr(
                    "空闲；选中的历史记录不改变取消目标。",
                    "Idle. Selecting history does not change the cancel target.",
                )
                .into()
            });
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
        self.sync_camera_presentation(cx,(generation,0),Self::camera_channel_mask(&paths));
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
                    &format!(
                        "{}\n{}",
                        result.caption,
                        result.errors.join("\n")
                    ),
                );
            }
        }
        if self.frame_key.as_ref() != Some(&key) {
            reader.request(key.clone(), paths, format!("{} · {} · frame {frame} / {end}", if self.en {"Recorded"} else {"录制"}, episode["id"].as_str().unwrap_or("?")));
            self.frame_key = Some(key);
        }
    }
    fn sync_frames(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section == Section::Data && self.selected_episode.is_some() {
            self.sync_recorded_frames(cx);
            return;
        }
        let frame=s.latest_frame.as_ref().filter(|frame|Self::camera_frame_matches_scene(s,frame));
        let channels=Self::live_camera_channels(s);
        self.sync_camera_presentation(cx,(s.scene_generation,frame.map(|f|f.generation).unwrap_or(0)),channels);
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
        let heading = if let Some(frame) = frame {
            if asset_preview(frame) { self.tr("模型预览 · 未运行", "Model preview · not running").to_owned() }
            else { format!("{} · {:.2} sim s", self.tr("当前观测", "Current observation"), frame.simulated_s) }
        } else { self.tr("等待当前场景观测", "Waiting for scene observation").to_owned() };
        self.root.label(cx, ids!(robotics_view_heading)).set_text(cx, &heading);
        if !self.root.widget(cx, ids!(robotics_camera_strip)).visible() {
            self.root.label(cx,ids!(robotics_frame_caption)).set_text(cx,&frame.map(|frame|frame_caption(frame,self.en))
                .unwrap_or_else(||self.tr("无观测 · 未运行", "No observation · not running").into()));
            self.cameras = None;
            self.frame_key = None;
            return;
        }
        let Some(frame) = frame else {
            self.root.label(cx, ids!(robotics_frame_caption)).set_text(cx, self.tr("无观测 · 未运行", "No observation · not running"));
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
            if result.key.scene_generation == s.scene_generation && result.key.job_generation==frame.generation {
                for image in result.images {
                    let available=Self::camera_channel_index(&image.name).is_some_and(|index|self.camera_channels[index]);
                    if !available { continue; }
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
                    &format!("{}{}", result.caption,
                        if result.errors.is_empty() { String::new() } else { format!("\n{}", result.errors.join(" · ")) }),
                );
            }
        }
        if self.frame_key.as_ref() != Some(&key) {
            let paths=frame.cameras.iter().filter(|(name,_)|Self::camera_channel_index(name).is_some_and(|i|self.camera_channels[i]))
                .map(|(name,path)|(name.clone(),path.clone())).collect();
            reader.request(key.clone(), paths, frame_caption(frame, self.en));
            self.frame_key = Some(key);
        }
    }
    fn camera_channel_index(name:&str)->Option<usize> {
        match name {"head"|"head_camera"=>Some(0),"left_wrist"|"wrist_left"=>Some(1),"right_wrist"|"wrist_right"=>Some(2),_=>None}
    }
    fn camera_channel_mask(paths:&BTreeMap<String,PathBuf>)->[bool;3] {
        let mut mask=[false;3];
        for name in paths.keys() {if let Some(index)=Self::camera_channel_index(name) {mask[index]=true;}}
        mask
    }
    fn camera_frame_matches_scene(s:&RoboticsSnapshot,frame:&FrameDescriptor)->bool {
        let bound=s.jobs.get(&frame.job_id).and_then(|job|job.request.scene.as_ref()
            .or_else(||job.request.task.as_ref().and_then(|r|s.resources.tasks.get(&r.key())).map(|task|&task.scene)));
        bound.is_none_or(|scene|Some(scene)==s.loaded_scene.as_ref())
    }
    fn live_camera_channels(s:&RoboticsSnapshot)->[bool;3] {
        if s.loaded_scene.as_ref().and_then(|r|s.resources.scenes.get(&r.key()))
            .is_some_and(|scene|scene.contract.sensor_profile=="zealot.head-rgb.v1") {return [true,false,false];}
        s.latest_frame.as_ref().filter(|frame|Self::camera_frame_matches_scene(s,frame))
            .map(|frame|Self::camera_channel_mask(&frame.cameras)).unwrap_or([false;3])
    }
    fn sync_camera_presentation(&mut self,cx:&mut Cx,identity:(u64,u64),channels:[bool;3]) {
        let changed=self.camera_identity!=Some(identity);
        if changed || self.camera_channels!=channels {self.cameras=None;self.frame_key=None;}
        for (index,path) in [ids!(robotics_head),ids!(robotics_left),ids!(robotics_right)].into_iter().enumerate() {
            if changed || !channels[index] {self.root.image(cx,path).set_texture(cx,None);}
        }
        if changed {
            self.root.label(cx,ids!(robotics_frame_caption)).set_text(cx,self.tr("等待当前观测", "Waiting for current observation"));
        }
        self.camera_identity=Some(identity);self.camera_channels=channels;
        let single=self.root.drop_down(cx,ids!(robotics_single_camera));
        let index=single.selected_item();
        if index>0 && !channels.get(index-1).copied().unwrap_or(false) {
            single.set_selected_item(cx,channels.iter().position(|available|*available).map(|i|i+1).unwrap_or(0));
        }
        self.apply_layout(cx);
    }
    fn camera_strip_width_script(vm: &mut ScriptVm, size: Size) -> ScriptMod {
        match size {
            Size::Fixed(width) => script! {__script_source__{width:#(width)}},
            // apply-eval creates its own script scope; never borrow Fill from
            // an earlier widget constructor or another panel's prelude.
            _ => script! {__script_source__{width:mod.prelude.widgets.Fill}},
        }
    }
    fn apply_layout(&mut self, cx: &mut Cx) {
        let mode=self.root.drop_down(cx,ids!(robotics_layout)).selected_item();
        let single=self.root.drop_down(cx,ids!(robotics_single_camera)).selected_item();
        let single_camera=mode==3 && single>0;
        let compare=mode==2;
        let count=if single_camera {1} else {self.camera_channels.iter().filter(|v|**v).count()};
        self.root.widget(cx,ids!(robotics_single_camera)).set_visible(cx,mode==3);
        let recorded=self.section==Section::Data && self.selected_episode.is_some();
        self.root.widget(cx,ids!(robotics_camera_back)).set_visible(cx,single_camera || compare || recorded);
        self.root.button(cx,ids!(robotics_camera_back)).set_text(cx,if recorded {self.tr("回到现场", "Return to live scene")}else{self.tr("返回场景", "Return to scene")});
        self.root.widget(cx,ids!(robotics_camera_strip)).set_visible(cx,count>0 && (mode!=3 || single_camera));
        self.root.widget(cx,ids!(robotics_scene_view)).set_visible(cx,count==0 || (!compare && !single_camera));
        for (index,path) in [ids!(robotics_head_view),ids!(robotics_left_view),ids!(robotics_right_view)].into_iter().enumerate() {
            self.root.widget(cx,path).set_visible(cx,self.camera_channels[index] && (!single_camera || single==index+1));
        }
        let area=self.root.widget(cx,ids!(robotics_viewport)).area().clipped_rect(cx).size;
        let width=if area.x>0. {area.x} else {800.};
        let height=if area.y>0. {area.y} else {600.};
        let tools_height=self.root.widget(cx,ids!(robotics_scene_tools)).area().clipped_rect(cx).size.y;
        let signature=(width.to_bits(),height.to_bits(),tools_height.to_bits(),mode,single,self.camera_channels);
        if self.camera_geometry==Some(signature) {return;}
        self.camera_geometry=Some(signature);
        let top=tools_height.max(if width<400. {112.}else{76.})+16.;
        let bottom=if self.section==Section::Data {88.}else{52.};
        let available_width=(width-24.).max(1.);
        let available_height=(height-top-bottom-8.).max(1.);
        let (card_width,card_height,horizontal)=camera_dimensions(available_width,available_height,count,compare,single_camera);
        let n=count.max(1) as f64;
        let mut strip_width=if horizontal {n*card_width+(n-1.)*4.+8.} else {card_width+8.};
        let mut strip_height=if horizontal {card_height+8.} else {n*card_height+(n-1.)*4.+8.};
        let three_compare=compare && self.camera_channels==[true;3];
        let mut widths=[card_width;3];
        let mut strip_flow=if horizontal {Flow::right()}else{Flow::Down};
        let mut wrist_flow=if horizontal {Flow::right()}else{Flow::Down};
        if three_compare {
            let (large,small,w,h,side)=camera_comparison_dimensions(available_width,available_height);
            widths=[large,small,small];strip_width=w+8.;strip_height=h+8.;
            strip_flow=if side {Flow::right()}else{Flow::Down};
            wrist_flow=if side {Flow::Down}else{Flow::right()};
        }
        let mut strip=self.root.widget(cx,ids!(robotics_camera_strip));
        script_apply_eval!(cx,strip,{width:#(strip_width) height:#(strip_height) flow:#(strip_flow)});
        let mut wrists=self.root.widget(cx,ids!(robotics_wrist_views));
        wrists.set_visible(cx,(self.camera_channels[1] && (!single_camera || single==2)) || (self.camera_channels[2] && (!single_camera || single==3)));
        script_apply_eval!(cx,wrists,{flow:#(wrist_flow)});
        let mut layer=self.root.widget(cx,ids!(robotics_camera_layer));
        let x=if compare || single_camera {0.5} else if mode==1 {0.0} else {1.0};
        let y=if compare || single_camera {0.5} else {0.0};
        script_apply_eval!(cx,layer,{align:mod.turtle.Align{x:#(x) y:#(y)} padding:mod.turtle.Inset{left:8 right:8 top:#(top) bottom:#(bottom)}});
        for (index,path) in [ids!(robotics_head_view),ids!(robotics_left_view),ids!(robotics_right_view)].into_iter().enumerate() {
            let mut card=self.root.widget(cx,path);let w=widths[index];let h=w*0.75+20.;
            script_apply_eval!(cx,card,{width:#(w) height:#(h)});
        }
        // The source line is clamped to the actual canvas, including an open drawer.
        let caption_width=(width-32.).clamp(1.,420.);
        let mut caption=self.root.widget(cx,ids!(robotics_frame_caption));
        script_apply_eval!(cx,caption,{width:#(caption_width)});
        let heading_width=(width-32.).clamp(1.,240.);
        let mut heading=self.root.widget(cx,ids!(robotics_view_heading));
        script_apply_eval!(cx,heading,{width:#(heading_width)});
        let tools_width=(width-16.).clamp(1.,320.);
        let mut tools=self.root.widget(cx,ids!(robotics_scene_tools));
        script_apply_eval!(cx,tools,{width:#(tools_width)});
        let panel_width=(width*0.42).clamp(160.,320.).min((width-16.).max(1.));
        let mut panel=self.root.widget(cx,ids!(robotics_workflow_panel));
        script_apply_eval!(cx,panel,{width:#(panel_width)});
        self.root.redraw(cx);
    }

}
impl PluginPanel for RoboticsPanel {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }
    fn wants_periodic_sync(&self) -> bool { true }
    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        let Some(s) = context.backend.robotics() else {
            self.root
                .label(cx, ids!(robotics_notice))
                .set_text(cx, "Studio robotics service unavailable / 业务服务不可用");
            return;
        };
        let host_english=context.language==dorobot_studio_core::i18n::Language::English;
        if self.host_english!=Some(host_english) {
            self.host_english=Some(host_english);
            if self.en!=host_english {self.remember();self.en=host_english;self.build(cx,s);}
        }
        let scene=self.selected(Kind::Scene).as_ref().and_then(|r|s.resources.scenes.get(&r.key()));
        let principal=scene.and_then(|scene|s.resources.devices.get(&scene.principal_device.key()));
        let caption=principal.map(|device|format!("{}: {} · v{} · {}",self.tr("任务唯一机器人","Task's single robot"),device.meta.name,device.meta.reference.version,
            match device.contract.base_mode {BaseMode::Fixed=>self.tr("固定基座","Fixed base"),BaseMode::Floating=>self.tr("自由基座","Floating base")}))
            .unwrap_or_else(||self.tr("请选择场景；每个任务只绑定该场景的一个主机器人。","Choose a scene; each task binds its single principal robot.").into());
        self.root.label(cx,ids!(robotics_principal_robot)).set_text(cx,&caption);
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
        let width = if self.root.area().clipped_rect(cx).size.x >= 1152.0 {
            360.0
        } else {
            320.0
        };
        let mut inspector = self.root.widget(cx, ids!(robotics_inspector));
        if inspector
            .borrow::<View>()
            .is_some_and(|view| view.walk.width != Size::Fixed(width))
        {
            script_apply_eval!(cx,inspector,{width:#(width)});
        }
        if !self.built {
            self.build(cx, s);
        }
        self.apply_toolbar(cx,self.root.area().clipped_rect(cx).size.x);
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
        self.root.button(cx,ids!(robotics_load_scene)).set_enabled(cx,self.job_reason(s,JobOperation::LoadScene).is_none());
        self.assembly_sync(cx, s);
        self.sync_field_groups(cx,s);
        self.sync_business_panel(cx,s);
        self.sync_scene_tree(cx);
        self.sync_episodes(cx, s);
        self.sync_active(cx, s);
        self.sync_submission_feedback(cx,s);
        self.sync_frames(cx, s);
        self.update_primary(cx, s);
        let primary_uid=self.root.widget(cx,ids!(robotics_primary)).widget_uid();
        let primary_command=self.actions.iter().find(|a|a.widget.widget_uid()==primary_uid).map(|a|format!("{:?}",a.command));
        let mut reasons = Vec::new();
        for action in &self.actions {
            if action.widget.widget_uid()!=primary_uid {
                let duplicate=primary_command.as_ref().is_some_and(|command|*command==format!("{:?}",action.command));
                if duplicate {action.widget.set_visible(cx,false);continue;}
                if !matches!(action.command, Command::PrepareFixedExample|Command::PrepareTaskInitialState|Command::SetExecutionHorizon(_)) {
                    action.widget.set_visible(cx,true);
                }
            }
            if matches!(action.command, Command::SetExecutionHorizon(_)) && self.native_rl_task_selected(s) {
                continue;
            }
            if matches!(action.command,Command::PrepareTaskInitialState) {
                let visible=self.task_initial_state_visible(s);
                action.widget.set_visible(cx,visible);
                if !visible { continue; }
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
        let primary_reason=self.actions.iter().find(|action|action.widget.widget_uid()==primary_uid)
            .and_then(|action|self.command_reason(s,&action.command));
        self.root.label(cx,ids!(robotics_action_reasons)).set_text(cx,&format!("{}\n{}",self.notice,reasons.join("\n")));
        let message = if !self.notice.is_empty() {
            self.notice.clone()
        } else if let Some(reason)=primary_reason {
            reason
        } else {
            s.status.lines().next().unwrap_or_default().to_owned()
        };
        self.root
            .label(cx, ids!(robotics_notice))
            .set_text(cx, &message);
        let root = self.root.clone();
        let previous_theme=self.theme;
        style::theme(cx, &root, &mut self.theme, &[], &[]);
        if self.theme!=previous_theme {
            self.restore_control_selection(cx);
            self.toolbar_narrow=None;
            self.apply_toolbar(cx,self.root.area().clipped_rect(cx).size.x);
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
                            pos: rect.pos + dvec2(8., rect.size.y - 8.),
                            size: dvec2(1., 1.),
                        },
                        side: tooltip::TooltipPosition::Top,
                        gap: 8.,
                        natural_width: Some(320.),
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
        let Some(s) = backend.robotics().cloned() else {
            return false;
        };
        if self.root.modal(cx, ids!(robotics_confirm)).is_open() {
            if self
                .root
                .button(cx, ids!(robotics_confirm_cancel))
                .clicked(actions)
            {
                self.root.modal(cx, ids!(robotics_confirm)).close(cx);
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
        if self.root.button(cx,ids!(robotics_workflow_toggle)).clicked(actions) {
            self.workflow_panel_open=!self.workflow_panel_open;
            self.root.widget(cx,ids!(robotics_workflow_body)).set_visible(cx,self.workflow_panel_open);return true;
        }
        if let Some(index)=self.sequence_nodes.iter().find(|(node,_)|node.as_button().clicked(actions)).map(|(_,index)|*index) {
            self.selected_step=index;self.sequence_node_signature.clear();self.sync_business_panel(cx,&s);
            self.root.view(cx,ids!(robotics_form_scroll)).set_scroll_pos(cx,dvec2(0.,0.));
            self.restore_control_selection(cx);return true;
        }
        for (button, section) in &self.steps {
            if button.as_button().clicked(actions) {
                let section=*section;
                self.switch(cx,&s,section);
                return true;
            }
        }
        for index in 0..self.fold_widgets.len() {
            if self.fold_widgets[index].0.as_button().clicked(actions) {
                let state=self.folds.entry(self.section).or_default();
                state[index]=!state[index];
                self.fold_widgets[index].1.set_visible(cx,state[index]);
                let text=self.fold_widgets[index].0.text();
                self.fold_widgets[index].0.set_text(cx,&format!("{}{}",if state[index]{"▾"}else{"▸"},text.chars().skip(1).collect::<String>()));
                self.restore_control_selection(cx);
                self.root.redraw(cx);
                return true;
            }
        }
        for (index,path) in [ids!(robotics_head_focus),ids!(robotics_left_focus),ids!(robotics_right_focus)].into_iter().enumerate() {
            if self.root.button(cx,path).clicked(actions) && self.camera_channels[index] {
                let mode=self.root.drop_down(cx,ids!(robotics_layout)).selected_item();
                if mode!=3 {self.camera_return=mode;}
                self.root.drop_down(cx,ids!(robotics_layout)).set_selected_item(cx,3);
                self.root.drop_down(cx,ids!(robotics_single_camera)).set_selected_item(cx,index+1);
                self.apply_layout(cx);return true;
            }
        }
        if self.root.button(cx,ids!(robotics_camera_back)).clicked(actions) {
            let recorded=self.section==Section::Data && self.selected_episode.is_some();
            if recorded {
                self.selected_episode=None;self.data_generation=self.data_generation.wrapping_add(1);
                self.frame_key=None;self.cameras=None;self.camera_identity=None;
                self.clear_feedback(cx);
            }
            self.root.drop_down(cx,ids!(robotics_layout)).set_selected_item(cx,if recorded {0}else{self.camera_return.min(2)});
            self.apply_layout(cx);return true;
        }
        if self.assembly_handle_actions(cx,actions){return true;}
        if self.root.button(cx,ids!(robotics_load_scene)).clicked(actions) {
            if let Err(error)=self.run_command(cx,backend,Command::Job(JobOperation::LoadScene)){self.notice=error;self.notice_error=true;}
            return true;
        }
        if let Some(index) = self
            .root
            .drop_down(cx, ids!(robotics_sections))
            .selected(actions)
        {
            if let Some(section) = self.sections().get(index).copied() {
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
        if self.root.button(cx, ids!(robotics_fit)).clicked(actions) {
            self.root
                .robotics_viewport(cx, ids!(robotics_overview))
                .fit(cx);
            return true;
        }
        if self
            .root
            .button(cx, ids!(robotics_reset_view))
            .clicked(actions)
        {
            self.root
                .robotics_viewport(cx, ids!(robotics_overview))
                .reset(cx);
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
        if let Some(index)=self.root.drop_down(cx,ids!(robotics_rl_initialization)).selected(actions) {
            self.set_field(cx,"rl_mode",["fresh","warm_start","optimizer_resume_new_episodes"].get(index).copied().unwrap_or("fresh"));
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
            if let Some(id) = self
                .active_id
                .as_ref()
                .filter(|id| s.jobs.get(*id).is_some_and(|j| !j.phase.terminal())).cloned()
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
            if kind==Kind::Task {
                if let Some(draft)=self.selected(Kind::Task).and_then(|task|self.task_drafts.get(&(self.section,task.key()))) {
                    for (key,value) in draft {self.set_field(cx,key,value);}
                }
            }
            self.clear_feedback(cx);self.close_compact_drawer(cx);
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
            self.clear_feedback(cx);self.close_compact_drawer(cx);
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
                Command::Skill("remove") | Command::PrepareFixedExample | Command::PrepareTaskInitialState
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
        false
    }
    fn on_disable(&mut self, cx: &mut Cx) {
        // UI subscriptions/textures are disposable. Never cancel service-owned jobs.
        self.remember();
        self.frame_key = None;
        self.cameras = None;
        self.theme = None;
        self.notice.clear();
        self.root.modal(cx, ids!(robotics_confirm)).close(cx);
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
mod tests {
    use super::*;
        use dorobot_studio_core::api::{
            mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState,
            Screen,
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

    fn click(cx:&mut Cx,panel:&mut RoboticsPanel,backend:&mut UiRecorder,path:&[LiveId]) {
        let uid=panel.root.widget(cx,path).widget_uid();
        let actions=cx.capture_actions(|cx|cx.widget_action(uid,ButtonAction::Clicked(KeyModifiers::default())));
        assert!(panel.handle_actions(cx,&actions,backend));
    }
    fn real_resources() -> RoboticsSnapshot {
        // Extracted from the user's retained Studio state on 2026-12-01.
        // No provider tag is invented for native checkpoints.
        let actual:Value=serde_json::from_str(r###"{"g1-stand-rl-task@1":{"configuration":{"backend":"zealot-nexus","command":[0.0,0.0,0.0],"iterations":1,"profile":"zealot-g1-stand23","schedule_horizon":500,"seed":231129},"contract":{"robot_profile":"zealot-g1-stand23","base_mode":"floating","action_schema":"zealot-g1-stand23.residual12.v1","observation_schema":"zealot-g1-stand23.actor79.v1","physics_profile":"zealot.g1-stand23.native-pd.floating.v1","sensor_profile":"zealot.head-rgb.v1"}},"g1-walk-rl-task@1":{"configuration":{"backend":"zealot-nexus","command":[0.3,0.0,0.0],"iterations":1,"profile":"zealot-g1-walk23","schedule_horizon":500,"seed":231129},"contract":{"robot_profile":"zealot-g1-walk23","base_mode":"floating","action_schema":"zealot-g1-walk23.residual12.v1","observation_schema":"zealot-g1-walk23.actor79.v1","physics_profile":"zealot.g1-walk23.native-pd.floating.v1","sensor_profile":"zealot.head-rgb.v1"}},"g1-woodblock-task@1":{"configuration":{"example_scope":{"generalization":"unverified","kind":"fixed-initial-single-case"},"model_refs":[],"preconditions":{"scene_loaded":true},"template_id":"pick-place-left","workflow":{"collection":{"method":"agent","seed":98105,"target_episodes":15,"variation":{"object_positions_m":[[0.3,0.14,0.74],[0.3,0.17,0.74],[0.3,0.2,0.74],[0.29,0.23,0.74],[0.28,0.26,0.74]],"position_jitter_m":0.0,"yaw_jitter_rad":0.0}},"goal":"Left arm contact pick and place","posture_profile":"g1-23.custom-dex1-inclined-jaw-y.v3","schema":"dorobot.g1-task-workflow.v1","success":{"hold_seconds":0.3,"kind":"pick-place","max_penetration_m":0.002,"min_lift_m":0.035,"object_id":"block","side":"left","target_id":"placement-target","timeout_seconds":30.0,"tolerance_m":0.03},"template_id":"pick-place-left"}},"contract":{"robot_profile":"g1-23dof-rev-1-0-dex1-3cam-candidate-v1","base_mode":"fixed","action_schema":"g1-23.custom-dex1.actions12.v1","observation_schema":"g1-23.custom-dex1.state12-rgb3.v1","physics_profile":"dimforge.nexus-0.7.0.position-slew.fixed.dt0025","sensor_profile":"nexus-balanced-rgbd-v3"}}}"###).unwrap();
        let mut s=RoboticsSnapshot::default();
        s.worker_available=true;
        for profile in [ExampleProfile::Woodblock,ExampleProfile::Stand,ExampleProfile::Walk] {
            let (mut device,mut scene,mut task)=crate::presets::example(&s.resources,profile);
            let value=&actual[&task.meta.reference.key()];
            task.configuration=value["configuration"].clone();
            task.contract=serde_json::from_value(value["contract"].clone()).unwrap();
            device.contract=task.contract.clone();scene.contract=task.contract.clone();
            let model=ModelRecord {meta:ResourceMeta {reference:ResourceRef{id:format!("{}-cpu",profile.stem()),version:1},name:format!("{} CPU fixture",profile.stem()),description:String::new()},
                contract:task.contract.clone(),path:PathBuf::from("fixture/policy.safetensors"),source_job:None,training_step:None,
                provenance:if profile==ExampleProfile::Woodblock {json!({"provider":"act","diagnostic_only":false})}
                    else {json!({"native_job":{"config":{"profile":profile.runner(),"native_reference":{"threshold":{"also_require":"existing motion_tracking_pass including forward progress and no falls or resets, no bypass","commands":[0.3,0,0],"max_tilt_deg":30,"min_alternating_touchdowns":4,"planar_rmse":0.15,"seconds":10,"yaw_rmse":0.15}}}},"reports":{}})}};
            s.resources.devices.insert(device.meta.reference.key(),device);
            s.resources.scenes.insert(scene.meta.reference.key(),scene);
            s.resources.tasks.insert(task.meta.reference.key(),task);
            s.resources.models.insert(model.meta.reference.key(),model);
        }
        s
    }
    #[test]
    fn bounded_camera_geometry_handles_drawer_narrow_and_comparison_without_fill_gaps() {
        for width in [96.,220.,480.,800.,1600.] {for height in [200.,440.,900.] {for count in [1,3] {for compare in [false,true] {
            let (w,h,horizontal)=camera_dimensions(width,height,count,compare,false);
            assert!((w/(h-20.)-4./3.).abs()<1e-10);
            let total_w=if horizontal {w*count as f64+4.*(count-1) as f64}else{w};
            let total_h=if horizontal {h}else{h*count as f64+4.*(count-1) as f64};
            assert!(total_w<=width+1e-8,"{width} {total_w}");
            assert!(total_h<=height+1e-8,"{height} {total_h}");
        }}}}
    }
    #[test]
    fn native_feedback_toolbar_placeholder_and_localized_buttons_survive_theme_reapply() {
        let (mut cx,mut panel)=setup();panel.en=true;panel.build(&mut cx,&real_resources());
        panel.apply_toolbar(&mut cx,2360.);
        assert_eq!(panel.root.widget(&cx,ids!(robotics_toolbar)).borrow::<View>().unwrap().layout.flow,Flow::right());
        assert_eq!(panel.root.widget(&cx,ids!(robotics_toolbar_right)).borrow::<View>().unwrap().walk.width,Size::fit());
        panel.apply_toolbar(&mut cx,500.);
        assert_eq!(panel.root.widget(&cx,ids!(robotics_toolbar)).borrow::<View>().unwrap().layout.flow,Flow::Down);
        panel.apply_toolbar(&mut cx,880.);
        assert_eq!(panel.root.widget(&cx,ids!(robotics_toolbar)).borrow::<View>().unwrap().layout.flow,Flow::right());
        panel.fields["name"].as_text_input().set_empty_text(&mut cx,"Your text here".into());
        for light in [false,true] {
            style::apply_theme(&mut cx,&panel.root,light);panel.restore_control_selection(&mut cx);
            assert_eq!(panel.fields["name"].text(),"");assert_eq!(panel.fields["name"].as_text_input().empty_text(),"");
            assert_eq!(panel.root.text_input(&cx,ids!(robotics_search)).empty_text(),"Search");
            assert_eq!(panel.steps[0].0.text(),"Task setup");
            assert_eq!(panel.root.label(&cx,ids!(robotics_left_title)).text(),"Left wrist RGB");
        }
        cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn local_english_task_and_episode_captions_survive_the_real_chinese_host_localizer() {
        use dorobot_studio_core::i18n::{Language,Localizer};
        let (mut cx,mut panel)=setup();let mut host=Localizer::default();
        // Negative control reproduces the actual host route, rather than merely
        // comparing the two new strings against their own implementation.
        let old=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{
            task := mod.widgets.robotics.Action{text:"Task"}
            episode := mod.widgets.robotics.Action{text:"Start episode"}
        }});WidgetRef::script_from_value(vm,value)});
        host.apply_panel(&mut cx,&old,Language::Chinese);
        assert_eq!(old.widget(&cx,ids!(task)).text(),"任务");
        assert_eq!(old.widget(&cx,ids!(episode)).text(),"开始录制");
        let s=real_resources();panel.section=Section::Capture;
        for en in [true,false,true] {
            panel.en=en;panel.build(&mut cx,&s);
            let task=panel.steps.iter().find(|(_,section)|*section==Section::Task).unwrap().0.clone();
            let episode=panel.actions.iter().find(|action|matches!(action.command,Command::Capture("episode_start"))).unwrap().widget.clone();
            let before=(task.text(),episode.text());
            assert_eq!(before,if en {("Task setup".into(),"Begin episode".into())}else{("任务".into(),"开始片段".into())});
            for light in [false,true] {
                style::apply_theme(&mut cx,&panel.root,light);
                host.apply_panel(&mut cx,&panel.root,Language::Chinese);
                assert_eq!((task.text(),episode.text()),before);
            }
        }
        cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn duplicate_model_labels_remain_unique_and_select_the_exact_reference() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();panel.section=Section::Models;
        panel.select(Kind::Task,ResourceRef{id:"g1-woodblock-task".into(),version:1},&s);
        let original=s.resources.models.get_mut("g1-woodblock-cpu@1").unwrap();original.meta.name="Same trained model".into();
        let mut second=original.clone();second.meta.reference.id="g1-woodblock-cpu-seed43".into();
        let reference=second.meta.reference.clone();s.resources.models.insert(reference.key(),second);
        panel.build(&mut cx,&s);let picker=&panel.pickers[&Kind::Model];
        let labels=resource_picker_labels(&picker.records);
        assert_eq!(labels.iter().collect::<std::collections::BTreeSet<_>>().len(),labels.len());
        assert!(labels.iter().all(|label|label.contains("Same trained model · v1 ·")));
        let index=picker.records.iter().position(|meta|meta.reference==reference).unwrap()+1;
        let uid=picker.widget.widget_uid();
        let actions=cx.capture_actions(|cx|cx.widget_action(uid,DropDownAction::Select(index)));
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s)};
        assert!(panel.handle_actions(&mut cx,&actions,&mut backend));
        assert_eq!(panel.selected(Kind::Model),Some(reference));assert!(backend.intents.is_empty());
    }
    #[test]
    fn comparison_one_large_two_small_preserves_all_three_four_by_three_images() {
        for width in [200.,320.,700.,1800.] {for height in [220.,500.,1000.] {
            let (large,small,w,h,side)=camera_comparison_dimensions(width,height);
            assert!(large>small);assert!(w<=width+1e-8 && h<=height+1e-8);
            for image in [large,small,small] {let card_h=image*0.75+20.;assert!((image/(card_h-20.)-4./3.).abs()<1e-9);}
            if side {assert!((large*0.75+20.-(small*0.75+20.)*2.-4.).abs()<1e-9);}
            else {assert!((small*2.+4.-large).abs()<1e-9);}
        }}
    }
    #[test]
    fn data_operations_and_frame_controls_are_grouped_and_live_steps_restore_scene_priority() {
        let (mut cx,mut panel)=setup();let s=real_resources();panel.section=Section::Data;panel.build(&mut cx,&s);
        let more=panel.root.widget(&cx,ids!(robotics_more));let view=more.borrow::<View>().unwrap();
        for key in ["id","path","title","release_id"] {assert!(view.children.iter().any(|(id,_)|*id==LiveId::from_str(&format!("robotics_field_row_{key}"))));}
        drop(view);assert!(!more.visible());
        assert_eq!(panel.root.widget(&cx,ids!(robotics_timeline)).borrow::<View>().unwrap().children.len(),5);
        panel.root.drop_down(&cx,ids!(robotics_layout)).set_selected_item(&mut cx,2);
        panel.selected_episode=Some(json!({"id":"review","frames":100}));
        panel.switch(&mut cx,&s,Section::Capture);panel.apply_layout(&mut cx);
        assert_eq!(panel.root.drop_down(&cx,ids!(robotics_layout)).selected_item(),0);
        assert!(panel.root.widget(&cx,ids!(robotics_scene_view)).visible());
        panel.switch(&mut cx,&s,Section::Data);panel.apply_layout(&mut cx);
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s)};
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_left_focus));
        assert_eq!(panel.camera_return,2);assert!(panel.selected_episode.is_some());
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_camera_back));
        assert!(panel.selected_episode.is_none());assert_eq!(panel.root.drop_down(&cx,ids!(robotics_layout)).selected_item(),0);
        assert!(backend.intents.is_empty());
    }
    #[test]
    fn successful_seek_clears_old_validation_feedback_without_changing_job_history() {
        let (mut cx,mut panel)=setup();let s=real_resources();panel.section=Section::Data;panel.build(&mut cx,&s);
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        let error=panel.run_command(&mut cx,&mut backend,Command::SeekFrame(0)).unwrap_err();
        panel.notice=error;panel.notice_error=true;panel.toast_until=Some(Instant::now()+Duration::from_secs(5));
        panel.selected_episode=Some(json!({"id":"review","frames":100}));panel.set_field(&mut cx,"frame",60);
        panel.run_command(&mut cx,&mut backend,Command::SeekFrame(0)).unwrap();
        assert!(panel.notice.is_empty());assert!(!panel.notice_error);assert!(panel.toast_until.is_none());
        assert_eq!(panel.input("frame"),"60");assert_eq!(backend.snapshot.unwrap().jobs.len(),s.jobs.len());
    }
    #[test]
    fn submitted_feedback_binds_new_exact_job_and_surfaces_failure_then_success_without_history_or_stop_retargeting() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();panel.en=true;panel.section=Section::Models;
        panel.select(Kind::Task,ResourceRef{id:"g1-woodblock-task".into(),version:1},&s);
        let model=ResourceRef{id:"g1-woodblock-cpu".into(),version:1};panel.select(Kind::Model,model.clone(),&s);
        s.loaded_scene=panel.selected(Kind::Scene);panel.build(&mut cx,&s);panel.sync_model_controls(&mut cx,&s);
        let request=panel.request(JobOperation::LoadModel);
        let old=JobRecord{id:"old-global-failure".into(),generation:10,request:request.clone(),phase:JobPhase::Failed,progress:None,message:"old failure must stay historical".into(),log_path:None,success:None,evidence:json!({})};
        s.jobs.insert(old.id.clone(),old);
        panel.selected_job=Some("old-global-failure".into());panel.active_id=Some("explicit-other-stop-target".into());
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::LoadModel)).unwrap();
        panel.sync_submission_feedback(&mut cx,&s);
        assert!(!panel.notice_error);assert!(!panel.notice.contains("old failure"));
        let mut wrong=JobRecord{id:"new-unrelated-failure".into(),generation:11,request:request.clone(),phase:JobPhase::Failed,progress:None,message:"wrong model failure".into(),log_path:None,success:None,evidence:json!({})};
        wrong.request.model=Some(ResourceRef{id:"another-model".into(),version:1});s.jobs.insert(wrong.id.clone(),wrong);
        panel.sync_submission_feedback(&mut cx,&s);assert!(!panel.notice.contains("wrong model"));
        let actual=JobRecord{id:"robotics-1796160267200".into(),generation:12,request,phase:JobPhase::Failed,progress:None,message:"Module ID already exists: zealot-g1-walk23".into(),log_path:None,success:None,evidence:json!({})};
        s.jobs.insert(actual.id.clone(),actual);
        panel.sync_submission_feedback(&mut cx,&s);
        assert!(panel.notice_error);assert!(panel.notice.contains("Failed"));assert!(panel.notice.contains("Module ID already exists"));
        assert!(!panel.notice.contains("Request submitted"));assert_eq!(panel.selected_job.as_deref(),Some("old-global-failure"));
        assert_eq!(panel.active_id.as_deref(),Some("explicit-other-stop-target"));
        assert_eq!(panel.recent_submissions[&Section::Models].job_id.as_deref(),Some("robotics-1796160267200"));
        backend.snapshot=Some(s.clone());panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::LoadModel)).unwrap();
        panel.sync_submission_feedback(&mut cx,&s);assert!(!panel.notice_error);assert!(!panel.notice.contains("Module ID"));
        let completed=JobRecord{id:"successful-retry".into(),generation:13,request:panel.recent_submissions[&Section::Models].request.clone(),phase:JobPhase::Completed,progress:None,message:"Loaded".into(),log_path:None,success:None,evidence:json!({})};
        s.loaded_models.push(model.clone());s.jobs.insert(completed.id.clone(),completed);panel.sync_submission_feedback(&mut cx,&s);
        assert!(!panel.notice_error);assert!(panel.notice.contains("Model loaded"));assert!(s.jobs.contains_key("old-global-failure"));
        panel.select(Kind::Model,ResourceRef{id:"another-choice".into(),version:1},&s);panel.clear_feedback(&mut cx);
        panel.sync_submission_feedback(&mut cx,&s);assert!(panel.notice.is_empty());
        panel.select(Kind::Model,model,&s);panel.section=Section::Data;panel.clear_feedback(&mut cx);
        panel.sync_submission_feedback(&mut cx,&s);assert!(panel.notice.is_empty());
    }
    #[test]
    fn cancellation_feedback_follows_explicit_target_and_waits_for_terminal_confirmation() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();panel.en=true;panel.section=Section::Models;
        panel.build(&mut cx,&s);let request=panel.request(JobOperation::RunModel);
        let job=JobRecord{id:"explicit-running-target".into(),generation:14,request,phase:JobPhase::Running,progress:None,message:"still running".into(),log_path:None,success:None,evidence:json!({})};
        s.jobs.insert(job.id.clone(),job);panel.active_id=Some("explicit-running-target".into());panel.selected_job=Some("unrelated-old-report".into());
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_stop));
        assert!(matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::StopJob(id))] if id=="explicit-running-target"));
        panel.sync_submission_feedback(&mut cx,&s);assert!(panel.notice.contains("Cancellation requested"));assert!(!panel.notice.contains("Cancelled ·"));
        s.jobs.get_mut("explicit-running-target").unwrap().phase=JobPhase::Cancelled;
        panel.sync_submission_feedback(&mut cx,&s);assert!(panel.notice.contains("Cancelled · outcome unassessed"));assert!(!panel.notice_error);
        assert_eq!(panel.selected_job.as_deref(),Some("unrelated-old-report"));
    }
    #[test]
    fn completed_feedback_distinguishes_resource_confirmation_measurement_and_unassessed_outcomes() {
        let (mut cx,mut panel)=setup();let s=real_resources();panel.build(&mut cx,&s);
        let mut job=JobRecord{id:"outcome-fixture".into(),generation:1,request:panel.request(JobOperation::TestModel),phase:JobPhase::Completed,progress:None,message:"worker completed".into(),log_path:None,success:None,evidence:json!({})};
        assert!(submitted_job_feedback(&job,&s,true).0.contains("business outcome unassessed"));
        job.success=Some(true);assert!(submitted_job_feedback(&job,&s,true).0.contains("Measured success"));
        job.success=Some(false);assert!(submitted_job_feedback(&job,&s,true).1);
        job.request.operation=JobOperation::TrainAct;assert!(submitted_job_feedback(&job,&s,true).0.contains("skill quality unassessed"));
        job.request.operation=JobOperation::LoadModel;job.success=None;
        assert!(submitted_job_feedback(&job,&s,true).0.contains("resource state unconfirmed"));
    }
    #[test]
    fn ordinary_model_diagnostics_hide_as_a_group_and_act_training_steps_stay_primary() {
        let (mut cx,mut panel)=setup();let s=real_resources();panel.section=Section::Models;
        panel.select(Kind::Task,ResourceRef{id:"g1-woodblock-task".into(),version:1},&s);
        panel.select(Kind::Model,ResourceRef{id:"g1-woodblock-cpu".into(),version:1},&s);
        panel.build(&mut cx,&s);panel.sync_model_controls(&mut cx,&s);
        assert!(!panel.root.widget(&cx,ids!(robotics_model_diagnostic)).visible());
        panel.switch(&mut cx,&s,Section::Train);
        let form=panel.form(&mut cx);let view=form.borrow::<View>().unwrap();
        for key in ["steps","batch_size","device"] {assert!(view.children.iter().any(|(id,_)|*id==LiveId::from_str(&format!("robotics_field_row_{key}"))));}
        assert!(!panel.root.widget(&cx,ids!(robotics_full_resume)).is_empty());
    }
    #[test]
    fn agent_metrics_use_only_original_observations_and_never_replace_missing_values_with_zero() {
        let (mut cx,mut panel)=setup();let s=real_resources();panel.lab=Lab::Assembly;panel.section=Section::Agent;panel.build(&mut cx,&s);
        let mut job=JobRecord{id:"robotics-1796153434160".into(),generation:1,request:panel.request(JobOperation::TestAgent),phase:JobPhase::Completed,progress:None,message:"".into(),log_path:None,success:Some(true),
            evidence:json!({"reply":"ignore this claimed XY=0","trace":[{"tool_name":"skill","result":{}}],"observations":{"task_observation":{"assessment":{"sim_time":10.6,"distance_m":0.0141849601,"held_seconds":0.3,"lift_verified":true,"released":true,"geometry_quality":{"max_observed_penetration_m":0.000530203}}}}})};
        let text=agent_measurement_summary(&job,true);
        assert!(text.contains("Calls 1"));assert!(text.contains("10.60 s"));assert!(text.contains("XY 14.18 mm"));assert!(text.contains("Stable 0.30 s"));assert!(text.contains("0.53 mm"));assert!(!text.contains("claimed"));
        job.evidence=json!({"reply":"XY=0 sim_time=0"});
        let missing=agent_measurement_summary(&job,true);assert!(missing.contains("not provided"));assert!(!missing.contains("0.00"));
    }
    #[test]
    fn sequence_nodes_select_original_parameter_editors_and_result_summary_never_uses_another_page() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();panel.lab=Lab::Assembly;panel.section=Section::Orchestration;
        let sequence=ResourceRef{id:"seq".into(),version:1};panel.selections.insert(Kind::Orchestration,sequence.clone());
        panel.build(&mut cx,&s);
        panel.set_field(&mut cx,"steps",serde_json::to_string(&vec![
            OrchestrationStep{skill:ResourceRef{id:"a".into(),version:1},arguments:json!({"value":1}),simulation_stub:false},
            OrchestrationStep{skill:ResourceRef{id:"b".into(),version:1},arguments:json!({"value":2}),simulation_stub:false}
        ]).unwrap());
        panel.assembly_sync(&mut cx,&s);panel.sync_business_panel(&mut cx,&s);
        let original=panel.fields["assembly_arguments_1"].widget_uid();panel.set_field(&mut cx,"assembly_arguments_1","{\"unsaved\":true}");
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_sequence_node_1));
        assert_eq!(panel.fields["assembly_arguments_1"].widget_uid(),original);
        assert_eq!(panel.input("assembly_arguments_1"),"{\"unsaved\":true}");
        assert!(!panel.root.widget(&cx,ids!(assembly_step_editor_0)).visible());
        assert!(panel.root.widget(&cx,ids!(assembly_step_editor_1)).visible());
        let home=JobRecord{id:"other-home".into(),generation:100,request:panel.request(JobOperation::InvokeSkill),phase:JobPhase::Completed,progress:None,message:"old Home success".into(),log_path:None,success:Some(true),evidence:json!({})};
        s.jobs.insert(home.id.clone(),home);panel.sync_business_panel(&mut cx,&s);
        assert!(!panel.root.label(&cx,ids!(robotics_workflow_summary)).text().contains("Home"));
        assert!(backend.intents.is_empty());
        panel.switch(&mut cx,&s,Section::Agent);
        assert_eq!(panel.root.view(&cx,ids!(robotics_form_scroll)).scroll_pos(),dvec2(0.,0.));
        panel.sync_business_panel(&mut cx,&s);
        assert!(!panel.root.label(&cx,ids!(robotics_workflow_summary)).text().contains("Home"));
        cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn orchestration_primary_dispatches_save_validate_run_and_rejects_stale_validation_after_edits() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();panel.lab=Lab::Assembly;panel.section=Section::Orchestration;
        let task=ResourceRef{id:"g1-woodblock-task".into(),version:1};panel.select(Kind::Task,task.clone(),&s);
        let scene=panel.selected(Kind::Scene).unwrap();let body=panel.selected(Kind::Device).unwrap();s.loaded_scene=Some(scene);
        let definition=ResourceRef{id:"primary-definition".into(),version:1};let skill=ResourceRef{id:"primary-skill".into(),version:1};
        s.resources.skill_definitions.insert(definition.key(),SkillDefinition{
            meta:ResourceMeta{reference:definition.clone(),name:"Step".into(),description:String::new()},task:task.clone(),call_schema:json!({"type":"object"}),contract:s.resources.tasks[&task.key()].contract.clone()});
        s.resources.skill_instances.insert(skill.key(),SkillInstance{
            meta:ResourceMeta{reference:skill.clone(),name:"Step".into(),description:String::new()},definition,device:body,model:None,enabled:true,arguments:json!({})});
        s.loaded_skills.insert(skill.key(),LoadedSkill{skill:skill.clone(),generation:1,job_id:"fixture-loaded".into(),model:None});
        panel.build(&mut cx,&s);panel.set_field(&mut cx,"id","sequence-primary");panel.set_field(&mut cx,"name","Primary sequence");
        panel.set_field(&mut cx,"steps",serde_json::to_string(&vec![OrchestrationStep{skill,arguments:json!({}),simulation_stub:false}]).unwrap());
        panel.update_primary(&mut cx,&s);
        let primary=panel.root.widget(&cx,ids!(robotics_primary)).widget_uid();
        assert!(matches!(panel.actions.iter().find(|action|action.widget.widget_uid()==primary).unwrap().command,Command::Save));
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_primary));
        let [Intent::Robotics(RoboticsIntent::SaveOrchestration(saved))]=&backend.intents[..] else {panic!("{:?}",backend.intents)};
        let saved=saved.clone();s.resources.orchestrations.insert(saved.meta.reference.key(),saved.clone());
        panel.select(Kind::Orchestration,saved.meta.reference.clone(),&s);panel.inspect(&mut cx,&s);panel.update_primary(&mut cx,&s);
        assert!(matches!(panel.actions.iter().find(|action|action.widget.widget_uid()==primary).unwrap().command,Command::ValidateOrchestration));
        backend.intents.clear();backend.snapshot=Some(s.clone());click(&mut cx,&mut panel,&mut backend,ids!(robotics_primary));
        assert!(matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::SubmitJob(request))] if request.operation==JobOperation::ValidateOrchestration && request.orchestration.as_ref()==Some(&saved.meta.reference)));
        let context=validation_context(&s.resources,ValidationKind::Orchestration,&saved.meta.reference).unwrap();
        s.validations.insert("approved-primary".into(),ValidationReceipt{id:"approved-primary".into(),kind:ValidationKind::Orchestration,subject:saved.meta.reference.clone(),subject_fingerprint:context.fingerprint,valid:true,message:"checked".into(),issues:vec![]});
        panel.update_primary(&mut cx,&s);
        assert!(matches!(panel.actions.iter().find(|action|action.widget.widget_uid()==primary).unwrap().command,Command::Job(JobOperation::RunOrchestration)));
        assert!(panel.actions.iter().any(|action|action.widget.widget_uid()!=primary && matches!(action.command,Command::ValidateOrchestration)));
        backend.intents.clear();backend.snapshot=Some(s.clone());click(&mut cx,&mut panel,&mut backend,ids!(robotics_primary));
        assert!(matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::SubmitJob(request))] if request.operation==JobOperation::RunOrchestration && request.orchestration.as_ref()==Some(&saved.meta.reference) && request.parameters["validation_id"]=="approved-primary"));
        let mut changed=saved.steps.clone();changed[0].arguments=json!({"changed":true});panel.set_field(&mut cx,"steps",serde_json::to_string(&changed).unwrap());
        panel.update_primary(&mut cx,&s);
        assert!(matches!(panel.actions.iter().find(|action|action.widget.widget_uid()==primary).unwrap().command,Command::Save));
        assert!(panel.job_reason(&s,JobOperation::RunOrchestration).is_some());
        assert!(panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::RunOrchestration)).is_err());
        panel.set_field(&mut cx,"steps",serde_json::to_string(&saved.steps).unwrap());panel.set_field(&mut cx,"sequence_timeout",45);
        let mut bindings=saved.parameters.clone();bindings["timeout_sim_s"]=json!(45.);panel.set_field(&mut cx,"bindings",serde_json::to_string(&bindings).unwrap());
        panel.update_primary(&mut cx,&s);assert!(matches!(panel.actions.iter().find(|action|action.widget.widget_uid()==primary).unwrap().command,Command::Save));
        assert!(panel.job_reason(&s,JobOperation::RunOrchestration).is_some());
        backend.intents.clear();backend.snapshot=Some(s.clone());click(&mut cx,&mut panel,&mut backend,ids!(robotics_primary));
        let [Intent::Robotics(RoboticsIntent::SaveOrchestration(revision))]=&backend.intents[..] else {panic!("{:?}",backend.intents)};
        let revision=revision.clone();assert_ne!(revision.meta.reference,saved.meta.reference);s.resources.orchestrations.insert(revision.meta.reference.key(),revision.clone());
        panel.select(Kind::Orchestration,revision.meta.reference,&s);panel.inspect(&mut cx,&s);panel.update_primary(&mut cx,&s);
        assert!(matches!(panel.actions.iter().find(|action|action.widget.widget_uid()==primary).unwrap().command,Command::ValidateOrchestration));
        assert!(validation_receipt(&s,&panel.request(JobOperation::RunOrchestration)).is_none());
    }
    #[test]
    fn model_import_fields_are_folded_but_other_new_objects_keep_required_identity_visible() {
        let (mut cx,mut panel)=setup();let s=real_resources();panel.section=Section::Models;panel.build(&mut cx,&s);
        let form=panel.form(&mut cx);let more=panel.root.widget(&cx,ids!(robotics_more));assert!(!more.visible());
        for key in ["id","path"] {
            let id=LiveId::from_str(&format!("robotics_field_row_{key}"));
            assert!(more.borrow::<View>().unwrap().children.iter().any(|(child,_)|*child==id));
            assert!(!form.borrow::<View>().unwrap().children.iter().any(|(child,_)|*child==id));
            assert!(panel.fields.contains_key(key));
        }
        for section in [Section::Task,Section::Skill,Section::Orchestration] {
            panel.lab=Lab::Assembly;panel.section=section;panel.build(&mut cx,&s);
            assert!(panel.form(&mut cx).borrow::<View>().unwrap().children.iter().any(|(id,_)|*id==live_id!(robotics_field_row_id)));
        }
        cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn actual_camera_button_actions_focus_return_and_folds_preserve_drafts_without_dispatch() {
        let (mut cx,mut panel)=setup();let s=real_resources();
        panel.section=Section::Task;panel.build(&mut cx,&s);
        panel.set_field(&mut cx,"call_schema",r#"{"edited":true}"#);
        let original=panel.fields["call_schema"].widget_uid();
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_advanced_toggle));
        assert!(panel.root.widget(&cx,ids!(robotics_advanced)).visible());
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_left_focus));
        assert_eq!(panel.root.drop_down(&cx,ids!(robotics_layout)).selected_item(),3);
        assert_eq!(panel.root.drop_down(&cx,ids!(robotics_single_camera)).selected_item(),2);
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_camera_back));
        assert_eq!(panel.root.drop_down(&cx,ids!(robotics_layout)).selected_item(),0);
        assert_eq!(panel.fields["call_schema"].widget_uid(),original);
        assert_eq!(panel.input("call_schema"),r#"{"edited":true}"#);
        style::apply_theme(&mut cx,&panel.root,false);
        assert!(panel.root.widget(&cx,ids!(robotics_advanced)).visible());
        assert!(backend.intents.is_empty());
        cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn real_task_profiles_keep_branch_selection_model_pairs_and_semantic_summaries() {
        let (mut cx,mut panel)=setup();let s=real_resources();
        let task=|id:&str|ResourceRef{id:format!("{id}-task"),version:1};
        let model=|id:&str|ResourceRef{id:format!("{id}-cpu"),version:1};
        panel.section=Section::Models;
        panel.select(Kind::Task,task("g1-woodblock"),&s);panel.select(Kind::Model,model("g1-woodblock"),&s);
        panel.build(&mut cx,&s);panel.sync_model_controls(&mut cx,&s);
        panel.set_field(&mut cx,"device","cuda");panel.set_field(&mut cx,"n_action_steps","7");
        panel.switch(&mut cx,&s,Section::Rl);
        assert!(panel.selected(Kind::Task).is_none());
        panel.select(Kind::Task,task("g1-stand-rl"),&s);panel.select(Kind::Model,model("g1-stand-rl"),&s);
        panel.switch(&mut cx,&s,Section::Models);panel.sync_model_controls(&mut cx,&s);
        let summary=panel.task_conditions_summary(&s);assert!(summary.contains("10 sim s"));assert!(!summary.contains("XY"));
        assert!(!panel.root.widget(&cx,ids!(robotics_field_row_device)).visible());
        panel.select(Kind::Task,task("g1-walk-rl"),&s);assert!(panel.selected(Kind::Model).is_none());
        panel.select(Kind::Model,model("g1-walk-rl"),&s);panel.sync_model_controls(&mut cx,&s);
        assert!(panel.task_conditions_summary(&s).contains("0.3"));
        panel.select(Kind::Task,task("g1-stand-rl"),&s);assert_eq!(panel.selected(Kind::Model),Some(model("g1-stand-rl")));
        panel.switch(&mut cx,&s,Section::Capture);
        assert_eq!(panel.selected(Kind::Task),Some(task("g1-woodblock")));
        assert_eq!(panel.selected(Kind::Model),Some(model("g1-woodblock")));
        panel.switch(&mut cx,&s,Section::Models);panel.sync_model_controls(&mut cx,&s);
        assert_eq!(panel.input("device"),"cuda");assert_eq!(panel.input("n_action_steps"),"7");
        assert!(panel.root.widget(&cx,ids!(robotics_field_row_device)).visible());
        assert!(panel.pickers[&Kind::Task].records.iter().all(|meta|!locomotion_task(&s.resources.tasks[&meta.reference.key()])));
        assert!(panel.pickers[&Kind::Model].records.iter().all(|meta|s.resources.models[&meta.reference.key()].contract.robot_profile==s.resources.tasks[&task("g1-woodblock").key()].contract.robot_profile));
    }
    #[test]
    fn task_form_returns_to_its_own_unsaved_draft_after_native_branch_navigation() {
        let (mut cx,mut panel)=setup();let s=real_resources();
        panel.section=Section::Task;
        let arm=ResourceRef{id:"g1-woodblock-task".into(),version:1};
        let stand=ResourceRef{id:"g1-stand-rl-task".into(),version:1};
        panel.select(Kind::Task,arm.clone(),&s);panel.build(&mut cx,&s);panel.inspect(&mut cx,&s);
        panel.set_field(&mut cx,"description","unsaved arm draft");
        panel.select(Kind::Task,stand.clone(),&s);panel.inspect(&mut cx,&s);
        panel.set_field(&mut cx,"description","unsaved standing draft");
        panel.switch(&mut cx,&s,Section::Capture);panel.switch(&mut cx,&s,Section::Task);
        assert_eq!(panel.selected(Kind::Task),Some(arm));
        assert_eq!(panel.input("description"),"unsaved arm draft");
        panel.switch(&mut cx,&s,Section::Rl);panel.switch(&mut cx,&s,Section::Task);
        assert_eq!(panel.selected(Kind::Task),Some(stand));
        assert_eq!(panel.input("description"),"unsaved standing draft");
    }
    #[test]
    fn models_primary_dispatches_exact_load_without_test_reset_or_execution() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();
        panel.section=Section::Models;
        let task=ResourceRef{id:"g1-woodblock-task".into(),version:1};let model=ResourceRef{id:"g1-woodblock-cpu".into(),version:1};
        panel.select(Kind::Task,task.clone(),&s);panel.select(Kind::Model,model.clone(),&s);
        s.loaded_scene=panel.selected(Kind::Scene);
        panel.build(&mut cx,&s);panel.sync_model_controls(&mut cx,&s);panel.update_primary(&mut cx,&s);
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s)};
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_primary));
        let [Intent::Robotics(RoboticsIntent::SubmitJob(request))]=&backend.intents[..] else {panic!("{:?}",backend.intents)};
        assert_eq!(request.operation,JobOperation::LoadModel);assert_eq!(request.model,Some(model));assert_eq!(request.task,Some(task));
        assert!(request.parameters.get("reset_before_test").is_none());
        assert!(request.parameters.get("operation").is_none());
    }
    #[test]
    fn existing_enabled_skill_primary_loads_exact_bound_model_then_skill_without_saving_or_invoking() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();
        let task=ResourceRef{id:"g1-woodblock-task".into(),version:1};
        let model=ResourceRef{id:"g1-woodblock-cpu".into(),version:1};
        let definition=ResourceRef{id:"fixture-definition".into(),version:1};
        let skill=ResourceRef{id:"fixture-existing-skill".into(),version:2};
        let saved_task=&s.resources.tasks[&task.key()];
        let scene=saved_task.scene.clone();
        let body=s.resources.scenes[&scene.key()].principal_device.clone();
        s.resources.skill_definitions.insert(definition.key(),SkillDefinition{
            meta:ResourceMeta{reference:definition.clone(),name:"Existing skill".into(),description:String::new()},
            task:task.clone(),contract:saved_task.contract.clone(),call_schema:saved_task.call_schema.clone()});
        s.resources.skill_instances.insert(skill.key(),SkillInstance{
            meta:ResourceMeta{reference:skill.clone(),name:"Existing skill".into(),description:String::new()},
            definition,device:body,model:Some(model.clone()),enabled:true,arguments:json!({"side":"left"})});
        s.loaded_scene=Some(scene);
        panel.lab=Lab::Assembly;panel.section=Section::Skill;
        panel.select(Kind::Skill,skill.clone(),&s);
        panel.build(&mut cx,&s);panel.inspect(&mut cx,&s);panel.sync_model_controls(&mut cx,&s);
        panel.set_field(&mut cx,"device","cuda");panel.set_field(&mut cx,"n_action_steps","");
        panel.update_primary(&mut cx,&s);
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_primary));
        let [Intent::Robotics(RoboticsIntent::SubmitJob(request))]=&backend.intents[..] else {panic!("{:?}",backend.intents)};
        assert_eq!(request.operation,JobOperation::LoadModel);
        assert_eq!(request.model,Some(model.clone()));assert_eq!(request.task,Some(task));
        assert_eq!(request.parameters["device"],"cuda");
        assert!(request.parameters.get("arguments").is_none());
        assert!(request.parameters.get("reset_before_test").is_none());
        s.loaded_models.push(model);
        backend.intents.clear();backend.snapshot=Some(s.clone());
        panel.update_primary(&mut cx,&s);
        click(&mut cx,&mut panel,&mut backend,ids!(robotics_primary));
        assert!(matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::SubmitJob(request))]
            if request.operation==JobOperation::LoadSkill && request.skill.as_ref()==Some(&skill)));
        assert_eq!(panel.input("arguments"),"{\n  \"side\": \"left\"\n}");
        cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn preview_caption_and_frame_result_source_are_bound_without_claiming_physics() {
        let preview=FrameDescriptor{generation:4,job_id:"preview-original".into(),frame_index:0,simulated_s:0.,source:"live-simulation".into(),cameras:BTreeMap::new(),joints:BTreeMap::new(),
            scene:json!({"snapshot":{"mode":"asset-preview","physics_started":false}})};
        let text=frame_caption(&preview,false);assert!(text.contains("模型预览 · 未运行"));assert!(!text.contains("0.00 sim s"));
        let mut live=preview.clone();live.scene=json!({"snapshot":{"physics_started":true,"mode":"native-run"}});live.frame_index=41;live.simulated_s=0.82;
        let result=crate::cameras::CameraResult{key:crate::cameras::FrameKey{scene_generation:1,job_generation:4,frame:41,simulated_time:0.82f64.to_bits()},caption:frame_caption(&live,true),images:vec![],errors:vec![]};
        live.job_id="new-job".into();live.frame_index=42;live.simulated_s=0.84;
        assert!(result.caption.contains("preview-original"));assert!(result.caption.contains("frame 41"));assert!(result.caption.contains("0.82 sim s"));assert!(!result.caption.contains("new-job"));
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
            assert!(format!("{errors:?}").contains("Fill"), "Negative control inherited Fill");
            for size in [Size::Fixed(160.), Size::fill(), Size::Fixed(48.), Size::fill()] {
                let script = RoboticsPanel::camera_strip_width_script(vm,size);
                strip.script_apply_eval(vm, script);
                assert!(vm.take_errors().is_empty());
                assert_eq!(strip.borrow::<style::RoboticsFloatSurface>().unwrap().walk.width, size);
            }
        });
    }
    #[test]
    fn recorded_compare_and_single_camera_layouts_expand_the_actual_strip_and_restore_scene() {
        for lab in [Lab::Training, Lab::Assembly] {
            let (mut cx, mut panel) = setup();
            panel.lab = lab;
            panel.section = Section::Data;
            panel.selected_episode = Some(json!({"id":"recorded-fixture","frames":123,"review":{"frame_range":[0,123]}}));
            for (mode,single,width,scene,visible) in [
                (1,0,Size::Fixed(160.),true,[true,true,true]),
                (2,0,Size::fill(),false,[true,true,true]),
                (3,1,Size::fill(),false,[true,false,false]),
                (3,2,Size::fill(),false,[false,true,false]),
                (3,3,Size::fill(),false,[false,false,true]),
                (3,0,Size::Fixed(160.),true,[true,true,true]),
                (2,0,Size::fill(),false,[true,true,true]),
                (1,0,Size::Fixed(160.),true,[true,true,true]),
            ] {
                panel.root.drop_down(&cx,ids!(robotics_layout)).set_selected_item(&mut cx,mode);
                panel.root.drop_down(&cx,ids!(robotics_single_camera)).set_selected_item(&mut cx,single);
                panel.apply_layout(&mut cx);
                let strip=panel.root.widget(&cx,ids!(robotics_camera_strip));
                let _old_width_contract=width;
                assert!(matches!(strip.borrow::<style::RoboticsFloatSurface>().unwrap().walk.width,Size::Fixed(_)));
                assert_eq!(strip.borrow::<style::RoboticsFloatSurface>().unwrap().layout.flow,
                    if mode==2 {Flow::right()} else {Flow::Down});
                assert_eq!(strip.visible(),mode!=3 || single>0);
                assert_eq!(panel.root.widget(&cx,ids!(robotics_scene_view)).visible(),scene);
                for (path,expected) in [ids!(robotics_head_view),ids!(robotics_left_view),ids!(robotics_right_view)].into_iter().zip(visible) {
                    let camera=panel.root.widget(&cx,path);
                    assert_eq!(camera.visible(),expected);
                    let camera=camera.borrow::<View>().unwrap();
                    let (Size::Fixed(w),Size::Fixed(h))=(camera.walk.width,camera.walk.height) else {panic!("bounded camera card required")};
                    assert!((w/(h-20.)-4./3.).abs()<1e-9);
                }
                for path in [ids!(robotics_head),ids!(robotics_left),ids!(robotics_right)] {
                    assert!(matches!(panel.root.image(&cx,path).fit(),ImageFit::Smallest));
                }
            }
        }
    }
    #[test]
    fn robot_manager_transfer_has_one_scene_one_device_and_no_prior_task() {
        let scene=ResourceRef{id:"import.scene".into(),version:2};let device=ResourceRef{id:"import.body".into(),version:3};
        for lab in [Lab::Training,Lab::Assembly] {
            select_robot_scene(lab,scene.clone(),device.clone());
            let transfer=EDITOR_TRANSFER.with(|slot|slot.borrow_mut().take().unwrap());
            assert_eq!(transfer.lab,lab);assert_eq!(transfer.section,Section::Task);
            assert_eq!(transfer.selections.len(),2);assert_eq!(transfer.selections[&Kind::Scene],scene);assert_eq!(transfer.selections[&Kind::Device],device);assert!(!transfer.selections.contains_key(&Kind::Task));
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
    fn choose_rl_initialization(cx:&mut Cx,panel:&mut RoboticsPanel,backend:&mut UiRecorder,index:usize) {
        let uid=panel.root.widget(cx,ids!(robotics_rl_initialization)).widget_uid();
        let actions=cx.capture_actions(|cx|cx.widget_action(uid,DropDownAction::Select(index)));
        assert!(panel.handle_actions(cx,&actions,backend));
    }
    #[test]
    fn rl_initialization_dispatches_fresh_without_source_and_warm_start_with_exact_selected_weights() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();panel.section=Section::Rl;
        let task=ResourceRef{id:"g1-walk-rl-task".into(),version:1};panel.select(Kind::Task,task,&s);
        let reference=ResourceRef{id:"g1-walk-rl-cpu".into(),version:1};panel.select(Kind::Model,reference.clone(),&s);
        s.loaded_scene=panel.selected(Kind::Scene);panel.build(&mut cx,&s);
        assert_eq!(panel.root.label(&cx,ids!(robotics_pick_label_Model)).text(),"训练来源 / 测试模型版本");
        assert!(!panel.fields["rl_mode"].visible());
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        choose_rl_initialization(&mut cx,&mut panel,&mut backend,0);
        assert!(backend.intents.is_empty(),"Selection must not load or run anything");
        panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).unwrap();
        let [Intent::Robotics(RoboticsIntent::SubmitJob(fresh))]=&backend.intents[..] else{panic!("{:?}",backend.intents)};
        assert_eq!(fresh.parameters["resume_mode"],"fresh");assert!(fresh.model.is_none());
        assert!(fresh.parameters.get("checkpoint").is_none());assert!(fresh.parameters.get("source_archive").is_none());assert!(fresh.parameters.get("rl_mode").is_none());
        backend.intents.clear();choose_rl_initialization(&mut cx,&mut panel,&mut backend,2);
        assert!(panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).is_err(),"Weights without a declared archive cannot restore optimizer state");
        assert!(backend.intents.is_empty());
        choose_rl_initialization(&mut cx,&mut panel,&mut backend,1);
        panel.set_field(&mut cx,"seeds","[231129,231130]");panel.set_field(&mut cx,"iterations",1);panel.set_field(&mut cx,"schedule_horizon",500);
        panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).unwrap();
        let [Intent::Robotics(RoboticsIntent::SubmitJob(warm))]=&backend.intents[..] else{panic!("{:?}",backend.intents)};
        assert_eq!(warm.parameters["resume_mode"],"warm_start");assert_eq!(warm.model,Some(reference.clone()));
        assert_eq!(warm.parameters["checkpoint"],json!(s.resources.models[&reference.key()].path));
        assert!(warm.parameters.get("source_archive").is_none());
        assert_eq!(warm.parameters["seeds"],json!([231129,231130]));assert_eq!(warm.parameters["iterations"],1);assert_eq!(warm.parameters["schedule_horizon"],500);
        // A different exact version is reflected in the real serialized request.
        let mut other=s.resources.models[&reference.key()].clone();other.meta.reference.version=2;other.path=PathBuf::from("fixture/exact-version-two.safetensors");
        let other_ref=other.meta.reference.clone();s.resources.models.insert(other_ref.key(),other.clone());panel.select(Kind::Model,other_ref.clone(),&s);
        backend.snapshot=Some(s.clone());backend.intents.clear();
        panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).unwrap();
        assert!(matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::SubmitJob(r))] if r.model.as_ref()==Some(&other_ref) && r.parameters["checkpoint"]==json!(other.path)));
        // Explicit mode and hand-written recipe must agree; invalid input cannot submit.
        panel.set_field(&mut cx,"recipe",r#"{"resume_mode":"fresh"}"#);backend.intents.clear();
        assert!(panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).is_err());assert!(backend.intents.is_empty());
        panel.set_field(&mut cx,"recipe","{}");panel.switch(&mut cx,&s,Section::Models);panel.switch(&mut cx,&s,Section::Rl);
        assert_eq!(panel.rl_mode(),"warm_start");assert_eq!(panel.selected(Kind::Model),Some(other_ref));
        for light in [true,false] {style::apply_theme(&mut cx,&panel.root,light);panel.sync_rl_training_controls(&mut cx);assert_eq!(panel.root.drop_down(&cx,ids!(robotics_rl_initialization)).selected_item(),1);}
        cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn rl_initialization_resume_retains_archive_seed_horizon_and_remaining_budget_gates() {
        let (mut cx,mut panel)=setup();let mut s=real_resources();panel.section=Section::Rl;
        panel.select(Kind::Task,ResourceRef{id:"g1-walk-rl-task".into(),version:1},&s);
        let reference=ResourceRef{id:"g1-walk-rl-cpu".into(),version:1};
        // UI-only fixture: a declared archive and its counters. Full cryptographic
        // and optimizer state validation remains in the unchanged native backend.
        let fixture=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tmp/app-business-demo/ui-polish-20261201/cpu-rl-source");
        std::fs::create_dir_all(fixture.join("archive")).unwrap();let fixture=fixture.canonicalize().unwrap();
        let archive=fixture.join("archive");let model_path=fixture.join("policy.safetensors");
        std::fs::write(model_path.with_extension("json"),serde_json::to_vec(&json!({"training_archive":archive,"seed":42,"schedule_horizon":8,"completed_iterations":5})).unwrap()).unwrap();
        std::fs::write(archive.join("manifest.json"),serde_json::to_vec(&json!({"seed":42,"schedule_horizon":8,"completed_updates":5})).unwrap()).unwrap();
        s.resources.models.get_mut(&reference.key()).unwrap().path=model_path.clone();
        panel.select(Kind::Model,reference.clone(),&s);s.loaded_scene=panel.selected(Kind::Scene);panel.build(&mut cx,&s);
        let mut backend=UiRecorder{inner:MockBackend::new(),intents:vec![],snapshot:Some(s.clone())};
        choose_rl_initialization(&mut cx,&mut panel,&mut backend,2);
        assert!(panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).is_err());assert!(backend.intents.is_empty());
        panel.set_field(&mut cx,"seeds","[42]");panel.set_field(&mut cx,"schedule_horizon",8);panel.set_field(&mut cx,"iterations",3);
        panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).unwrap();
        let [Intent::Robotics(RoboticsIntent::SubmitJob(resume))]=&backend.intents[..] else{panic!("{:?}",backend.intents)};
        assert_eq!(resume.model,Some(reference));assert_eq!(resume.parameters["checkpoint"],json!(model_path));
        assert_eq!(resume.parameters["resume_mode"],"optimizer_resume_new_episodes");assert_eq!(resume.parameters["source_archive"],json!(archive));
        assert_eq!(resume.parameters["seeds"],json!([42]));assert_eq!(resume.parameters["schedule_horizon"],8);
        backend.intents.clear();panel.set_field(&mut cx,"iterations",4);
        assert!(panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).is_err());assert!(backend.intents.is_empty());
        panel.set_field(&mut cx,"iterations",1);panel.set_field(&mut cx,"schedule_horizon",9);
        assert!(panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).is_err());
        panel.set_field(&mut cx,"schedule_horizon",8);panel.set_field(&mut cx,"seeds","[43]");
        assert!(panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).is_err());
        panel.set_field(&mut cx,"seeds","[42]");panel.set_field(&mut cx,"recipe",r#"{"source_archive":"unrelated-archive"}"#);
        assert!(panel.run_command(&mut cx,&mut backend,Command::Job(JobOperation::TrainRl)).is_err());
        // Existing explicitly recorded recipe sources remain supported until
        // initialization is changed; no silent adoption of a selected model.
        panel.selections.remove(&Kind::Model);panel.set_field(&mut cx,"rl_mode","");panel.set_field(&mut cx,"recipe",json!({"resume_mode":"optimizer_resume_new_episodes","source_archive":archive,"checkpoint":model_path}).to_string());
        let legacy=panel.rl_training_parameters().unwrap();assert_eq!(legacy["source_archive"],json!(archive));
        panel.set_field(&mut cx,"rl_mode","fresh");assert!(panel.rl_training_parameters().is_err());
        assert!(panel.request(JobOperation::TrainRl).parameters.get("checkpoint").is_none());
        cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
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
        let (device, scene, task) =
            crate::presets::example(&snapshot.resources, ExampleProfile::Walk);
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
        let (device, scene, mut task) = crate::presets::example(&snapshot.resources, ExampleProfile::Woodblock);
        task.configuration["native_operation"] = json!("home");
        let definition = SkillDefinition {
            meta: ResourceMeta { reference: ResourceRef { id: "home-definition".into(), version: 2 }, ..Default::default() },
            task: task.meta.reference.clone(), call_schema: json!({"type":"object"}), contract: task.contract.clone(),
        };
        let skill = SkillInstance {
            meta: ResourceMeta { reference: ResourceRef { id: "bound-home".into(), version: 3 }, name: "Home fixture".into(), ..Default::default() },
            definition: definition.meta.reference.clone(), device: device.meta.reference.clone(), model: None,
            enabled: false, arguments: json!({"raw-instance-marker":"must not be displayed"}),
        };
        snapshot.resources.devices.insert(device.meta.reference.key(), device.clone());
        snapshot.resources.scenes.insert(scene.meta.reference.key(), scene);
        snapshot.resources.tasks.insert(task.meta.reference.key(), task);
        snapshot.resources.skill_definitions.insert(definition.meta.reference.key(), definition);
        snapshot.resources.skill_instances.insert(skill.meta.reference.key(), skill.clone());
        snapshot.resources.skill_activation.insert(skill.meta.reference.id.clone(), true);
        panel.lab = Lab::Assembly;
        panel.section = Section::Skill;
        panel.select(Kind::Skill, skill.meta.reference.clone(), &snapshot);
        // Summary must use the skill's saved device, not a changed picker draft.
        panel.selections.insert(Kind::Device, ResourceRef { id: "other-picker-device".into(), version: 9 });
        panel.build(&mut cx, &snapshot);
        let before = serde_json::to_value(&snapshot.resources).unwrap();
        panel.sync_details(&mut cx, &snapshot);
        let details = panel.root.label(&cx, ids!(robotics_details)).text();
        assert!(details.contains("配置: 兼容 · 启用"));
        assert!(details.contains("资源: 未加载"));
        assert!(details.contains(&format!("能力: Home fixture · {}", skill.meta.reference.key())));
        assert!(details.contains(&format!("绑定设备: {}", device.meta.reference.key())));
        assert!(details.contains("原生动作无需模型"));
        assert!(!details.contains("other-picker-device"));
        assert!(!details.contains("enabled"));
        assert!(!details.contains("raw-instance-marker"));
        assert!(!snapshot.resources.skill_instances[&skill.meta.reference.key()].enabled);
        assert_eq!(before, serde_json::to_value(&snapshot.resources).unwrap());
        let model = ResourceRef { id: "bound-act-model".into(), version: 7 };
        snapshot.resources.skill_instances.get_mut(&skill.meta.reference.key()).unwrap().model = Some(model.clone());
        snapshot.resources.skill_activation.insert(skill.meta.reference.id, false);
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
        let mut job = JobRecord { id:"progress-fixture".into(), generation:1, request:panel.request(JobOperation::TrainAct),
            phase:JobPhase::Running, progress:None, message:message.clone(), log_path:None, success:None, evidence:json!({}) };
        let mut snapshot = RoboticsSnapshot::default();
        snapshot.jobs.insert(job.id.clone(), job.clone());
        panel.sync_active(&mut cx, &snapshot);
        let caption = panel.root.label(&cx, ids!(robotics_active_status)).text();
        assert_eq!(caption, "Running: 本轮更新 999/3997 · loss 0.1235\n技能质量待测试\nprogress-fixture");
        assert!(!caption.contains("4999"));
        assert_eq!(snapshot.jobs[&job.id].message, message);
        panel.en = true;
        panel.sync_active(&mut cx, &snapshot);
        assert!(panel.root.label(&cx, ids!(robotics_active_status)).text().contains("Updates this run 999/3997"));
        job.phase = JobPhase::Failed;
        assert_eq!(panel.active_job_message(&job), message);
        job.phase = JobPhase::Running;
        job.request.operation = JobOperation::TestModel;
        assert_eq!(panel.active_job_message(&job), message);
        job.request.operation = JobOperation::TrainAct;
        for original in ["Training continues; progress observation disabled after 10 consecutive read refusals.",
            "{\"phase\":\"training\",\"step\":1,\"total\":0}", "{\"phase\":\"training\",\"step\":4,\"total\":3}",
            "{\"phase\":\"training\",\"step\":true,\"total\":3}", "{\"phase\":\"failed\",\"step\":1,\"total\":3}"]
        {
            job.message = original.into();
            assert_eq!(panel.active_job_message(&job), original);
        }
    }
    #[test]
    fn native_rl_model_controls_hide_only_act_fields_and_restore_on_task_and_source_changes() {
        let (mut cx, mut panel) = setup();
        let mut snapshot = RoboticsSnapshot::default();
        let mut refs = Vec::new();
        for profile in [ExampleProfile::Stand, ExampleProfile::Walk, ExampleProfile::Woodblock] {
            let (device, scene, task) = crate::presets::example(&snapshot.resources, profile);
            let model = ModelRecord {
                meta: ResourceMeta { reference: ResourceRef { id:format!("{}-model", profile.stem()), version:1 }, ..Default::default() },
                contract:task.contract.clone(), path:PathBuf::from("C:/fixture/no-model-io"), source_job:None, training_step:None,
                provenance:json!({"imported":true,"provider":"unknown"}),
            };
            refs.push((task.meta.reference.clone(), model.meta.reference.clone(), device.meta.reference.clone()));
            snapshot.resources.devices.insert(device.meta.reference.key(), device);
            snapshot.resources.scenes.insert(scene.meta.reference.key(), scene);
            snapshot.resources.tasks.insert(task.meta.reference.key(), task);
            snapshot.resources.models.insert(model.meta.reference.key(), model);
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
            for path in [ids!(robotics_fixed_example_mode) as &[LiveId], ids!(robotics_diagnostic_episode_label),
                ids!(robotics_diagnostic_episode), ids!(robotics_diagnostic_notice), ids!(robotics_label_n_action_steps)]
            {
                assert!(!panel.root.widget(&cx, path).visible());
            }
            assert!(panel.actions.iter().filter(|a| matches!(a.command, Command::SetExecutionHorizon(_) | Command::PrepareFixedExample)).all(|a| !a.widget.visible()));
            let scope = panel.root.label(&cx, ids!(robotics_model_scope)).text();
            assert!(scope.contains(&snapshot.resources.tasks[&task.key()].contract.robot_profile));
            assert!(!scope.contains("chunk_size"));
            assert!(panel.root.label(&cx, ids!(robotics_diagnostic_notice)).text().is_empty());
            assert!(panel.input("n_action_steps").is_empty());
        }
        assert_eq!(before, serde_json::to_value(&snapshot.resources).unwrap());
        panel.select(Kind::Task, refs[2].0.clone(), &snapshot);
        panel.select(Kind::Model, refs[2].1.clone(), &snapshot);
        panel.sync_model_controls(&mut cx, &snapshot);
        assert!(!panel.native_rl_task_selected(&snapshot));
        assert!(panel.fields["n_action_steps"].visible());
        assert!(panel.root.widget(&cx, ids!(robotics_fixed_example_mode)).visible());
        assert!(panel.root.label(&cx, ids!(robotics_diagnostic_notice)).text().contains("诊断元数据缺失"));
        let mut diagnostic = snapshot.resources.models[&refs[2].1.key()].clone();
        diagnostic.meta.reference.id = "actual-act-source".into();
        diagnostic.provenance = json!({"provider":"act","diagnostic_only":true,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["actual-source"]},"execution":{"chunk_size":10,"source_n_action_steps":2}});
        snapshot.resources.models.insert(diagnostic.meta.reference.key(), diagnostic.clone());
        panel.select(Kind::Model, diagnostic.meta.reference, &snapshot);
        panel.sync_model_controls(&mut cx, &snapshot);
        assert!(panel.root.widget(&cx, ids!(robotics_fixed_example_mode)).visible());
        assert!(!panel.root.widget(&cx, ids!(robotics_fixed_example_mode)).disabled(&cx));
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
                meta: ResourceMeta { reference: ResourceRef { id:format!("{}-source", profile.stem()), version:1 }, ..Default::default() },
                contract:task.contract.clone(), path:PathBuf::from("C:/fixture/no-model-io"), source_job:None, training_step:None,
                provenance:if profile == ExampleProfile::Woodblock {
                    json!({"provider":"act","diagnostic_only":true,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["saved-act-source"]},"execution":{"chunk_size":10,"source_n_action_steps":2}})
                } else { json!({"imported":true,"provider":"unknown"}) },
            };
            refs.push((task.meta.reference.clone(), model.meta.reference.clone()));
            snapshot.resources.devices.insert(device.meta.reference.key(), device);
            snapshot.resources.scenes.insert(scene.meta.reference.key(), scene);
            snapshot.resources.tasks.insert(task.meta.reference.key(), task);
            snapshot.resources.models.insert(model.meta.reference.key(), model);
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
        for operation in [JobOperation::LoadModel, JobOperation::TestModel, JobOperation::RunModel] {
            let request = panel.request(operation);
            assert_eq!(request.model, Some(refs[1].1.clone()));
            assert_eq!(request.task, Some(refs[1].0.clone()));
            for key in ["device", "n_action_steps", "fixed_example_mode", "diagnostic_episode", "diagnostic_source_episode"] {
                assert!(request.parameters.get(key).is_none(), "{operation:?}: {key}");
            }
        }
        assert_eq!(panel.input("device"), "cuda");
        panel.set_field(&mut cx, "device", "vulkan");
        assert_eq!(panel.request(JobOperation::TrainRl).parameters["device"], "vulkan");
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
            meta: ResourceMeta { reference: ResourceRef { id:"imported-full-act".into(), version:1 }, name:"Full-release import".into(), ..Default::default() },
            contract:snapshot.resources.scenes["scene@1"].contract.clone(),
            path:PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixture/imported-full-checkpoint"),
            source_job:None, training_step:Some(1507),
            provenance:json!({"provider":"act","imported":true,"diagnostic_only":false,"sampling_scope":{"kind":"unknown","episode_ids":[]}}),
        };
        snapshot.resources.models.insert(source.meta.reference.key(), source.clone());
        panel.section = Section::Train;
        panel.select(Kind::Model, source.meta.reference.clone(), &snapshot);
        panel.build(&mut cx, &snapshot);
        panel.sync_training_controls(&mut cx, &snapshot);
        assert!(panel.resume_source_reason(&snapshot).is_none());
        assert!(!panel.root.widget(&cx, ids!(robotics_full_resume)).disabled(&cx));
        panel.set_full_resume(&snapshot, true).unwrap();
        let request = panel.request(JobOperation::TrainAct);
        assert_eq!(request.model, Some(source.meta.reference.clone()));
        assert_eq!(request.parameters["checkpoint"], json!(source.path));
        assert_eq!(request.parameters["resume_mode"], "full");
        assert!(panel.training_reason(&snapshot).is_none());
        assert_eq!(snapshot.resources.models[&source.meta.reference.key()].provenance, source.provenance);
        panel.set_full_resume(&snapshot, false).unwrap();
        for provenance in [
            json!({"diagnostic_only":true,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["real-source"]}}),
            json!({"diagnostic_only":false,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["real-source"]}}),
            json!({"diagnostic_only":false,"sampling_scope":{"kind":"unknown","episode_ids":["real-source"]}}),
            json!({"diagnostic_only":true,"sampling_scope":{"kind":"unknown","episode_ids":[]}}),
            json!({"diagnostic_only":false,"sampling_scope":{"kind":"unknown","episode_ids":[],"frame_range":[0,123]}}),
            json!({"diagnostic_only":false,"sampling_scope":{"kind":"restricted-training-subset","episode_ids":[]}}),
        ] {
            snapshot.resources.models.get_mut(&source.meta.reference.key()).unwrap().provenance = provenance;
            panel.sync_training_controls(&mut cx, &snapshot);
            assert!(panel.resume_source_reason(&snapshot).is_some());
            assert!(panel.root.widget(&cx, ids!(robotics_full_resume)).disabled(&cx));
            assert!(panel.set_full_resume(&snapshot, true).is_err());
            assert!(panel.request(JobOperation::TrainAct).parameters.get("checkpoint").is_none());
        }
    }
    #[test]
    fn task_first_example_preparation_requires_explicit_confirmation_exact_refs_and_idle_resources() {
        let (mut cx,mut panel)=setup();
        let mut snapshot=RoboticsSnapshot {worker_available:true,..Default::default()};
        let (device,scene,task)=crate::presets::example(&snapshot.resources,ExampleProfile::Woodblock);
        snapshot.resources.devices.insert(device.meta.reference.key(),device.clone());
        snapshot.resources.scenes.insert(scene.meta.reference.key(),scene.clone());
        snapshot.resources.tasks.insert(task.meta.reference.key(),task.clone());
        snapshot.loaded_scene=Some(scene.meta.reference.clone());
        panel.select(Kind::Task,task.meta.reference.clone(),&snapshot);
        let before=serde_json::to_value(&snapshot.resources).unwrap();
        for (lab,section) in [(Lab::Training,Section::Models),(Lab::Assembly,Section::Skill)] {
            panel.lab=lab;panel.section=section;panel.build(&mut cx,&snapshot);
            assert!(panel.actions.iter().any(|a|matches!(a.command,Command::PrepareTaskInitialState)));
            assert!(panel.task_initial_state_reason(&snapshot).is_none());
            let source=panel.root.widget(&cx,ids!(robotics_primary));
            panel.confirm_resource_action(&mut cx,&snapshot,Command::PrepareTaskInitialState,source).unwrap();
            assert!(matches!(panel.confirmation.as_ref(),Some((Command::PrepareTaskInitialState,_))));
            let message=panel.root.label(&cx,ids!(robotics_confirm_message)).text();
            assert!(message.contains("重置机器人和物体"));assert!(message.contains(&task.meta.reference.key()));
            assert!(message.contains(&task.configuration["workflow"]["collection"]["seed"].to_string()));
            let request=panel.task_initial_state_request();
            assert_eq!(request.operation,JobOperation::NativeOperation);
            assert_eq!(request.task,Some(task.meta.reference.clone()));assert_eq!(request.scene,Some(scene.meta.reference.clone()));
            assert_eq!(request.robot_id,Some(device.meta.reference.id.clone()));
            assert_eq!(request.parameters,json!({"operation":"prepare_task_initial_state","confirmed_task_initial_state":true}));
            assert!(request.model.is_none() && request.skill.is_none() && request.agent.is_none());
            snapshot.loaded_models.push(ResourceRef{id:"loaded-model".into(),version:1});
            assert!(panel.task_initial_state_reason(&snapshot).is_some());snapshot.loaded_models.clear();
            snapshot.controller_owners.insert(device.meta.reference.id.clone(),"other-job".into());
            assert!(panel.task_initial_state_reason(&snapshot).is_some());snapshot.controller_owners.clear();
            panel.selections.insert(Kind::Device,ResourceRef{id:"other-device".into(),version:1});
            assert!(panel.task_initial_state_reason(&snapshot).is_some());panel.select(Kind::Task,task.meta.reference.clone(),&snapshot);
        }
        assert_eq!(before,serde_json::to_value(&snapshot.resources).unwrap());
        snapshot.resources.tasks.get_mut(&task.meta.reference.key()).unwrap().configuration["workflow"]["collection"]["variation"]["position_jitter_m"]=json!(0.001);
        assert!(panel.task_initial_state_reason(&snapshot).is_some());
    }
    #[test]
    fn actual_camera_channels_and_owner_boundaries_clear_old_textures_and_preserve_compare_layout() {
        let (mut cx,mut panel)=setup();let mut snapshot=RoboticsSnapshot::default();
        let (_,manipulation,_)=crate::presets::example(&snapshot.resources,ExampleProfile::Woodblock);
        let (_,rl,_)=crate::presets::example(&snapshot.resources,ExampleProfile::Walk);
        snapshot.resources.scenes.insert(manipulation.meta.reference.key(),manipulation.clone());
        snapshot.resources.scenes.insert(rl.meta.reference.key(),rl.clone());
        snapshot.loaded_scene=Some(manipulation.meta.reference.clone());snapshot.scene_generation=1;
        snapshot.latest_frame=Some(FrameDescriptor{generation:10,job_id:"capture".into(),frame_index:3,simulated_s:0.3,source:"fixture".into(),
            cameras:[("head".into(),PathBuf::from("unused/head.png")),("left_wrist".into(),PathBuf::from("unused/left.png")),("right_wrist".into(),PathBuf::from("unused/right.png"))].into(),joints:BTreeMap::new(),scene:json!({})});
        panel.root.drop_down(&cx,ids!(robotics_layout)).set_selected_item(&mut cx,2);
        panel.sync_camera_presentation(&mut cx,(1,10),RoboticsPanel::live_camera_channels(&snapshot));
        for path in [ids!(robotics_head),ids!(robotics_left),ids!(robotics_right)] {let texture=Texture::new(&mut cx);panel.root.image(&cx,path).set_texture(&mut cx,Some(texture));}
        snapshot.loaded_scene=Some(rl.meta.reference.clone());snapshot.scene_generation=2;
        // Even if a stale capture frame is still observed, the resident RL
        // sensor contract cannot expose its nonexistent wrist channels.
        panel.sync_camera_presentation(&mut cx,(2,11),RoboticsPanel::live_camera_channels(&snapshot));
        assert_eq!(panel.camera_channels,[true,false,false]);
        for (index,path) in [ids!(robotics_head_view),ids!(robotics_left_view),ids!(robotics_right_view)].into_iter().enumerate() {
            assert_eq!(panel.root.widget(&cx,path).visible(),index==0);
        }
        for path in [ids!(robotics_head),ids!(robotics_left),ids!(robotics_right)] {assert!(!panel.root.image(&cx,path).has_texture());}
        let texture=Texture::new(&mut cx);panel.root.image(&cx,ids!(robotics_head)).set_texture(&mut cx,Some(texture));
        panel.sync_camera_presentation(&mut cx,(2,12),[true,false,false]);
        assert!(!panel.root.image(&cx,ids!(robotics_head)).has_texture());
        snapshot.loaded_scene=Some(manipulation.meta.reference);snapshot.scene_generation=3;
        panel.sync_camera_presentation(&mut cx,(3,13),RoboticsPanel::live_camera_channels(&snapshot));
        assert_eq!(panel.camera_channels,[true;3]);
        panel.frame_key=Some(crate::cameras::FrameKey{scene_generation:3,job_generation:13,frame:3,simulated_time:0});
        panel.sync_camera_presentation(&mut cx,(3,13),[true,false,false]);
        assert!(panel.frame_key.is_none());
        panel.sync_camera_presentation(&mut cx,(3,13),[true;3]);
        assert!(panel.root.widget(&cx,ids!(robotics_camera_strip)).borrow::<style::RoboticsFloatSurface>().is_some_and(|v|v.layout.flow==Flow::right()));
        for path in [ids!(robotics_head_view),ids!(robotics_left_view),ids!(robotics_right_view)] {assert!(panel.root.widget(&cx,path).visible());}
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
}
