use crate::{
    preview::PreviewLoader,
    sim_runner::{SimOutcome, SimRunner},
    style,
};
use dorobot_studio_core::api::robotics::robot_assets::robot_view::{
    RobotView, RobotViewWidgetRefExt,
};
use dorobot_studio_core::{
    api::{robotics::*, Backend, Intent},
    i18n::Language,
};
use dorobot_studio_plugin::*;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const REARM_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

enum RearmWaitSource {
    Ticket(dorobot_robotics_ui::HostRearmTicket),
    #[cfg(test)]
    TestRx(Receiver<Result<(), String>>),
}

impl RearmWaitSource {
    fn try_result(&self) -> Option<Result<(), String>> {
        match self {
            Self::Ticket(ticket) => ticket.try_result(),
            #[cfg(test)]
            Self::TestRx(rx) => match rx.try_recv() {
                Ok(res) => Some(res),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("[E_ORCH_UNREACHABLE] mock channel disconnected".into()))
                }
            },
        }
    }
}

enum RearmFeedback {
    Waiting {
        epoch: u64,
        source: RearmWaitSource,
        since: Instant,
        timed_out: bool,
    },
    Message {
        epoch: u64,
        text: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Browse,
    Import,
    Configure,
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum RmSelectedListItem {
    SimAsset(ResourceRef),
    DeviceTemplate(ResourceRef),
    Physical(String),
}
enum RmPendingLeave {
    Tab(crate::physical_tab::RobotManagerTab),
    HwGroup(crate::physical_tab::HwToolsGroup),
    ImportNew,
    RegisterNew,
    Navigate(&'static str, Option<(dorobot_robotics_ui::Lab, ResourceRef, ResourceRef)>),
    EnterSimCapture,
}
#[derive(Clone, Copy)]
enum DynamicWidget {
    Body,
    Input,
    Action,
    Pick,
    Primary,
    ResourceRow,
}
/// Each script is independently evaluable, including event-time App scopes.
fn dynamic_script(kind: DynamicWidget) -> ScriptMod {
    match kind {
        DynamicWidget::Body => {
            script! {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotmanager.Body{max_lines:16}}
        }
        DynamicWidget::Input => {
            script! {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotmanager.Input{}}
        }
        DynamicWidget::Action => {
            script! {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotmanager.Action{width:Fill}}
        }
        DynamicWidget::Primary => {
            script! {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotmanager.Primary{width:Fill text:""}}
        }
        DynamicWidget::ResourceRow => {
            script! {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotmanager.ResourceRow{width:Fill text:""}}
        }
        DynamicWidget::Pick => {
            script! {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotmanager.Pick{}}
        }
    }
}
pub struct RobotManagerPanel {
    root: WidgetRef,
    mode: Mode,
    language: Language,
    selected: Option<ResourceRef>,
    selected_device: Option<ResourceRef>,
    builtin_rows: Vec<(WidgetRef, &'static str)>,
    rows: Vec<(WidgetRef, ResourceRef)>,
    fallback_device_rows: Vec<(WidgetRef, ResourceRef)>,
    device_refs: Vec<ResourceRef>,
    scene_refs: Vec<ResourceRef>,
    list_signature: String,
    fields: BTreeMap<&'static str, WidgetRef>,
    drafts: BTreeMap<&'static str, String>,
    import_id: String,
    revision_import: bool,
    category: usize,
    filter_chip: usize,
    thumbnails_loaded: bool,
    base: usize,
    show_archived: bool,
    loader: PreviewLoader,
    preview_key: String,
    preview_loaded: bool,
    last_revision: u64,
    last_import: String,
    pending: Option<RoboticsIntent>,
    pending_configuration: Option<ResourceRef>,
    navigation: Option<String>,
    dialog: Option<Receiver<(&'static str, Option<PathBuf>)>>,
    theme: Option<(bool, u64)>,
    toast: Option<Instant>,
    toast_shown: bool,
    toast_is_error: bool,
    last_scene_hint: String,
    serial: u64,
    config_section_expanded: bool,
    detail_section_expanded: bool,
    details_expanded: bool,
    metadata_expanded: bool,
    import_options_expanded: bool,
    sim_runner: SimRunner,
    sim_outcome: Option<SimOutcome>,
    sim_playing: bool,
    sim_play_started: Option<Instant>,
    sim_frame_idx: usize,
    refresh_spin_started: Option<Instant>,
    physical: crate::physical_tab::PhysicalTabState,
    fleet_cards_sig: String,
    fleet_edit_btns: Vec<(WidgetRef, String)>,
    fleet_probe_btns: Vec<(WidgetRef, String)>,
    fleet_default_btns: Vec<(WidgetRef, String)>,
    fleet_delete_btns: Vec<(WidgetRef, String)>,
    last_transport_idx: usize,
    last_ep_preview_key: String,
    discovered_cards_sig: String,
    discovered_import_btns: Vec<(WidgetRef, usize)>,
    teleop: dorobot_robotics_ui::unified_orchestration::teleop_test::TeleopTestSession,
    teleop_sim_grip_held: bool,
    teleop_sim_gripper_closed: bool,
    unified_list_sig: String,
    unified_sim_open_btns: Vec<(WidgetRef, ResourceRef, bool)>,
    unified_phys_open_btns: Vec<(WidgetRef, String)>,
    unified_teleop_btns: Vec<(WidgetRef, Option<String>)>,
    last_host_estop_epoch: u64,
    last_host_estop_clear_epoch: u64,
    rearm_feedback: Option<RearmFeedback>,
    hw_loader: dorobot_studio_core::data::robot_model::RobotModelLoader,
    hw_urdf_loaded: Option<(PathBuf, PathBuf)>,
    hw_urdf_ready: bool,
    hw_nano_active: bool,
    mirror_model: Option<dorobot_studio_core::data::telemetry_model::TelemetryModel>,
    mirror_desired_model: Option<String>,
    mirror_loaded_model: Option<String>,
    mirror_loader: dorobot_studio_core::data::robot_model::RobotModelLoader,
    mirror_applied: Option<(dorobot_studio_core::api::telemetry::SourceId, u64)>,
    mirror_model_error: Option<String>,
    operate_localizer: dorobot_studio_core::i18n::Localizer,
    pending_leave: Option<RmPendingLeave>,
    pending_physical_delete: Option<String>,
    selected_list_item: Option<RmSelectedListItem>,
    unified_inspect_btns: Vec<(WidgetRef, RmSelectedListItem)>,
    list_insp_close_btn: Option<WidgetRef>,
    list_insp_action_open: Option<(WidgetRef, RmSelectedListItem)>,
    list_insp_action_teleop: Option<(WidgetRef, Option<String>)>,
    list_insp_action_edit: Option<(WidgetRef, String)>,
    list_insp_action_probe: Option<(WidgetRef, String)>,
    list_insp_action_default: Option<(WidgetRef, String)>,
    list_insp_action_delete: Option<(WidgetRef, String)>,
    list_insp_action_copy_id: Option<(WidgetRef, String)>,
    fleet_select_btns: Vec<(WidgetRef, String)>,
    phys_insp_close_btn: Option<WidgetRef>,
    phys_insp_sig: String,
    list_insp_sig: String,
    wizard_open: bool,
    wizard_step: u8,
    wizard_preset: crate::physical_tab::OnboardingRobotPreset,
    scanned_serial_ports: Vec<String>,
    rm_kpi_strip_sig: String,
    phys_kpi_strip_sig: String,
    hw_calib_joint_deg: [f32; 6],
    rm_ref_blocked_btns: Vec<(WidgetRef, RmBlockerJump)>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum RmBlockerJump {
    Plugin(&'static str),
    Device(ResourceRef),
}

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}.{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}
const THUMB_G1: &[u8] = include_bytes!("../assets/g1.jpg");
const THUMB_NANO: &[u8] = include_bytes!("../assets/adora_nano.jpg");
const THUMB_SO101: &[u8] = include_bytes!("../assets/so101.jpg");

fn thumbnail_bytes_for_asset(name: &str, robot_name: &str, category: &str) -> &'static [u8] {
    let lower = format!("{name} {robot_name}").to_lowercase();
    if lower.contains("g1") || category == "humanoid" {
        THUMB_G1
    } else if lower.contains("nano")
        || lower.contains("adora")
        || category == "mobile_manipulator"
        || category == "mobile_chassis"
    {
        THUMB_NANO
    } else if lower.contains("so101")
        || lower.contains("so-101")
        || lower.contains("so100")
        || category == "fixed_arm"
        || category == "dual_arm"
    {
        THUMB_SO101
    } else {
        THUMB_G1
    }
}

struct BuiltinImportPreset {
    button_id: &'static str,
    hero_button_id: &'static str,
    name: &'static str,
    data_subdir: &'static str,
    urdf_rel: &'static str,
    category_index: usize,
    source: &'static str,
    license: &'static str,
    zh_label: &'static str,
    en_label: &'static str,
}
const BUILTIN_IMPORT_PRESETS: &[BuiltinImportPreset] = &[
    BuiltinImportPreset {
        button_id: "rm_quick_g1",
        hero_button_id: "rm_hero_g1",
        name: "Unitree G1",
        data_subdir: "g1",
        urdf_rel: "g1.urdf",
        category_index: 0,
        source: "Unitree",
        license: "BSD-3-Clause",
        zh_label: "Unitree G1（人形）",
        en_label: "Unitree G1 (Humanoid)",
    },
    BuiltinImportPreset {
        button_id: "rm_quick_nano",
        hero_button_id: "rm_hero_nano",
        name: "Adora Nano",
        data_subdir: "adora_nano",
        urdf_rel: "adora_nano.urdf",
        category_index: 5,
        source: "DoRobot",
        license: "Apache-2.0",
        zh_label: "Adora Nano（移动操作）",
        en_label: "Adora Nano (Mobile)",
    },
    BuiltinImportPreset {
        button_id: "rm_quick_so101",
        hero_button_id: "rm_hero_so101",
        name: "SO-101",
        data_subdir: "so101",
        urdf_rel: "so101_new_calib.urdf",
        category_index: 3,
        source: "TheRobotStudio",
        license: "Apache-2.0",
        zh_label: "SO-101（机械臂）",
        en_label: "SO-101 (Arm)",
    },
];
fn locate_builtin_robot_dir(data_root: &std::path::Path, subdir: &str, urdf_rel: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    candidates.push(data_root.join(subdir));
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("data").join(subdir));
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join("data").join(subdir));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().take(5) {
            candidates.push(anc.join("data").join(subdir));
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for anc in manifest_dir.ancestors().take(4) {
        candidates.push(anc.join("data").join(subdir));
    }
    candidates
        .into_iter()
        .find(|dir| dir.join(urdf_rel).is_file())
}
impl RobotManagerPanel {
    fn template(vm: &mut ScriptVm) -> ScriptValue {
        script_eval!(vm,{
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotmanager.Page{padding:4 spacing:4
                rm_sub_bar:=mod.widgets.robotmanager.SubFeatureBar{flow:Right padding:Inset{left:16 right:16 top:6 bottom:6} spacing:6 align:Align{y:0.5}
                    rm_title:=mod.widgets.robotmanager.Title{width:Fit visible:false text:"Robot Library"}
                    mod.widgets.robotmanager.GroupDivider{visible:false}
                    rm_back_to_list:=mod.widgets.robotmanager.Action{text:"← 返回机器人列表" visible:false}
                    rm_tab_list:=mod.widgets.robotmanager.PluginPrimaryTab{text:"机器人列表"}
                    rm_tab_models:=mod.widgets.robotmanager.PluginPrimaryTab{text:"本体模型库"}
                    rm_tab_physical:=mod.widgets.robotmanager.PluginPrimaryTab{text:"实体机器人"}
                    rm_tab_teleop:=mod.widgets.robotmanager.PluginPrimaryTab{text:"遥操测试"}
                    rm_tab_hw_tools:=mod.widgets.robotmanager.PluginPrimaryTab{text:"硬件标定与镜像"}
                    View{width:Fill height:1}
                    rm_header_estop_divider:=mod.widgets.robotmanager.GroupDivider{visible:false}
                    rm_header_estop_btn:=mod.widgets.robotics.Danger{width:Fit height:30 min_width:104 visible:false text:"■ 急停"}
                    rm_header_estop_badge:=mod.widgets.robotmanager.StatusChip{visible:false}
                    rm_header_rearm_btn:=mod.widgets.robotmanager.Action{width:Fit height:30 visible:false text:"恢复待命"}
                }
                rm_list_page:=View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0} padding:16 visible:true
                    View{width:Fill{max:1280.0} height:Fill flow:Down spacing:12
                        View{width:Fill height:Fit flow:Right spacing:12 align:Align{y:0.5}
                            View{width:Fill height:Fit flow:Down spacing:3
                                rm_list_page_title:=mod.widgets.web.PageTitle{text:"统一机器人资产与设备目录"}
                                rm_list_summary:=mod.widgets.robotmanager.Caption{max_lines:2 text:"共 0 台机器人（仿真 0 · 实体 0）"}
                            }
                            View{width:Fit height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                rm_list_btn_import:=mod.widgets.robotmanager.Action{width:Fit height:32 text:"+ 导入本体模板"}
                                rm_list_btn_register:=mod.widgets.robotmanager.Primary{width:Fit height:32 text:"+ 注册实体机"}
                            }
                        }
                        rm_kpi_strip:=View{width:Fill height:Fit flow:Down}
                        View{width:Fill height:Fit flow:Right spacing:10 align:Align{y:0.5}
                            mod.widgets.web.SegmentedRail{
                                rm_list_filter_all:=mod.widgets.robotmanager.FilterChip{width:Fit text:"全部"}
                                rm_list_filter_sim:=mod.widgets.robotmanager.FilterChip{width:Fit text:"仿真本体"}
                                rm_list_filter_template:=mod.widgets.robotmanager.FilterChip{width:Fit text:"实机模板"}
                                rm_list_filter_physical:=mod.widgets.robotmanager.FilterChip{width:Fit text:"已登记实体机"}
                            }
                            View{width:Fill height:1}
                            rm_list_search:=mod.widgets.robotmanager.Input{width:280 height:34 min_height:34 empty_text:"搜索机器人名称 / Profile / 端点"}
                        }
                        View{width:Fill height:Fill flow:Right spacing:14
                            ScrollYView{width:Fill height:Fill flow:Down
                                rm_unified_cards:=View{width:Fill height:Fit flow:Down spacing:14 padding:Inset{right:0 bottom:14}}
                            }
                            rm_list_inspector:=mod.widgets.robotmanager.InspectorDrawer{width:400 height:Fill visible:false
                                ScrollYView{width:Fill height:Fill flow:Down
                                    rm_list_insp_body:=View{width:Fill height:Fit flow:Down spacing:10 padding:Inset{right:6 bottom:12}}
                                }
                            }
                        }
                    }
                }
                rm_models_page:=View{width:Fill height:Fill flow:Right spacing:0 padding:0 visible:false
                    rm_columns:=View{width:Fill height:Fill flow:Right spacing:0 show_bg:true draw_bg.color:#x00000000
                        rm_left_col:=View{width:284 height:Fill flow:Down
                            mod.widgets.robotics.Page{width:Fill height:Fill padding:12 spacing:8 show_bg:true draw_bg+:{pixel:fn(){return mix(#x161B22,#xFFFFFF,self.light)}}
                                View{width:Fill height:32 flow:Right spacing:6 align:Align{y:0.5}
                                    rm_library:=mod.widgets.robotmanager.Title{width:Fill text:"Robot list"}
                                    rm_refresh:=mod.widgets.robotmanager.Action{
                                        width:28 height:28 min_width:28 min_height:28 padding:0.0 spacing:0.0 align:Align{x:0.5 y:0.5}
                                        icon_walk:Walk{width:14 height:14}
                                        text:""
                                    }
                                    rm_new:=mod.widgets.robotmanager.Primary{height:28 min_height:28 padding:Inset{left:10. right:10. top:0. bottom:0.} text:"+ Import"}
                                }
                                rm_search:=mod.widgets.robotmanager.Input{empty_text:"Search"}
                                View{width:Fill height:28 flow:Right spacing:4
                                    rm_chip_all:=mod.widgets.robotmanager.Action{width:Fill height:28 min_height:28 min_width:0 padding:Inset{left:4. right:4. top:0. bottom:0.} text:"All"}
                                    rm_chip_humanoid:=mod.widgets.robotmanager.Action{width:Fill height:28 min_height:28 min_width:0 padding:Inset{left:4. right:4. top:0. bottom:0.} text:"Humanoid"}
                                    rm_chip_mobile:=mod.widgets.robotmanager.Action{width:Fill height:28 min_height:28 min_width:0 padding:Inset{left:4. right:4. top:0. bottom:0.} text:"Mobile"}
                                    rm_chip_arm:=mod.widgets.robotmanager.Action{width:Fill height:28 min_height:28 min_width:0 padding:Inset{left:4. right:4. top:0. bottom:0.} text:"Arm"}
                                }
                                rm_filter:=mod.widgets.robotmanager.Pick{labels:["All types"] width:0 height:0 visible:false}
                                ScrollYView{width:Fill height:Fill flow:Down rm_assets:=View{width:Fill height:Fit flow:Down spacing:6}}
                                rm_show_archived:=mod.widgets.robotmanager.Action{width:Fill text:"Show archived"}
                            }
                        }
                    rm_split_left:=mod.widgets.robotics.Page{width:1 height:Fill cursor:MouseCursor.ColResize show_bg:true draw_bg+:{active:instance(0.0) pixel:fn(){return mix(mix(#x2A313C,#xE2E6ED,self.light),mix(#x60A5FA,#x2563EB,self.light),self.active)}}}
                    rm_center_col:=mod.widgets.robotics.Page{width:Fill height:Fill padding:8 spacing:6
                        rm_preview_state:=mod.widgets.robotmanager.Caption{max_lines:2 text:""}
                        View{width:Fill height:Fill flow:Overlay
                            rm_viewport:=mod.widgets.RobotView{width:Fill height:Fill visible:false
                                sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B
                            }
                            rm_stage_dock:=View{width:Fill height:Fill align:Align{x:0.5 y:1.0} padding:Inset{bottom:12.} visible:false
                                View{width:Fit height:Fit flow:Right spacing:6 padding:Inset{left:8. right:8. top:4. bottom:4.}
                                    rm_fit:=mod.widgets.robotmanager.Action{text:"⌖ Reset view" enabled:false}
                                }
                            }
                            rm_empty:=mod.widgets.robotics.Page{width:Fill height:Fill align:Align{x:0.5 y:0.5} padding:28
                                View{width:500 height:Fit flow:Down spacing:12 align:Align{x:0.5}
                                    rm_empty_title:=mod.widgets.robotmanager.Title{text:"Step 1: Pick or import a robot"}
                                    rm_empty_message:=mod.widgets.robotmanager.Body{text:"Choose a built-in robot below to preview its 3D model, or import your own local URDF folder." max_lines:4}
                                    View{width:Fill height:Fit flow:Right spacing:10
                                        View{width:Fill height:Fit flow:Down spacing:6 align:Align{x:0.5}
                                            rm_hero_img_g1:=Image{width:96 height:96 fit:ImageFit.Smallest}
                                            rm_hero_g1:=mod.widgets.robotmanager.Action{width:Fill text:"Unitree G1"}
                                        }
                                        View{width:Fill height:Fit flow:Down spacing:6 align:Align{x:0.5}
                                            rm_hero_img_nano:=Image{width:96 height:96 fit:ImageFit.Smallest}
                                            rm_hero_nano:=mod.widgets.robotmanager.Action{width:Fill text:"Adora Nano"}
                                        }
                                        View{width:Fill height:Fit flow:Down spacing:6 align:Align{x:0.5}
                                            rm_hero_img_so101:=Image{width:96 height:96 fit:ImageFit.Smallest}
                                            rm_hero_so101:=mod.widgets.robotmanager.Action{width:Fill text:"SO-101"}
                                        }
                                    }
                                    rm_hero_manual:=mod.widgets.robotmanager.Action{width:Fill text:"Import local URDF folder…"}
                                    rm_enter_sim_capture:=mod.widgets.robotmanager.Primary{width:Fit height:34 min_height:34 padding:Inset{left:16 right:16 top:0 bottom:0} text:"Enter G1 Sim Capture & Training →"}
                                }
                            }
                        }
                        rm_capabilities:=mod.widgets.robotmanager.Caption{text:"" max_lines:3}
                    }
                    rm_split_right:=mod.widgets.robotics.Page{width:1 height:Fill cursor:MouseCursor.ColResize show_bg:true draw_bg+:{active:instance(0.0) pixel:fn(){return mix(mix(#x2A313C,#xE2E6ED,self.light),mix(#x60A5FA,#x2563EB,self.light),self.active)}}}
                    rm_right_col:=View{width:328 height:Fill flow:Down
                        rm_inspector:=mod.widgets.robotics.Page{width:Fill height:Fill padding:12 spacing:8 show_bg:true draw_bg+:{pixel:fn(){return mix(#x161B22,#xFFFFFF,self.light)}}
                            View{width:0 height:0 visible:false
                                rm_browse:=mod.widgets.robotmanager.Action{width:0 height:0 visible:false text:"Overview"}
                                rm_configure_mode:=mod.widgets.robotmanager.Action{width:0 height:0 visible:false text:"Params & config"}
                            }
                            rm_config_box:=View{width:0 height:0 visible:false
                                rm_configurations:=mod.widgets.robotmanager.Body{text:"Saved configurations"}
                                rm_devices:=mod.widgets.robotmanager.Pick{labels:["Select"]}
                            }
                            ScrollYView{width:Fill height:Fill flow:Down
                                View{width:Fill height:Fit flow:Down spacing:8
                                    rm_context:=View{width:Fill height:Fit flow:Down spacing:8}
                                    rm_cfg_header:=View{width:Fill height:30 flow:Overlay visible:false
                                        rm_cfg_toggle:=mod.widgets.robotmanager.Action{
                                            width:Fill height:30 min_height:30
                                            align:Align{x:0.0 y:0.5}
                                            padding:Inset{left:10. right:10. top:0. bottom:0.}
                                            text:"▸ 基座与场景配置"
                                        }
                                        View{
                                            width:Fill height:30 flow:Right align:Align{y:0.5}
                                            padding:Inset{left:10. right:10. top:0. bottom:0.} spacing:6.
                                            rm_cfg_ghost:=Label{
                                                width:Fit height:Fit padding:0. text:"▸ 基座与场景配置"
                                                draw_text+:{
                                                    color:#x00000000
                                                    text_style:mod.widgets.robotmanager.Text{font_size:10.5}
                                                }
                                            }
                                            View{
                                                width:16 height:30 align:Align{x:0.5 y:0.5}
                                                rm_cfg_help:=View{
                                                    width:16 height:16 align:Align{x:0.5 y:0.5}
                                                    show_bg:true
                                                    draw_bg+:{
                                                        pixel:fn(){
                                                            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
                                                            sdf.circle(self.rect_size.x*0.5,self.rect_size.y*0.5,self.rect_size.x*0.5-0.8)
                                                            sdf.fill_keep(#xE8ECF2)
                                                            sdf.stroke(#x8E98A8,1.0)
                                                            return sdf.result
                                                        }
                                                    }
                                                    Label{
                                                        width:Fit height:Fit padding:0. text:"?"
                                                        draw_text+:{
                                                            color:#x4B5565
                                                            text_style:mod.widgets.robotmanager.Text{font_size:9.5}
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    rm_cfg_body:=View{width:Fill height:Fit flow:Down spacing:6 visible:false
                                        rm_base_lbl:=mod.widgets.robotmanager.Body{text:"选择基座"}
                                        rm_base_pick:=mod.widgets.robotmanager.Pick{labels:["固定基座","自由基座"]}
                                        rm_scene_title:=mod.widgets.robotmanager.Body{text:"选择匹配场景（按基座自动过滤）"}
                                        rm_scenes:=mod.widgets.robotmanager.Pick{labels:["选择匹配场景"]}
                                        rm_new_scene_lbl:=mod.widgets.robotmanager.Body{text:"── 如需新建场景（可选） ──"}
                                        rm_cfg_name_lbl:=mod.widgets.robotmanager.Body{text:"新场景名称（如：G1 抓木块）"}
                                        rm_cfg_name:=TextInput{
                                            width:Fill height:32 min_height:32 margin:0
                                            padding:Inset{left:8. right:8. top:6. bottom:6.}
                                            text:"" empty_text:"输入新场景名称…"
                                        }
                                        rm_configure:=mod.widgets.robotmanager.Primary{width:Fill text:"+ 新建并保存场景"}
                                    }
                                    rm_detail_header:=View{width:Fill height:30 flow:Right visible:false
                                        rm_detail_section_toggle:=mod.widgets.robotmanager.Action{
                                            width:Fill height:30 min_height:30
                                            align:Align{x:0.0 y:0.5}
                                            padding:Inset{left:10. right:10. top:0. bottom:0.}
                                            text:"▸ 模型详情与版本管理"
                                        }
                                    }
                                    rm_detail_body:=View{width:Fill height:Fit flow:Down spacing:6 visible:false}
                                }
                            }
                            rm_footer_box:=View{width:Fill height:Fit flow:Down spacing:6
                                rm_active_scene_hint:=mod.widgets.robotmanager.Caption{text:"" max_lines:2}
                                View{width:Fill height:32 flow:Right spacing:6
                                    rm_training:=mod.widgets.robotmanager.Primary{width:Fill text:"Training →"}
                                    rm_assembly:=mod.widgets.robotmanager.Action{width:Fill text:"Assembly →"}
                                }
                                rm_status:=mod.widgets.robotmanager.Caption{text:"" max_lines:3}
                            }
                        }
                    }
                    }
                }
                rm_physical_page:=View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0} visible:false padding:16
                    View{width:Fill{max:1280.0} height:Fill flow:Down spacing:12
                        mod.widgets.robotmanager.SurfaceCard{width:Fill height:Fit flow:Right{wrap:true} spacing:8 padding:Inset{left:14 right:14 top:10 bottom:10} align:Align{y:0.5}
                            rm_phys_header_title:=mod.widgets.robotmanager.Title{width:Fill text:"实体设备与 Zenoh 发现"}
                            rm_phys_btn_register:=mod.widgets.robotmanager.Primary{width:Fit height:32 text:"+ 注册实体机 (向导)"}
                            rm_btn_telemetry_toggle:=mod.widgets.robotmanager.Action{width:Fit height:32 text:"连接实时遥测"}
                            rm_btn_scout_zenoh:=mod.widgets.robotmanager.Action{width:Fit height:32 text:"扫描 Zenoh 在线设备"}
                        }
                        rm_phys_telemetry_strip:=View{width:Fill height:Fit flow:Down}
                        rm_phys_lowstate_strip:=View{width:Fill height:Fit flow:Down}
                        rm_discovered_section:=mod.widgets.robotmanager.SurfaceCard{width:Fill height:Fit flow:Down visible:false spacing:6
                            rm_discovered_caption:=mod.widgets.robotmanager.Caption{text:"Zenoh 发现结果（导入后仍需人工核验机身铭牌 MAC 完成 R1 确认）"}
                            rm_discovered_cards:=View{width:Fill height:Fit flow:Down spacing:6}
                        }
                        View{width:Fill height:Fill flow:Right spacing:14
                            View{width:Fill height:Fill flow:Down spacing:10
                                rm_fleet_empty:=mod.widgets.robotmanager.Body{max_lines:2 text:"尚未登记实体机器人 — 点击右上角「+ 注册实体机 (向导)」按机型快速接入。"}
                                ScrollYView{width:Fill height:Fill flow:Down
                                    rm_fleet_cards:=View{width:Fill height:Fit flow:Down spacing:12 padding:Inset{right:6 bottom:12}}
                                }
                                rm_physical_status:=mod.widgets.robotmanager.Caption{max_lines:6 text:""}
                            }
                            rm_phys_inspector:=mod.widgets.robotmanager.InspectorDrawer{width:400 height:Fill visible:false
                                ScrollYView{width:Fill height:Fill flow:Down
                                    View{width:Fill height:Fit flow:Down spacing:10 padding:Inset{right:6 bottom:12}
                                        rm_phys_insp_header:=View{width:Fill height:Fit flow:Down spacing:6}
                                        rm_phys_insp_kv:=View{width:Fill height:Fit flow:Down spacing:6}
                                        mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down spacing:6
                                            rm_telemetry_4layer_card:=mod.widgets.robotmanager.Body{max_lines:4 text:"四层遥测 [未连接 · WAIT_DEVICE]：— / 未上报"}
                                            rm_telemetry_lowstate_card:=mod.widgets.robotmanager.Body{max_lines:4 text:"[WAIT_DEVICE] FSM: — / 未上报 | BMS: — / 未上报"}
                                        }
                                        View{width:Fill height:Fit flow:Right{wrap:true} spacing:6
                                            rm_btn_doctor_tier0:=mod.widgets.robotmanager.Action{width:Fit text:"Tier-0 只读体检"}
                                            rm_btn_doctor_tier1:=mod.widgets.robotmanager.Action{width:Fit text:"上电前安全预检 (Tier-1)"}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                rm_teleop_page:=View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0} visible:false padding:16
                    View{width:Fill{max:1280.0} height:Fill flow:Right spacing:16 align:Align{y:0.0}
                        mod.widgets.robotmanager.SurfaceCard{width:Fill{weight:7.0} height:Fit flow:Down padding:20 spacing:12
                            rm_teleop_title:=mod.widgets.robotmanager.Title{width:Fill text:"内嵌遥操测试（仅测试模式 · 不创建任务 / 不写数据集）"}
                            View{width:Fill height:Fit flow:Right spacing:12 align:Align{y:0.0}
                                View{width:Fill height:Fit flow:Down spacing:4
                                    rm_teleop_lbl_target:=mod.widgets.robotmanager.FieldLabel{text:"控制目标"}
                                    rm_teleop_target_pick:=mod.widgets.robotmanager.Pick{width:Fill labels:["仿真遥操测试 (Sim)","已选实体机遥操测试 (Physical)"]}
                                }
                                View{width:Fill height:Fit flow:Down spacing:4
                                    rm_teleop_lbl_source:=mod.widgets.robotmanager.FieldLabel{text:"指令来源"}
                                    rm_teleop_source_pick:=mod.widgets.robotmanager.Pick{width:Fill labels:["页面模拟遥操","PICO 4 / WebXR","USB 主臂直连 (SO-100/101)","内置合成轨迹 (Synthetic)"]}
                                }
                            }
                            rm_teleop_serial_row:=View{width:Fill height:Fit flow:Down visible:false
                                mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Right{wrap:true} spacing:8 padding:10 align:Align{y:0.5}
                                    rm_teleop_serial_leader_port:=mod.widgets.robotmanager.Input{width:190 empty_text:"Leader 串口 (COM4 / /dev/ttyACM1)"}
                                    rm_teleop_serial_calib:=mod.widgets.robotmanager.Input{width:220 empty_text:"标定 JSON 路径（可选）"}
                                    rm_teleop_serial_check_btn:=mod.widgets.robotmanager.Action{width:Fit text:"只读检测主臂串口"}
                                    mod.widgets.robotmanager.Caption{width:Fit text:"1,000,000 bps"}
                                }
                            }
                            rm_teleop_synthetic_hint:=mod.widgets.robotmanager.Caption{max_lines:2 visible:false text:"内置合成测试轨迹 (Synthetic Leader · 无需物理主臂，仅用于仿真链路联调，标记 OFFLINE_MOCK / PC_REAL)"}
                            mod.widgets.robotics.PairHighlightCard{width:Fill height:Fit flow:Down padding:12
                                rm_teleop_pairing_card:=mod.widgets.robotmanager.Body{max_lines:4 text:"WebXR 配对：未启动 · 仅连通测试，不写入数据集或创建任务"}
                            }
                            mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:12 spacing:6
                                rm_teleop_pose_card:=mod.widgets.robotmanager.Body{max_lines:4 text:"实时位姿：未启动"}
                                mod.widgets.web.Hairline{}
                                rm_teleop_status_card:=mod.widgets.robotmanager.Caption{max_lines:4 text:"未启动（测试模式不创建任务、不写数据集）"}
                            }
                        }
                        mod.widgets.robotmanager.SurfaceCard{width:Fill{weight:5.0} height:Fit flow:Down padding:20 spacing:12
                            mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:12 spacing:8
                                rm_teleop_grp_session:=mod.widgets.robotmanager.FieldLabel{text:"会话控制"}
                                View{width:Fill height:Fit flow:Right{wrap:true} spacing:8
                                    rm_teleop_start_btn:=mod.widgets.robotmanager.Primary{width:Fit text:"启动遥操测试"}
                                    rm_teleop_stop_btn:=mod.widgets.robotmanager.Action{width:Fit text:"停止"}
                                    rm_teleop_rotate_pin_btn:=mod.widgets.robotmanager.Ghost{width:Fit text:"轮换 6 位 PIN"}
                                }
                            }
                            mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:12 spacing:8
                                rm_teleop_grp_calib:=mod.widgets.robotmanager.FieldLabel{text:"标定与门禁测试"}
                                View{width:Fill height:Fit flow:Right{wrap:true} spacing:8
                                    rm_teleop_calibrate_btn:=mod.widgets.robotmanager.Action{width:Fit text:"头显/手柄标定"}
                                    rm_teleop_grip_btn:=mod.widgets.robotmanager.Action{width:Fit text:"握持使能: 关 (松手即停)"}
                                    rm_teleop_nudge_safe_btn:=mod.widgets.robotmanager.Action{width:Fit text:"+4cm 安全位姿测试"}
                                    rm_teleop_nudge_jump_btn:=mod.widgets.robotmanager.Action{width:Fit text:"+18cm 触发 10cm 防跳变"}
                                    rm_teleop_gripper_btn:=mod.widgets.robotmanager.Action{width:Fit text:"夹爪: 开 (0.00)"}
                                }
                            }
                            mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:12 spacing:8
                                rm_teleop_grp_estop:=mod.widgets.robotmanager.FieldLabel{text:"急停区"}
                                View{width:Fill height:Fit flow:Right{wrap:true} spacing:8
                                    rm_teleop_estop_btn:=mod.widgets.robotics.Danger{width:Fit visible:false text:"■ 急停"}
                                    rm_teleop_rearm_btn:=mod.widgets.robotmanager.Action{width:Fit visible:false text:"复位解锁"}
                                }
                            }
                        }
                    }
                }
                rm_hw_page:=View{width:Fill height:Fill flow:Down visible:false padding:14 spacing:12
                    mod.widgets.web.SegmentedRail{
                        rm_hw_grp_calib:=mod.widgets.robotmanager.Action{width:Fit text:"1. 关节标定向导 (SO-100/101)"}
                        rm_hw_grp_nano:=mod.widgets.robotmanager.Action{width:Fit text:"2. Nano 底盘总线 (Feetech)"}
                        rm_hw_grp_mirror:=mod.widgets.robotmanager.Action{width:Fit text:"3. 实时 3D 镜像与操作"}
                    }
                    rm_hw_calib_box:=View{width:Fill height:Fill flow:Right spacing:14 visible:true
                        mod.widgets.robotmanager.SurfaceCard{width:Fill{weight:5.0} height:Fill flow:Down padding:14 spacing:8
                            View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                rm_hw_viewport_hint:=mod.widgets.robotmanager.Title{width:Fill text:"标定 3D 实时镜像"}
                                rm_hw_viewport_badge:=mod.widgets.robotmanager.StatusChip{}
                            }
                            rm_hw_viewport:=mod.widgets.RobotView{keyboard_controls:false width:Fill height:Fill
                                sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B
                            }
                            mod.widgets.web.Hairline{}
                            rm_hw_steps_lbl:=mod.widgets.robotmanager.Caption{max_lines:2 text:"配置 → 设备 → 标定 → 相机 → 录制"}
                            rm_hw_calib_inst:=mod.widgets.robotmanager.Body{max_lines:3 text:"依次转动全部 6 个关节扫过完整行程 (WAIT_DEVICE)"}
                        }
                        ScrollYView{width:Fill{weight:7.0} min_width:480 height:Fill flow:Down
                            View{width:Fill height:Fit flow:Down spacing:12 padding:Inset{right:6 bottom:12}
                                mod.widgets.robotmanager.SurfaceCard{width:Fill height:Fit flow:Down padding:16 spacing:8
                                    rm_rig_title:=mod.widgets.robotmanager.Title{text:"主从串口套件参数配置 (Rig)"}
                                    View{width:Fill height:Fit flow:Down spacing:4
                                        rm_rig_lbl_type:=mod.widgets.robotmanager.FieldLabel{text:"机器人类型"}
                                        rm_rig_robot_type:=mod.widgets.robotmanager.Input{empty_text:"机器人类型（so100 或 so101）"}
                                    }
                                    View{width:Fill height:Fit flow:Right spacing:10
                                        View{width:Fill height:Fit flow:Down spacing:4
                                            rm_rig_lbl_follower:=mod.widgets.robotmanager.FieldLabel{text:"从臂串口 (Follower)"}
                                            rm_rig_follower:=mod.widgets.robotmanager.Input{width:Fill empty_text:"从臂串口（COM3 / /dev/ttyACM0）"}
                                        }
                                        View{width:Fill height:Fit flow:Down spacing:4
                                            rm_rig_lbl_leader:=mod.widgets.robotmanager.FieldLabel{text:"主臂串口 (Leader)"}
                                            rm_rig_leader:=mod.widgets.robotmanager.Input{width:Fill empty_text:"主臂串口（COM4 / /dev/ttyACM1）"}
                                        }
                                    }
                                    View{width:Fill height:Fit flow:Right spacing:10
                                        View{width:Fill height:Fit flow:Down spacing:4
                                            rm_rig_lbl_cameras:=mod.widgets.robotmanager.FieldLabel{text:"相机编号或路径"}
                                            rm_rig_cameras:=mod.widgets.robotmanager.Input{empty_text:"相机编号或路径（如 0 或 /dev/video0）"}
                                        }
                                        View{width:Fill height:Fit flow:Down spacing:4
                                            rm_rig_lbl_task:=mod.widgets.robotmanager.FieldLabel{text:"录制任务描述"}
                                            rm_rig_task:=mod.widgets.robotmanager.Input{empty_text:"录制任务描述（必填）"}
                                        }
                                    }
                                    View{width:Fill height:Fit flow:Down spacing:4
                                        rm_rig_lbl_dest:=mod.widgets.robotmanager.FieldLabel{text:"输出数据集路径"}
                                        rm_rig_dest:=mod.widgets.robotmanager.Input{empty_text:"输出数据集绝对路径（必填）"}
                                    }
                                    View{width:Fill height:Fit flow:Right{wrap:true} align:Align{x:1.0 y:0.5} spacing:6
                                        rm_rig_save_btn:=mod.widgets.robotmanager.Primary{width:Fit text:"保存并应用串口套件 (Rig)"}
                                    }
                                    View{width:Fill height:Fit flow:Down spacing:4
                                        rm_rig_lbl_load_path:=mod.widgets.robotmanager.FieldLabel{text:"已有 Rig JSON 路径"}
                                        View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                            rm_rig_load_path:=mod.widgets.robotmanager.Input{width:Fill empty_text:"已有 Rig JSON 配置文件路径"}
                                            rm_rig_load_btn:=mod.widgets.robotmanager.Action{width:Fit text:"加载已有 Rig JSON…"}
                                        }
                                    }
                                }
                                mod.widgets.robotmanager.SurfaceCard{width:Fill height:Fit flow:Down padding:16 spacing:10
                                    rm_hw_calib_title:=mod.widgets.robotmanager.Title{text:"六关节零点与行程标定引导"}
                                    View{width:Fill height:Fit flow:Right spacing:8
                                        mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:10 spacing:4
                                            rm_hw_joint_0:=mod.widgets.robotmanager.Caption{max_lines:1 text:"joint_0 · 待扫行程 0%"}
                                            rm_hw_joint_slider_0:=mod.widgets.web.Slider{min:-90.0 max:90.0 step:1.0}
                                        }
                                        mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:10 spacing:4
                                            rm_hw_joint_1:=mod.widgets.robotmanager.Caption{max_lines:1 text:"joint_1 · 待扫行程 0%"}
                                            rm_hw_joint_slider_1:=mod.widgets.web.Slider{min:-90.0 max:90.0 step:1.0}
                                        }
                                    }
                                    View{width:Fill height:Fit flow:Right spacing:8
                                        mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:10 spacing:4
                                            rm_hw_joint_2:=mod.widgets.robotmanager.Caption{max_lines:1 text:"joint_2 · 待扫行程 0%"}
                                            rm_hw_joint_slider_2:=mod.widgets.web.Slider{min:-90.0 max:90.0 step:1.0}
                                        }
                                        mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:10 spacing:4
                                            rm_hw_joint_3:=mod.widgets.robotmanager.Caption{max_lines:1 text:"joint_3 · 待扫行程 0%"}
                                            rm_hw_joint_slider_3:=mod.widgets.web.Slider{min:-90.0 max:90.0 step:1.0}
                                        }
                                    }
                                    View{width:Fill height:Fit flow:Right spacing:8
                                        mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:10 spacing:4
                                            rm_hw_joint_4:=mod.widgets.robotmanager.Caption{max_lines:1 text:"joint_4 · 待扫行程 0%"}
                                            rm_hw_joint_slider_4:=mod.widgets.web.Slider{min:-90.0 max:90.0 step:1.0}
                                        }
                                        mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:10 spacing:4
                                            rm_hw_joint_5:=mod.widgets.robotmanager.Caption{max_lines:1 text:"joint_5 · 待扫行程 0%"}
                                            rm_hw_joint_slider_5:=mod.widgets.web.Slider{min:-90.0 max:90.0 step:1.0}
                                        }
                                    }
                                    View{width:Fill height:Fit flow:Right{wrap:true} align:Align{x:1.0 y:0.5} spacing:8
                                        rm_hw_calib_restart:=mod.widgets.robotmanager.Action{width:Fit text:"重启当前步骤"}
                                        rm_hw_calib_advance:=mod.widgets.robotmanager.Primary{width:Fit text:"开始 / 继续标定"}
                                    }
                                    rm_hw_calib_status:=mod.widgets.robotmanager.Caption{max_lines:3 text:""}
                                }
                            }
                        }
                    }
                    rm_hw_nano_box:=View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0} visible:false padding:Inset{top:8}
                        mod.widgets.robotmanager.SurfaceCard{width:Fill{max:1280.0} height:Fit flow:Down padding:20 spacing:12
                            rm_nano_title:=mod.widgets.robotmanager.Title{text:"Adora Nano · Feetech 底盘串口与总线测试"}
                            mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:12 spacing:6
                                rm_nano_state_lbl:=mod.widgets.robotmanager.Body{max_lines:2 text:"状态：未连接 (WAIT_DEVICE)"}
                                rm_nano_detail_lbl:=mod.widgets.robotmanager.Caption{max_lines:3 text:"选择 USB 串口连接实体底盘，或使用仿真总线测试 (OFFLINE_MOCK)。提示：无位置反馈；按住手柄 L1 驱动、松手即停；总线测试不产生运动。"}
                                rm_nano_wheels_lbl:=mod.widgets.robotmanager.Caption{max_lines:2 text:"轮速指令计数：[0, 0, 0] · 应答：0"}
                            }
                            View{width:Fill height:Fit flow:Down spacing:4
                                rm_nano_lbl_port:=mod.widgets.robotmanager.FieldLabel{text:"底盘 USB 串口"}
                                View{width:Fill height:Fit flow:Flow.Right{wrap:true} spacing:8 align:Align{y:0.5}
                                    rm_nano_port_input:=mod.widgets.robotmanager.Input{width:340 empty_text:"USB 串口 (/dev/ttyACM0 或 COM3)"}
                                    rm_nano_scan_btn:=mod.widgets.robotmanager.Action{width:Fit text:"扫描串口"}
                                }
                            }
                            View{width:Fill height:Fit flow:Flow.Right{wrap:true} spacing:8
                                rm_nano_connect_btn:=mod.widgets.robotmanager.Primary{width:Fit text:"连接实体底盘"}
                                rm_nano_bus_test_btn:=mod.widgets.robotmanager.Action{width:Fit text:"仿真总线测试 (Bus test · OFFLINE_MOCK)"}
                                rm_nano_disconnect_btn:=mod.widgets.robotmanager.SoftDanger{width:Fit text:"断开底盘"}
                            }
                            rm_nano_status_lbl:=mod.widgets.robotmanager.Caption{max_lines:3 text:""}
                        }
                    }
                    rm_hw_mirror_box:=View{width:Fill height:Fill flow:Down visible:false spacing:8
                        mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Flow.Right{wrap:true} padding:8 spacing:6 align:Align{y:0.5}
                            rm_mirror_mode_3d:=mod.widgets.robotmanager.Action{width:Fit text:"Zenoh 实时 3D 镜像"}
                            rm_mirror_mode_operate:=mod.widgets.robotmanager.Action{width:Fit text:"实时相机与地图操作"}
                        }
                        rm_mirror_3d_box:=View{width:Fill height:Fill flow:Down spacing:6 visible:true
                            mod.widgets.robotmanager.SurfaceCard{width:Fill height:Fit flow:Flow.Right{wrap:true} padding:10 spacing:8 align:Align{y:0.5}
                                rm_mirror_next_src:=mod.widgets.robotmanager.Action{width:Fit text:"切换数据源"}
                                rm_mirror_stream_lbl:=mod.widgets.robotmanager.Body{width:Fill max_lines:2 text:"正在搜索 Zenoh 机器人"}
                            }
                            rm_mirror_viewport:=mod.widgets.RobotView{keyboard_controls:false width:Fill height:Fill
                                sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B
                            }
                            rm_mirror_joints_lbl:=mod.widgets.robotmanager.Caption{max_lines:6 text:""}
                        }
                        rm_operate_box:=View{width:Fill height:Fill flow:Down spacing:6 visible:false
                            mod.widgets.robotmanager.SurfaceCard{width:Fill height:Fit flow:Flow.Right{wrap:true} padding:10 spacing:6 align:Align{y:0.5}
                                rm_op_sim_start:=mod.widgets.robotmanager.Primary{width:Fit text:"启动 Nano 仿真"}
                                rm_op_sim_stop:=mod.widgets.robotmanager.Action{width:Fit text:"停止仿真"}
                                rm_op_sim_record:=mod.widgets.robotmanager.Action{width:Fit text:"● 录仿真"}
                                rm_op_sim_stop_rec:=mod.widgets.robotmanager.Action{width:Fit text:"■ 停录"}
                                rm_op_sim_save:=mod.widgets.robotmanager.Action{width:Fit text:"保存"}
                                rm_op_sim_discard:=mod.widgets.robotmanager.Action{width:Fit text:"丢弃"}
                                rm_op_live_src:=mod.widgets.robotmanager.Input{width:240 empty_text:"实时流地址 / 目录"}
                                rm_op_live_connect:=mod.widgets.robotmanager.Action{width:Fit text:"连接实时流"}
                                rm_op_live_disconnect:=mod.widgets.robotmanager.Action{width:Fit text:"断开实时流"}
                                rm_op_live_open_rec:=mod.widgets.robotmanager.Action{width:Fit text:"打开录制"}
                            }
                            rm_op_status_lbl:=mod.widgets.robotmanager.Caption{max_lines:2 text:""}
                            rm_operate_play:=mod.widgets.PlayScreen{
                                upper +: {
                                    grid +: {persistence_key: "rm-operate-camera-layout.json"}
                                    side +: {
                                        side_body +: {
                                            padding: Inset{left: 10. right: 12. top: 4. bottom: 8.}
                                            spacing: 1.0
                                            btn_good +: { padding: Inset{left: 10. right: 10. top: 5. bottom: 5.} }
                                            btn_bad +: { padding: Inset{left: 10. right: 10. top: 5. bottom: 5.} margin: Inset{top: 3.} }
                                            st_frames +: { height: 24 }
                                            st_dur +: { height: 24 }
                                            st_fps +: { height: 24 }
                                            st_drift +: { height: 24 }
                                            task_h +: { margin: Inset{top: 4. bottom: 0.} padding: 0.0 }
                                            task_t +: { padding: 0.0 }
                                            cur_h +: { margin: Inset{top: 4. bottom: 2.} padding: 0.0 }
                                            btn_del +: { padding: Inset{left: 10. right: 10. top: 5. bottom: 5.} margin: Inset{top: 2.} }
                                            btn_push +: { padding: Inset{left: 10. right: 10. top: 5. bottom: 5.} margin: Inset{top: 3.} }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                View{width:0 height:0 flow:Overlay
                    rm_toast:=Tooltip{content+:{padding:Inset{left:14 right:14 top:10 bottom:10} draw_bg+:{color:#xECFDF5 border_color:#x22C55E border_size:1.0 border_radius:6.0} tooltip_label+:{width:300 padding:0.0 max_lines:4 draw_text+:{color:#x14532D text_style:mod.widgets.robotmanager.Text{font_size:11.0}}}}}
                    rm_help_tip:=Tooltip{content+:{padding:Inset{left:10. right:10. top:6. bottom:6.} tooltip_label+:{width:Fit max_lines:1 text:"设置机器人能不能移动，并配好仿真场地。" draw_text+:{color:#x20242A text_style:mod.widgets.robotmanager.Text{font_size:10.5}}}}}
                    rm_confirm:=Modal{fade_ms:100 content+:{width:520 height:Fit flow:Down padding:20 spacing:14 show_bg:true
                        draw_bg+:{color:uniform(#xFFFFFF) border_color:uniform(#xCBD5E1) pixel:fn(){let sdf=Sdf2d.viewport(self.pos*self.rect_size) sdf.box(0.5,0.5,self.rect_size.x-1.,self.rect_size.y-1.,8.) sdf.fill_keep(self.color) sdf.stroke(self.border_color,1.) return sdf.result}}
                        rm_confirm_title:=mod.widgets.robotmanager.Title{text:"Confirm"}
                        mod.widgets.web.Hairline{}
                        rm_confirmation:=mod.widgets.robotmanager.Body{max_lines:14}
                        ScrollYView{width:Fill height:Fit max_height:300 flow:Down
                            rm_ref_blocked_list:=View{width:Fill height:Fit flow:Down spacing:6 visible:false}
                        }
                        View{width:Fill height:32 flow:Right align:Align{x:1.0 y:0.5} spacing:8
                            rm_cancel:=mod.widgets.robotmanager.Action{width:Fit min_width:96 text:"Cancel"}
                            rm_accept:=mod.widgets.robotmanager.Primary{width:Fit min_width:96 text:"Confirm"}
                        }
                    }}
                    rm_wizard_modal:=Modal{fade_ms:100 content+:{width:820 height:Fit max_height:780 flow:Down padding:20 spacing:12 show_bg:true
                        draw_bg+:{color:uniform(#xFFFFFF) border_color:uniform(#xCBD5E1) pixel:fn(){let sdf=Sdf2d.viewport(self.pos*self.rect_size) sdf.box(0.5,0.5,self.rect_size.x-1.,self.rect_size.y-1.,8.) sdf.fill_keep(self.color) sdf.stroke(self.border_color,1.) return sdf.result}}
                        View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                            rm_wizard_title:=mod.widgets.robotmanager.Title{width:Fill text:"注册实体机器人向导"}
                            rm_wizard_close:=mod.widgets.robotics.HelpBtn{text:"✕"}
                        }
                        mod.widgets.web.Hairline{}
                        ScrollYView{width:Fill height:Fit max_height:680 flow:Down
                            View{width:Fill height:Fit flow:Down spacing:10 padding:Inset{right:6 bottom:6}
                                rm_wizard_step1_box:=View{width:Fill height:Fit flow:Down spacing:10
                                    rm_wiz_step1_hint:=mod.widgets.robotmanager.Caption{max_lines:2 text:"第 1 步 / 共 2 步：请选择要接入的实体机器人机型（不同机型将进入专属配置路径，互不混杂）"}
                                    View{width:Fill height:Fit flow:Right spacing:10
                                        rm_wiz_preset_g1:=mod.widgets.robotmanager.Action{width:Fill height:68 min_height:68 align:Align{x:0.0 y:0.5} padding:Inset{left:14 right:14 top:10 bottom:10} label_walk:Walk{width:Fill height:Fit} label_align:Align{x:0.0 y:0.5} draw_text+:{max_lines:2 text_overflow:Ellipsis} text:"Unitree G1 双臂人形\n23-DoF + Dex1 · 以太网 / 局域网"}
                                        rm_wiz_preset_so101:=mod.widgets.robotmanager.Action{width:Fill height:68 min_height:68 align:Align{x:0.0 y:0.5} padding:Inset{left:14 right:14 top:10 bottom:10} label_walk:Walk{width:Fill height:Fit} label_align:Align{x:0.0 y:0.5} draw_text+:{max_lines:2 text_overflow:Ellipsis} text:"SO-101 桌面机械臂\n6-DoF · USB 串口直连"}
                                        rm_wiz_preset_so100:=mod.widgets.robotmanager.Action{width:Fill height:68 min_height:68 align:Align{x:0.0 y:0.5} padding:Inset{left:14 right:14 top:10 bottom:10} label_walk:Walk{width:Fill height:Fit} label_align:Align{x:0.0 y:0.5} draw_text+:{max_lines:2 text_overflow:Ellipsis} text:"SO-100 桌面机械臂\n6-DoF · USB 串口直连"}
                                    }
                                    View{width:Fill height:Fit flow:Right spacing:10
                                        rm_wiz_preset_nano:=mod.widgets.robotmanager.Action{width:Fill height:68 min_height:68 align:Align{x:0.0 y:0.5} padding:Inset{left:14 right:14 top:10 bottom:10} label_walk:Walk{width:Fill height:Fit} label_align:Align{x:0.0 y:0.5} draw_text+:{max_lines:2 text_overflow:Ellipsis} text:"Adora Nano 双臂移动机器人\nUSB 底盘与串口总线"}
                                        rm_wiz_preset_custom:=mod.widgets.robotmanager.Action{width:Fill height:68 min_height:68 align:Align{x:0.0 y:0.5} padding:Inset{left:14 right:14 top:10 bottom:10} label_walk:Walk{width:Fill height:Fit} label_align:Align{x:0.0 y:0.5} draw_text+:{max_lines:2 text_overflow:Ellipsis} text:"自定义扩展机型\n高级手动配置"}
                                    }
                                }
                                rm_wizard_step2_box:=View{width:Fill height:Fit flow:Down spacing:8 visible:false
                                    View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}
                                        rm_wizard_back_step1:=mod.widgets.robotmanager.Action{width:Fit text:"← 重选机型"}
                                        rm_wizard_preset_summary:=mod.widgets.robotmanager.Body{width:Fill max_lines:2 text:"已选机型：Unitree G1 双臂人形"}
                                    }
                                    rm_wiz_name_lbl:=mod.widgets.robotmanager.FieldLabel{text:"设备显示名称"}
                                    rm_onboard_name:=mod.widgets.robotmanager.Input{empty_text:"机器人名称（如 G1 Lab 1）"}
                                    rm_onboard_profile_row:=View{width:Fill height:Fit flow:Down spacing:4 visible:false
                                        rm_wiz_profile_lbl:=mod.widgets.robotmanager.FieldLabel{text:"机器人本体配置 (Profile ID)"}
                                        rm_onboard_profile:=mod.widgets.robotmanager.Input{empty_text:"Profile ID（如 unitree_g1_23dof_dex1_real）"}
                                    }
                                    rm_onboard_transport_row:=View{width:Fill height:Fit flow:Down spacing:4
                                        rm_wiz_transport_lbl:=mod.widgets.robotmanager.FieldLabel{text:"连接方式"}
                                        rm_onboard_transport_pick:=mod.widgets.robotmanager.Pick{labels:["网线直连电脑","SSH 机载板转发","已有 ARP + Zenoh 网关","USB 串口直连 (SO-100 / SO-101)"]}
                                    }
                                    rm_onboard_net_group:=mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:12 spacing:8
                                        View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                                            rm_onboard_source_help:=mod.widgets.robotmanager.Caption{width:Fill max_lines:3 text:"从哪找：网卡名看系统网络设置；G1 出厂默认 IP 为 192.168.123.164，系统会自动拼接状态端口 :7447。"}
                                            rm_wizard_scout_btn:=mod.widgets.robotmanager.Action{width:Fit text:"扫描局域网在线设备"}
                                        }
                                        View{width:Fill height:Fit flow:Right spacing:10
                                            View{width:Fill height:Fit flow:Down spacing:4
                                                rm_onboard_label_a:=mod.widgets.robotmanager.FieldLabel{text:"本机插网线的网卡名"}
                                                rm_onboard_endpoint_a:=mod.widgets.robotmanager.Input{empty_text:"本地网卡名（如 eth0）"}
                                            }
                                            View{width:Fill height:Fit flow:Down spacing:4
                                                rm_onboard_label_b:=mod.widgets.robotmanager.FieldLabel{text:"机器人 IP 地址"}
                                                rm_onboard_endpoint_b:=mod.widgets.robotmanager.Input{empty_text:"机器人 IPv4 / Host（如 192.168.123.164）"}
                                            }
                                        }
                                    }
                                    rm_phys_serial_group:=mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:12 spacing:8 visible:false
                                        View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                                            rm_phys_scan_ports_btn:=mod.widgets.robotmanager.Action{width:Fit text:"扫描本机 USB 串口"}
                                            rm_phys_ports_pick:=mod.widgets.robotmanager.Pick{width:Fill labels:["点击左侧扫描串口…"]}
                                        }
                                        View{width:Fill height:Fit flow:Right spacing:10
                                            View{width:Fill height:Fit flow:Down spacing:4
                                                rm_wiz_follower_lbl:=mod.widgets.robotmanager.FieldLabel{text:"Follower 从臂串口"}
                                                rm_phys_follower_port:=mod.widgets.robotmanager.Input{empty_text:"COM3 或 /dev/ttyACM0"}
                                            }
                                            View{width:Fill height:Fit flow:Down spacing:4
                                                rm_wiz_leader_lbl:=mod.widgets.robotmanager.FieldLabel{text:"Leader 主臂串口（可选，主从遥操用）"}
                                                rm_phys_leader_port:=mod.widgets.robotmanager.Input{empty_text:"COM4 或 /dev/ttyACM1"}
                                            }
                                        }
                                        View{width:Fill height:Fit flow:Right spacing:10
                                            View{width:Fill height:Fit flow:Down spacing:4
                                                rm_wiz_calib_lbl:=mod.widgets.robotmanager.FieldLabel{text:"标定目录 / JSON（可选）"}
                                                rm_phys_calib_dir:=mod.widgets.robotmanager.Input{empty_text:"data/so101/calibration.json"}
                                            }
                                            View{width:Fill height:Fit flow:Down spacing:4
                                                rm_wiz_baud_lbl:=mod.widgets.robotmanager.FieldLabel{text:"波特率 (bps，舵机默认 1000000 不用改)"}
                                                rm_phys_baud_rate:=mod.widgets.robotmanager.Input{empty_text:"1000000"}
                                            }
                                        }
                                        rm_wiz_serial_caption:=mod.widgets.robotmanager.Caption{max_lines:3 text:"全程无需 IP、MAC 或 Zenoh。未插线时诚实保持 WAIT_DEVICE，不会触发串口 DTR 复位。"}
                                    }
                                    rm_onboard_effective_endpoint:=mod.widgets.robotmanager.Caption{max_lines:2 text:"生效状态通道：tcp/192.168.123.164:7447（自动补全）"}
                                    rm_onboard_mac_group:=mod.widgets.robotmanager.SubCard{width:Fill height:Fit flow:Down padding:12 spacing:6
                                        rm_wiz_mac_lbl:=mod.widgets.robotmanager.FieldLabel{text:"机身铭牌 MAC 地址（防误控同型号他机）"}
                                        rm_onboard_mac_input:=mod.widgets.robotmanager.Input{empty_text:"物理 MAC（AA:BB:CC:DD:EE:FF）"}
                                        rm_onboard_mac_confirm_chk:=mod.widgets.robotmanager.CheckBox{width:Fill text:"R1 已核验机身铭牌 MAC 与上方一致"}
                                    }
                                    rm_wizard_error_lbl:=mod.widgets.robotmanager.Caption{max_lines:3 text:""}
                                    View{width:Fill height:Fit flow:Right align:Align{x:1.0 y:0.5} spacing:8
                                        rm_onboard_cancel_edit_btn:=mod.widgets.robotmanager.Action{width:Fit text:"取消编辑" visible:false}
                                        rm_onboard_save_btn:=mod.widgets.robotmanager.Primary{width:Fit min_width:140 height:34 min_height:34 padding:Inset{left:18 right:18 top:0 bottom:0} text:"保存登记"}
                                    }
                                }
                            }
                        }
                    }}
                }
            }
        })
    }
    pub fn create(vm: &mut ScriptVm) -> Self {
        Self::create_with_physical(vm, crate::physical_tab::PhysicalTabState::load_default())
    }
    pub(crate) fn create_with_physical(
        vm: &mut ScriptVm,
        physical: crate::physical_tab::PhysicalTabState,
    ) -> Self {
        let value = Self::template(vm);
        Self {
            root: WidgetRef::script_from_value(vm, value),
            mode: Mode::Browse,
            language: Language::English,
            selected: None,
            selected_device: None,
            builtin_rows: vec![],
            rows: vec![],
            fallback_device_rows: vec![],
            device_refs: vec![],
            scene_refs: vec![],
            list_signature: String::new(),
            fields: BTreeMap::new(),
            drafts: BTreeMap::new(),
            import_id: unique("robot"),
            revision_import: false,
            category: 7,
            filter_chip: 0,
            thumbnails_loaded: false,
            base: 0,
            show_archived: false,
            loader: PreviewLoader::default(),
            preview_key: String::new(),
            preview_loaded: false,
            last_revision: u64::MAX,
            last_import: String::new(),
            pending: None,
            pending_configuration: None,
            navigation: None,
            dialog: None,
            theme: None,
            toast: None,
            toast_shown: false,
            toast_is_error: false,
            last_scene_hint: String::new(),
            serial: 0,
            config_section_expanded: false,
            detail_section_expanded: false,
            details_expanded: false,
            metadata_expanded: false,
            import_options_expanded: false,
            sim_runner: SimRunner::default(),
            sim_outcome: None,
            sim_playing: false,
            sim_play_started: None,
            sim_frame_idx: 0,
            refresh_spin_started: None,
            physical,
            fleet_cards_sig: String::new(),
            fleet_edit_btns: Vec::new(),
            fleet_probe_btns: Vec::new(),
            fleet_default_btns: Vec::new(),
            fleet_delete_btns: Vec::new(),
            last_transport_idx: usize::MAX,
            last_ep_preview_key: String::new(),
            discovered_cards_sig: String::new(),
            discovered_import_btns: Vec::new(),
            teleop: dorobot_robotics_ui::unified_orchestration::teleop_test::TeleopTestSession::new(
                "unitree_g1_23dof_dex1",
            ),
            teleop_sim_grip_held: false,
            teleop_sim_gripper_closed: false,
            unified_list_sig: String::new(),
            unified_sim_open_btns: Vec::new(),
            unified_phys_open_btns: Vec::new(),
            unified_teleop_btns: Vec::new(),
            last_host_estop_epoch: dorobot_studio_core::whole_body::host_estop_epoch(),
            last_host_estop_clear_epoch: dorobot_studio_core::whole_body::host_estop_clear_epoch(),
            rearm_feedback: None,
            hw_loader: dorobot_studio_core::data::robot_model::RobotModelLoader::default(),
            hw_urdf_loaded: None,
            hw_urdf_ready: false,
            hw_nano_active: false,
            mirror_model: None,
            mirror_desired_model: None,
            mirror_loaded_model: None,
            mirror_loader: dorobot_studio_core::data::robot_model::RobotModelLoader::default(),
            mirror_applied: None,
            mirror_model_error: None,
            operate_localizer: dorobot_studio_core::i18n::Localizer::default(),
            pending_leave: None,
            pending_physical_delete: None,
            selected_list_item: None,
            unified_inspect_btns: Vec::new(),
            list_insp_close_btn: None,
            list_insp_action_open: None,
            list_insp_action_teleop: None,
            list_insp_action_edit: None,
            list_insp_action_probe: None,
            list_insp_action_default: None,
            list_insp_action_delete: None,
            list_insp_action_copy_id: None,
            fleet_select_btns: Vec::new(),
            phys_insp_close_btn: None,
            phys_insp_sig: String::new(),
            list_insp_sig: String::new(),
            wizard_open: false,
            wizard_step: 1,
            wizard_preset: crate::physical_tab::OnboardingRobotPreset::UnitreeG1,
            scanned_serial_ports: Vec::new(),
            rm_kpi_strip_sig: String::new(),
            phys_kpi_strip_sig: String::new(),
            hw_calib_joint_deg: [0.0; 6],
            rm_ref_blocked_btns: Vec::new(),
        }
    }
    fn tr<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        if self.language == Language::Chinese {
            zh
        } else {
            en
        }
    }
    fn clicked(&self, cx: &mut Cx, path: &[LiveId], a: &Actions) -> bool {
        self.root.button(cx, path).clicked(a)
    }
    fn apply_toast_tone(&self, cx: &mut Cx) {
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        style::apply_toast_theme(cx, &self.root, light, self.toast_is_error);
    }
    fn notice(&mut self, cx: &mut Cx, text: &str) {
        self.toast_is_error = false;
        self.apply_toast_tone(cx);
        self.root.label(cx, ids!(rm_status)).set_text(cx, text);
        self.root.tooltip(cx, ids!(rm_toast)).set_text(cx, text);
        self.toast = Some(Instant::now() + Duration::from_secs(5));
        self.toast_shown = false;
    }
    fn notice_error(&mut self, cx: &mut Cx, text: &str) {
        self.toast_is_error = true;
        self.apply_toast_tone(cx);
        self.root.label(cx, ids!(rm_status)).set_text(cx, text);
        self.root.tooltip(cx, ids!(rm_toast)).set_text(cx, text);
        self.toast = Some(Instant::now() + Duration::from_secs(5));
        self.toast_shown = false;
    }
    fn remember(&mut self) {
        for (key, w) in &self.fields {
            if w.borrow::<TextInput>().is_some() {
                self.drafts.insert(key, w.as_text_input().text());
            } else if *key == "category" {
                self.category = w.as_drop_down().selected_item();
            } else if *key == "base" {
                self.base = w.as_drop_down().selected_item();
            }
        }
    }
    fn input(&self, key: &str) -> String {
        self.fields
            .get(key)
            .map(|w| w.as_text_input().text())
            .or_else(|| self.drafts.get(key).cloned())
            .unwrap_or_default()
            .trim()
            .into()
    }
    fn append(&mut self, cx: &mut Cx, parent: &WidgetRef, w: WidgetRef) {
        self.serial += 1;
        dorobot_robotics_ui::append_web_child(
            cx,
            parent,
            LiveId::from_str(&format!("rm_item_{}", self.serial)),
            w,
        );
    }
    fn body(&mut self, cx: &mut Cx, parent: &WidgetRef, text: &str) {
        let w = cx.with_vm(|vm| {
            let v = vm.eval(dynamic_script(DynamicWidget::Body));
            WidgetRef::script_from_value(vm, v)
        });
        if text.len() > 1000 {
            let mut label = w.clone();
            script_apply_eval!(cx,label,{max_lines:4096});
        }
        w.set_text(cx, text);
        self.append(cx, parent, w);
    }
    fn heading(&mut self, cx: &mut Cx, parent: &WidgetRef, text: &str) {
        let w=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotmanager.Title{text:""}});WidgetRef::script_from_value(vm,value)});
        w.set_text(cx, text);
        self.append(cx, parent, w);
    }
    fn field(&mut self, cx: &mut Cx, parent: &WidgetRef, key: &'static str, zh: &str, en: &str) {
        let label = self.tr(zh, en).to_string();
        self.body(cx, parent, &label);
        let w = cx.with_vm(|vm| {
            let v = vm.eval(dynamic_script(DynamicWidget::Input));
            WidgetRef::script_from_value(vm, v)
        });
        w.as_text_input()
            .set_text(cx, self.drafts.get(key).map(String::as_str).unwrap_or(""));
        if let Some(id) = match key {
            "package" => Some("rm_browse_package"),
            "urdf" => Some("rm_browse_urdf"),
            "srdf" => Some("rm_browse_srdf"),
            _ => None,
        } {
            let row=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:34 flow:Right spacing:6 align:Align{y:0.5}}});WidgetRef::script_from_value(vm,value)});
            self.append(cx, &row, w.clone());
            self.action(cx, &row, id, "选择", "Choose");
            let mut button = row.widget(cx, &[LiveId::from_str(id)]);
            script_apply_eval!(cx,button,{width:72 height:34 min_height:34});
            self.append(cx, parent, row);
            self.fields.insert(key, w);
            return;
        }
        self.append(cx, parent, w.clone());
        self.fields.insert(key, w);
    }
    fn action(&mut self, cx: &mut Cx, parent: &WidgetRef, id: &str, zh: &str, en: &str) {
        let w = cx.with_vm(|vm| {
            let kind = if matches!(id, "rm_import" | "rm_configure" | "rm_run_sim") {
                DynamicWidget::Primary
            } else {
                DynamicWidget::Action
            };
            let v = vm.eval(dynamic_script(kind));
            WidgetRef::script_from_value(vm, v)
        });
        w.set_text(cx, self.tr(zh, en));
        dorobot_robotics_ui::append_web_child(cx, parent, LiveId::from_str(id), w);
    }
    fn picker(
        &mut self,
        cx: &mut Cx,
        parent: &WidgetRef,
        key: &'static str,
        labels: Vec<String>,
        index: usize,
    ) {
        let w = cx.with_vm(|vm| {
            let v = vm.eval(dynamic_script(DynamicWidget::Pick));
            WidgetRef::script_from_value(vm, v)
        });
        w.as_drop_down().set_labels(cx, labels);
        w.as_drop_down().set_selected_item(cx, index);
        self.append(cx, parent, w.clone());
        self.fields.insert(key, w);
    }
    fn category_name(&self, index: usize) -> &str {
        const ZH: [&str; 8] = [
            "人形",
            "四足",
            "轮式",
            "固定机械臂",
            "双臂整体",
            "移动操作",
            "夹爪附件",
            "其它",
        ];
        const EN: [&str; 8] = [
            "Humanoid",
            "Quadruped",
            "Wheeled",
            "Fixed arm",
            "Dual-arm body",
            "Mobile manipulator",
            "Gripper attachment",
            "Other",
        ];
        if self.language == Language::Chinese {
            ZH[index]
        } else {
            EN[index]
        }
    }
    fn switch(&mut self, cx: &mut Cx, s: &RoboticsSnapshot, mode: Mode) {
        self.remember();
        self.mode = mode;
        if mode == Mode::Configure {
            self.config_section_expanded = true;
            self.detail_section_expanded = true;
        }
        self.build(cx, s);
        self.preview_key.clear();
        self.refresh_preview(cx, s);
    }
    fn build(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        self.fields.clear();
        let parent = self.root.widget(cx, ids!(rm_context));
        if let Some(mut v) = parent.borrow_mut::<View>() {
            v.children.clear();
        }
        cx.widget_tree_mark_dirty(parent.widget_uid());
        let detail_parent = self.root.widget(cx, ids!(rm_detail_body));
        if let Some(mut v) = detail_parent.borrow_mut::<View>() {
            v.children.clear();
        }
        cx.widget_tree_mark_dirty(detail_parent.widget_uid());
        let asset = self
            .selected
            .as_ref()
            .and_then(|r| s.resources.robot_assets.get(&r.key()));
        match self.mode {
            Mode::Import => {
                self.action(
                    cx,
                    &parent,
                    "rm_back_to_browse",
                    "← 返回机器人详情",
                    "← Back",
                );
                let title = self
                    .tr(
                        if self.revision_import {
                            "导入新版本"
                        } else {
                            "导入机器人模型"
                        },
                        if self.revision_import {
                            "Import new version"
                        } else {
                            "Import robot model"
                        },
                    )
                    .to_string();
                self.heading(cx, &parent, &title);
                if !self.revision_import {
                    let step1 = self
                        .tr(
                            "第 1 步：一键填入内置机型（或直接在下方手填本地目录）",
                            "Step 1: Quick-fill a built-in robot (or enter a local package below)",
                        )
                        .to_string();
                    self.body(cx, &parent, &step1);
                    for preset in BUILTIN_IMPORT_PRESETS {
                        self.action(cx, &parent, preset.button_id, preset.zh_label, preset.en_label);
                    }
                }
                let step2 = self
                    .tr(
                        "第 2 步：确认模型名称、目录与 URDF 文件",
                        "Step 2: Confirm name, package folder, and URDF file",
                    )
                    .to_string();
                self.body(cx, &parent, &step2);
                self.field(cx, &parent, "name", "显示名称", "Display name");
                self.field(
                    cx,
                    &parent,
                    "package",
                    "资产包根目录",
                    "Package root directory",
                );
                self.field(
                    cx,
                    &parent,
                    "urdf",
                    "已导出的URDF文件",
                    "Exported URDF file",
                );
                self.action(
                    cx,
                    &parent,
                    "rm_import_options",
                    "可选描述与类型…",
                    "Optional description and type…",
                );
                if self.import_options_expanded {
                    self.field(cx, &parent, "srdf", "可选SRDF文件", "Optional SRDF file");
                }
                let step3 = self
                    .tr(
                        "第 3 步：确认分类与来源后点击「校验并导入」",
                        "Step 3: Confirm type & source, then click Validate and import",
                    )
                    .to_string();
                self.body(cx, &parent, &step3);
                self.picker(
                    cx,
                    &parent,
                    "category",
                    (0..8).map(|i| self.category_name(i).into()).collect(),
                    self.category,
                );
                if self.import_options_expanded {
                    self.field(
                        cx,
                        &parent,
                        "custom_category",
                        "其它类型名称（可选）",
                        "Other type name (optional)",
                    );
                }
                self.field(
                    cx,
                    &parent,
                    "source",
                    "来源（仓库、制造商或本地来源）",
                    "Source (repository, supplier or local origin)",
                );
                self.field(
                    cx,
                    &parent,
                    "license",
                    "许可证（未知时填写unknown）",
                    "License (enter unknown if unavailable)",
                );
                self.action(
                    cx,
                    &parent,
                    "rm_import",
                    "校验并导入",
                    "Validate and import",
                );
                let note=self.tr("仅目录包，最多4096文件/512MiB。不解压ZIP、不执行xacro、不下载资源、不运行硬件插件。","Directory packages, at most 4096 files/512MiB. No ZIP extraction, xacro execution, downloads or hardware plugins.").to_string();
                self.body(cx, &parent, &note);
            }
            Mode::Configure | Mode::Browse => {
                if let Some(asset) = asset {
                    self.heading(cx, &parent, &asset.meta.name);
                    let category = robot_assets::CATEGORIES
                        .iter()
                        .position(|v| *v == asset.category)
                        .map(|i| self.category_name(i))
                        .unwrap_or(&asset.category);
                    let summary = format!(
                        "{} · {} {} · {} {}",
                        category,
                        asset.joints.len(),
                        self.tr("个关节", "joints"),
                        asset.links.len(),
                        self.tr("个连杆", "links"),
                    );
                    self.body(cx, &parent, &summary);
                    let hint = self
                        .tr(
                            "试跑几秒检查关节运动与传感器是否正常，跑完可在 3D 画面回放动作。",
                            "Run a quick physics check first, then replay 3D motion or start a task below.",
                        )
                        .to_string();
                    self.body(cx, &parent, &hint);
                    self.action(
                        cx,
                        &parent,
                        "rm_run_sim",
                        if self.sim_runner.is_running() {
                            "物理仿真运行中…"
                        } else {
                            "▶ 运行物理仿真测试"
                        },
                        if self.sim_runner.is_running() {
                            "Running physics test…"
                        } else {
                            "▶ Run physics test"
                        },
                    );
                    if let Some(outcome) = self
                        .sim_outcome
                        .as_ref()
                        .filter(|o| o.asset_key == asset.meta.reference.key())
                        .cloned()
                    {
                        self.action(
                            cx,
                            &parent,
                            "rm_replay_sim",
                            "▶ 回放 3D 动作",
                            "▶ Replay 3D motion",
                        );
                        let status_tag = if outcome.passed {
                            self.tr("通过", "PASS")
                        } else {
                            self.tr("未通过", "FAIL")
                        };
                        let report_card = format!(
                            "{}：{}\n{}：{:.2} 秒（{} 个关节）\n{}：{:.4} rad",
                            self.tr("仿真结果", "Result"),
                            status_tag,
                            self.tr("仿真时长", "Duration"),
                            outcome.sim_seconds,
                            outcome.joint_count,
                            self.tr("跟踪误差", "Track RMSE"),
                            outcome.tracking_rmse_final_rad,
                        );
                        self.body(cx, &parent, &report_card);
                    }

                    // Static Base & Scene form (`rm_cfg_header` + `rm_cfg_body`) and detail toggle
                    // live outside `rm_context` so `rm_cfg_name` is never destroyed on rebuild.
                    self.fields.insert(
                        "configuration_name",
                        self.root.widget(cx, ids!(rm_cfg_name)),
                    );
                    if self.detail_section_expanded {
                        self.body(
                            cx,
                            &detail_parent,
                            &format!(
                                "{}: {} · v{}\n{}: {}\n{}: {}\n{}: {}",
                                self.tr("模型标识", "Model ID"),
                                asset.robot_name,
                                asset.meta.reference.version,
                                self.tr("来源", "Source"),
                                asset.source,
                                self.tr("许可证", "License"),
                                asset.license,
                                self.tr("根连杆", "Root link"),
                                asset.root_link,
                            ),
                        );
                        if let Some(mp) = &asset.mapped_profile_id {
                            self.body(
                                cx,
                                &detail_parent,
                                &format!(
                                    "{}: {mp}",
                                    self.tr("映射 Profile", "Mapped Profile")
                                ),
                            );
                        }
                        self.drafts.entry("meta_name").or_insert_with(|| asset.meta.name.clone());
                        self.drafts.entry("meta_profile").or_insert_with(|| {
                            asset.mapped_profile_id.clone().unwrap_or_default()
                        });
                        self.field(cx, &detail_parent, "meta_name", "修改显示名称", "Edit display name");
                        self.field(
                            cx,
                            &detail_parent,
                            "meta_profile",
                            "Profile 映射（可选）",
                            "Profile mapping (optional)",
                        );
                        self.action(
                            cx,
                            &detail_parent,
                            "rm_save_meta",
                            "保存名称与映射",
                            "Save name / profile",
                        );
                        self.action(
                            cx,
                            &detail_parent,
                            "rm_delete_asset",
                            "安全删除本体",
                            "Delete robot",
                        );
                        self.action(
                            cx,
                            &detail_parent,
                            "rm_details",
                            "结构与接口",
                            "Structure and interfaces",
                        );
                        self.root.button(cx, ids!(rm_details)).set_text(
                            cx,
                            if self.details_expanded {
                                self.tr("收起关节与接口", "Hide joints and interfaces")
                            } else {
                                self.tr(
                                    "展开关节、传感器与接口",
                                    "Show joints, sensors and interfaces",
                                )
                            },
                        );
                        if self.details_expanded {
                            let label = self.tr("关节与限位", "Joints and limits").to_string();
                            self.body(cx, &detail_parent, &label);
                            for j in &asset.joints {
                                self.body(cx, &detail_parent, &joint_summary(j, self.language));
                            }
                            let label = self.tr("传感器", "Sensors").to_string();
                            self.body(cx, &detail_parent, &label);
                            for sensor in &asset.sensors {
                                self.body(
                                    cx,
                                    &detail_parent,
                                    &format!("{} · {}", attr(sensor, "name"), attr(sensor, "type")),
                                );
                            }
                            if asset.sensors.is_empty() {
                                let note = self
                                    .tr(
                                        "描述未声明传感器。",
                                        "No sensors declared in the description.",
                                    )
                                    .to_string();
                                self.body(cx, &detail_parent, &note);
                            }
                            let label = self
                                .tr("控制与状态接口", "Command and state interfaces")
                                .to_string();
                            self.body(cx, &detail_parent, &label);
                            for c in &asset.control_interfaces {
                                self.body(cx, &detail_parent, &control_summary(c));
                            }
                            if asset.control_interfaces.is_empty() {
                                let note = self
                                    .tr(
                                        "未声明控制接口。",
                                        "No ros2_control/transmission declared.",
                                    )
                                    .to_string();
                                self.body(cx, &detail_parent, &note);
                            }
                            let label = self
                                .tr(
                                    "语义组与末端执行器（SRDF）",
                                    "Groups and end effectors (SRDF)",
                                )
                                .to_string();
                            self.body(cx, &detail_parent, &label);
                            for group in asset.semantic_groups.iter().filter(|g| {
                                matches!(
                                    g["tag"].as_str(),
                                    Some(
                                        "group"
                                            | "end_effector"
                                            | "virtual_joint"
                                            | "passive_joint"
                                    )
                                )
                            }) {
                                self.body(
                                    cx,
                                    &detail_parent,
                                    &format!(
                                        "{} · {}",
                                        attr(group, "name"),
                                        group["tag"].as_str().unwrap_or("")
                                    ),
                                );
                            }
                        }
                        self.action(
                            cx,
                            &detail_parent,
                            "rm_advanced",
                            "查看原始元数据",
                            "Show raw metadata",
                        );
                        if self.metadata_expanded {
                            self.body(cx,&detail_parent,&format!("{}\nSHA256: {}\n{}",asset.meta.reference.key(),asset.content_sha256,serde_json::to_string_pretty(&serde_json::json!({"joints":asset.joints,"sensors":asset.sensors,"controls":asset.control_interfaces,"srdf":asset.semantic_groups})).unwrap_or_default()));
                        }
                        self.action(
                            cx,
                            &detail_parent,
                            "rm_new_version",
                            "导入新版本",
                            "Import new version",
                        );
                        let archived = s
                            .resources
                            .archived_robot_assets
                            .contains(&asset.meta.reference.key());
                        self.action(
                            cx,
                            &detail_parent,
                            "rm_archive",
                            if archived {
                                "恢复此版本"
                            } else {
                                "归档此版本"
                            },
                            if archived {
                                "Restore version"
                            } else {
                                "Archive version"
                            },
                        );
                    }
                } else if let Some(d) = self
                    .selected_device
                    .as_ref()
                    .and_then(|r| s.resources.devices.get(&r.key()))
                {
                    self.body(cx, &parent, &d.meta.name);
                    self.body(cx, &parent, &d.contract.robot_profile);
                    let note=self.tr("此配置保留原场景、策略与验证记录。新描述库不改写既有设备或G1固定/自由基座配置。","This configuration retains its scenes, policies and validation evidence. The library does not rewrite existing devices or G1 base configurations.").to_string();
                    self.body(cx, &parent, &note);
                } else {
                    let guide_title = self.tr("快速上手 3 步", "Quick start in 3 steps").to_string();
                    self.heading(cx, &parent, &guide_title);
                    let steps_text = self
                        .tr(
                            "1. 选一台机器人：在左侧列表或中间卡片点选内置机型，也可点左上角「+ 导入」。\n\n2. 预览与仿真：中间直接看 3D 外观，右边一键运行物理仿真验证。\n\n3. 去训练或装配：在下方选好场景，直接进入下一步任务。",
                            "1. Pick a robot: choose a built-in model from the left list or center cards, or click '+ Import'.\n\n2. Preview & simulate: inspect the 3D model and run physics validation.\n\n3. Train or assemble: pick a scene below and jump straight into the next step.",
                        )
                        .to_string();
                    self.body(cx, &parent, &steps_text);
                    for preset in BUILTIN_IMPORT_PRESETS {
                        self.action(cx, &parent, preset.button_id, preset.zh_label, preset.en_label);
                    }
                    self.action(
                        cx,
                        &parent,
                        "rm_manual_import",
                        "手动导入本地 URDF 目录…",
                        "Import local URDF folder manually…",
                    );
                }
            }
        }
        let browse_on = if self.mode == Mode::Browse { 1.0 } else { 0.0 };
        let cfg_on = if self.mode == Mode::Configure { 1.0 } else { 0.0 };
        let mut browse_btn = self.root.widget(cx, ids!(rm_browse));
        script_apply_eval!(cx, browse_btn, { draw_bg +: { on: #(browse_on) } draw_text +: { on: #(browse_on) } });
        let mut cfg_btn = self.root.widget(cx, ids!(rm_configure_mode));
        script_apply_eval!(cx, cfg_btn, { draw_bg +: { on: #(cfg_on) } draw_text +: { on: #(cfg_on) } });
        self.root
            .widget(cx, ids!(rm_training))
            .as_button()
            .set_enabled(cx, self.mode != Mode::Import);
        self.root
            .widget(cx, ids!(rm_assembly))
            .as_button()
            .set_enabled(cx, self.mode != Mode::Import);
        let cfg_placeholder = self
            .tr("输入新场景名称…", "Enter new scene name…")
            .to_string();
        let cfg_input = self.root.text_input(cx, ids!(rm_cfg_name));
        if cfg_input.empty_text() != cfg_placeholder {
            cfg_input.set_empty_text(cx, cfg_placeholder);
        }
        self.root.drop_down(cx, ids!(rm_base_pick)).set_labels(
            cx,
            vec![
                self.tr("固定基座", "Fixed base").into(),
                self.tr("自由基座", "Floating base").into(),
            ],
        );
        self.root
            .drop_down(cx, ids!(rm_base_pick))
            .set_selected_item(cx, self.base);
        self.theme = None;
        cx.widget_tree_mark_dirty(parent.widget_uid());
        cx.widget_tree_mark_dirty(detail_parent.widget_uid());
        parent.redraw(cx);
        detail_parent.redraw(cx);
    }
    fn localize(&mut self, cx: &mut Cx) {
        for (path, zh, en) in [
            (ids!(rm_title) as &[LiveId], "机器人库", "Robot Library"),
            (ids!(rm_list_page_title), "统一机器人资产与设备目录", "Unified Robot Asset & Fleet Catalog"),
            (ids!(rm_back_to_list), "← 返回机器人列表", "← Back to Robots"),
            (ids!(rm_tab_list), "机器人列表", "All Robots"),
            (ids!(rm_tab_models), "本体模型库", "Sim Library"),
            (ids!(rm_tab_physical), "实体机器人", "Physical Fleet"),
            (ids!(rm_tab_teleop), "遥操测试", "Teleop Test"),
            (ids!(rm_tab_hw_tools), "硬件标定与镜像", "Calibrate & Mirror"),
            (ids!(rm_list_filter_all), "全部", "All"),
            (ids!(rm_list_filter_sim), "仿真本体", "Simulation"),
            (ids!(rm_list_filter_template), "实机模板", "Physical Templates"),
            (ids!(rm_list_filter_physical), "已登记实体机", "Registered Physical"),
            (ids!(rm_list_btn_import), "+ 导入仿真本体", "+ Import Sim URDF"),
            (ids!(rm_list_btn_register), "+ 注册实体机", "+ Register Physical"),
            (ids!(rm_new), "+ 导入", "+ Import"),
            (ids!(rm_fit), "⌖ 重置视角", "⌖ Reset view"),
            (ids!(rm_library), "机器人列表", "Robot list"),
            (ids!(rm_configurations), "已保存配置", "Saved configurations"),
            (ids!(rm_browse), "概览与启动", "Overview"),
            (ids!(rm_configure_mode), "参数与配置", "Params & config"),
            (ids!(rm_base_lbl), "选择基座", "Base type"),
            (
                ids!(rm_scene_title),
                "选择匹配场景（按基座自动过滤）",
                "Choose matching scene (filtered by base)",
            ),
            (ids!(rm_new_scene_lbl), "── 如需新建场景（可选） ──", "── Or create a new scene ──"),
            (ids!(rm_cfg_name_lbl), "新场景名称（如：G1 抓木块）", "New scene name (e.g. G1 tabletop)"),
            (ids!(rm_configure), "+ 新建并保存场景", "+ Create & save scene"),
            (ids!(rm_training), "去训练 →", "Training →"),
            (ids!(rm_assembly), "去装配 →", "Assembly →"),
            (ids!(rm_empty_title), "第 1 步：挑选或导入一台机器人", "Step 1: Pick or import a robot"),
            (ids!(rm_chip_all), "全部", "All"),
            (ids!(rm_chip_humanoid), "人形", "Humanoid"),
            (ids!(rm_chip_mobile), "移动", "Mobile"),
            (ids!(rm_chip_arm), "机械臂", "Arm"),
            (ids!(rm_hero_g1), "Unitree G1", "Unitree G1"),
            (ids!(rm_hero_nano), "Adora Nano", "Adora Nano"),
            (ids!(rm_hero_so101), "SO-101", "SO-101"),
            (ids!(rm_hero_manual), "从本地文件夹导入自定义 URDF…", "Import local URDF folder…"),
            (ids!(rm_confirm_title), "确认", "Confirm"),
            (ids!(rm_cancel), "取消", "Cancel"),
            (ids!(rm_accept), "确认", "Confirm"),
            (
                ids!(rm_enter_sim_capture),
                "进入 G1 仿真采集与训练 →",
                "Enter G1 Sim Capture & Training →",
            ),
            (ids!(rm_hw_grp_calib), "1. 关节标定向导 (SO-100/101)", "1. Joint Calibration (SO-100/101)"),
            (ids!(rm_hw_grp_nano), "2. Nano 底盘总线 (Feetech)", "2. Nano Base Bus (Feetech)"),
            (ids!(rm_hw_grp_mirror), "3. 实时 3D 镜像与操作", "3. Live 3D Mirror & Operate"),
            (ids!(rm_hw_calib_title), "六关节零点与行程标定引导", "6-Joint Zero & Travel Calibration"),
            (ids!(rm_hw_calib_advance), "开始 / 继续标定", "Start / Continue"),
            (ids!(rm_hw_calib_restart), "重启当前步骤", "Restart Step"),
            (ids!(rm_rig_title), "主从串口套件参数配置 (Rig)", "Serial Rig Quick Setup"),
            (ids!(rm_rig_lbl_type), "机器人类型", "Robot Type"),
            (ids!(rm_rig_lbl_follower), "从臂串口 (Follower)", "Follower Serial Port"),
            (ids!(rm_rig_lbl_leader), "主臂串口 (Leader)", "Leader Serial Port"),
            (ids!(rm_rig_lbl_cameras), "相机编号或路径", "Camera Index or Path"),
            (ids!(rm_rig_lbl_task), "录制任务描述", "Recording Task Description"),
            (ids!(rm_rig_lbl_dest), "输出数据集路径", "Output Dataset Path"),
            (ids!(rm_rig_lbl_load_path), "已有 Rig JSON 路径", "Existing Rig JSON Path"),
            (ids!(rm_rig_save_btn), "保存并应用串口套件 (Rig)", "Save & Apply Rig Profile"),
            (ids!(rm_rig_load_btn), "加载已有 Rig JSON…", "Load Existing Rig JSON…"),
            (ids!(rm_nano_title), "Adora Nano · Feetech 底盘串口与总线测试", "Adora Nano · Feetech Base Serial & Bus Test"),
            (ids!(rm_nano_lbl_port), "底盘 USB 串口", "Base USB Serial Port"),
            (ids!(rm_nano_scan_btn), "扫描串口", "Scan Ports"),
            (ids!(rm_nano_connect_btn), "连接实体底盘", "Connect Physical Base"),
            (ids!(rm_nano_bus_test_btn), "仿真总线测试 (Bus test · OFFLINE_MOCK)", "Bus Test (OFFLINE_MOCK)"),
            (ids!(rm_nano_disconnect_btn), "断开底盘", "Disconnect Base"),
            (ids!(rm_mirror_mode_3d), "Zenoh 实时 3D 镜像", "Zenoh Live 3D Mirror"),
            (ids!(rm_mirror_mode_operate), "实时相机与地图操作", "Live Camera & Operate"),
            (ids!(rm_mirror_next_src), "切换数据源", "Switch Source"),
            (ids!(rm_op_sim_start), "启动 Nano 仿真", "Start Nano Sim"),
            (ids!(rm_op_sim_stop), "停止仿真", "Stop Sim"),
            (ids!(rm_op_live_connect), "连接实时流", "Connect Stream"),
            (ids!(rm_op_live_disconnect), "断开实时流", "Disconnect Stream"),
            (ids!(rm_op_live_open_rec), "打开录制", "Open Recording"),
            (ids!(rm_header_rearm_btn), "恢复待命", "Resume"),
            (ids!(rm_phys_header_title), "实体设备与 Zenoh 发现", "Physical Fleet & Zenoh Discovery"),
            (ids!(rm_discovered_caption), "Zenoh 发现结果（导入后仍需人工核验机身铭牌 MAC 完成 R1 确认）", "Discovered Zenoh robots (confirm physical MAC for R1 after import)"),
            (ids!(rm_btn_scout_zenoh), "扫描 Zenoh 在线设备", "Scan Zenoh Devices"),
            (ids!(rm_btn_doctor_tier0), "Tier-0 只读体检", "Tier-0 Read-Only Check"),
            (ids!(rm_btn_doctor_tier1), "上电前安全预检 (Tier-1)", "Tier-1 Pre-Power Check"),
            (ids!(rm_phys_btn_register), "+ 注册实体机 (向导)", "+ Register Robot (Wizard)"),
            (ids!(rm_wiz_step1_hint), "第 1 步 / 共 2 步：请选择要接入的实体机器人机型（不同机型将进入专属配置路径，互不混杂）", "Step 1 of 2: Choose the physical robot model (each model uses tailored fields with zero cross-talk)"),
            (ids!(rm_wiz_name_lbl), "设备显示名称", "Device Display Name"),
            (ids!(rm_wiz_profile_lbl), "机器人本体配置 (Profile ID)", "Robot Profile ID"),
            (ids!(rm_wiz_transport_lbl), "连接方式", "Connection Method"),
            (ids!(rm_wiz_follower_lbl), "Follower 从臂串口", "Follower Arm Serial Port"),
            (ids!(rm_wiz_leader_lbl), "Leader 主臂串口（可选，主从遥操用）", "Leader Arm Serial Port (optional)"),
            (ids!(rm_wiz_calib_lbl), "标定目录 / JSON（可选）", "Calibration Dir / JSON (optional)"),
            (ids!(rm_wiz_baud_lbl), "波特率 (bps，舵机默认 1000000 不用改)", "Baud Rate (bps, default 1000000)"),
            (ids!(rm_wiz_serial_caption), "全程无需 IP、MAC 或 Zenoh。未插线时诚实保持 WAIT_DEVICE，不会触发串口 DTR 复位。", "No IP, MAC, or Zenoh required. Unplugged arms stay WAIT_DEVICE without DTR reset."),
            (ids!(rm_wiz_mac_lbl), "机身铭牌 MAC 地址（防误控同型号他机）", "Chassis Nameplate MAC Address (prevents controlling wrong unit)"),
            (ids!(rm_onboard_mac_confirm_chk), "R1 已核验机身铭牌 MAC 与上方一致", "R1 Confirmed chassis nameplate MAC matches above"),
            (ids!(rm_onboard_cancel_edit_btn), "取消编辑", "Cancel Edit"),
            (ids!(rm_wizard_back_step1), "← 重选机型", "← Change Model"),
            (ids!(rm_wizard_scout_btn), "扫描局域网在线设备", "Scan LAN Devices"),
            (ids!(rm_phys_scan_ports_btn), "扫描本机 USB 串口", "Scan USB Serial Ports"),
            (ids!(rm_wiz_preset_g1), "Unitree G1 双臂人形\n23-DoF + Dex1 · 以太网 / 局域网", "Unitree G1 Humanoid\n23-DoF + Dex1 · Ethernet / LAN"),
            (ids!(rm_wiz_preset_so101), "SO-101 桌面机械臂\n6-DoF · USB 串口直连", "SO-101 Desktop Arm\n6-DoF · USB Serial"),
            (ids!(rm_wiz_preset_so100), "SO-100 桌面机械臂\n6-DoF · USB 串口直连", "SO-100 Desktop Arm\n6-DoF · USB Serial"),
            (ids!(rm_wiz_preset_nano), "Adora Nano 双臂移动机器人\nUSB 底盘与串口总线", "Adora Nano Mobile Manipulator\nUSB Base & Serial"),
            (ids!(rm_wiz_preset_custom), "自定义扩展机型\n高级手动配置", "Custom Robot Model\nAdvanced Manual Setup"),
            (ids!(rm_teleop_title), "内嵌遥操测试（仅测试模式 · 不创建任务 / 不写数据集）", "Embedded Teleop Test (test-only · no tasks / no dataset writes)"),
            (ids!(rm_teleop_lbl_target), "控制目标", "Target Robot"),
            (ids!(rm_teleop_lbl_source), "指令来源", "Control Source"),
            (ids!(rm_teleop_grp_session), "会话控制", "Session Controls"),
            (ids!(rm_teleop_grp_calib), "标定与门禁测试", "Calibration & Gate Checks"),
            (ids!(rm_teleop_grp_estop), "急停区", "Emergency Stop"),
            (ids!(rm_teleop_start_btn), "启动遥操测试", "Start Teleop Test"),
            (ids!(rm_teleop_stop_btn), "停止", "Stop"),
            (ids!(rm_teleop_rotate_pin_btn), "轮换 6 位 PIN", "Rotate 6-digit PIN"),
            (ids!(rm_teleop_serial_check_btn), "只读检测主臂串口", "Check Leader Serial Port"),
            (ids!(rm_teleop_synthetic_hint), "内置合成测试轨迹 (Synthetic Leader · 无需物理主臂，仅用于仿真链路联调，标记 OFFLINE_MOCK / PC_REAL)", "Built-in Synthetic Leader trajectory (no physical arm required; marked OFFLINE_MOCK / PC_REAL)"),
            (ids!(rm_teleop_calibrate_btn), "头显/手柄标定", "Calibrate Headset/Controllers"),
            (ids!(rm_teleop_nudge_safe_btn), "+4cm 安全位姿测试", "+4cm Safe Nudge Test"),
            (ids!(rm_teleop_nudge_jump_btn), "+18cm 触发 10cm 防跳变", "+18cm Trigger 10cm Anti-Jump"),
            (ids!(rm_teleop_estop_btn), "■ 急停", "■ E-STOP"),
            (ids!(rm_teleop_rearm_btn), "恢复待命", "Resume"),
        ] {
            self.root.widget(cx, path).set_text(cx, self.tr(zh, en));
        }
        let tip_text = self.tr(
            "设置机器人能不能移动，并配好仿真场地。",
            "Choose whether the robot can move or stays fixed, and create its sim scene.",
        );
        self.root.tooltip(cx, ids!(rm_help_tip)).set_text(cx, tip_text);
        self.sync_wizard_modal(cx);
        for (path, zh, en) in [
            (ids!(rm_rig_robot_type) as &[LiveId], "机器人类型（so100 或 so101）", "Robot type (so100 or so101)"),
            (ids!(rm_rig_follower), "从臂串口（COM3 / /dev/ttyACM0）", "Follower port (COM3 / /dev/ttyACM0)"),
            (ids!(rm_rig_leader), "主臂串口（COM4 / /dev/ttyACM1）", "Leader (COM4 / ttyACM1)"),
            (ids!(rm_rig_cameras), "相机编号或路径（如 0 或 /dev/video0）", "Camera index/path (0, /dev/video0)"),
            (ids!(rm_rig_task), "录制任务描述（必填）", "Task description (required)"),
            (ids!(rm_rig_dest), "输出数据集绝对路径（必填）", "Absolute dataset output folder (required)"),
            (ids!(rm_rig_load_path), "已有 Rig JSON 配置文件路径", "Rig JSON path"),
            (ids!(rm_nano_port_input), "USB 串口 (/dev/ttyACM0 或 COM3)", "USB serial (/dev/ttyACM0 or COM3)"),
            (ids!(rm_op_live_src), "实时流地址 / 目录", "Live stream URL / folder"),
            (ids!(rm_list_search), "搜索机器人名称 / Profile / 端点", "Search name / profile / endpoint"),
            (ids!(rm_onboard_name), "机器人名称（如 G1 Lab 1）", "Robot name (e.g. G1 Lab 1)"),
            (ids!(rm_onboard_profile), "Profile ID（如 unitree_g1_23dof_dex1_real）", "Profile ID (e.g. unitree_g1_23dof_dex1_real)"),
            (ids!(rm_onboard_mac_input), "物理 MAC（AA:BB:CC:DD:EE:FF）", "Physical MAC (AA:BB:CC:DD:EE:FF)"),
            (ids!(rm_phys_follower_port), "COM3 或 /dev/ttyACM0", "COM3 or /dev/ttyACM0"),
            (ids!(rm_phys_leader_port), "COM4 或 /dev/ttyACM1", "COM4 or /dev/ttyACM1"),
            (ids!(rm_phys_calib_dir), "data/so101/calibration.json", "data/so101/calibration.json"),
            (ids!(rm_teleop_serial_leader_port), "Leader 串口 (COM4 / /dev/ttyACM1)", "Leader (COM4 / ttyACM1)"),
            (ids!(rm_teleop_serial_calib), "标定 JSON 路径（可选）", "Calibration JSON path (optional)"),
        ] {
            let mut input = self.root.widget(cx, path);
            let existing = input.as_text_input().text();
            let ph = self.tr(zh, en);
            script_apply_eval!(cx, input, {empty_text: #(ph)});
            input.as_text_input().set_text(cx, &existing);
        }
        let zh = self.language == Language::Chinese;
        {
            let tp = self.root.drop_down(cx, ids!(rm_onboard_transport_pick));
            let sel = tp.selected_item();
            tp.set_labels(
                cx,
                if zh {
                    vec![
                        "网线直连电脑".into(),
                        "SSH 机载板转发".into(),
                        "已有 ARP + Zenoh 网关".into(),
                        "USB 串口直连 (SO-100 / SO-101)".into(),
                    ]
                } else {
                    vec![
                        "Direct Ethernet to PC".into(),
                        "SSH Onboard Tunnel".into(),
                        "Existing ARP + Zenoh Gateway".into(),
                        "USB Serial Direct (SO-100 / SO-101)".into(),
                    ]
                },
            );
            tp.set_selected_item(cx, sel);
        }
        if self.scanned_serial_ports.is_empty() {
            let pp = self.root.drop_down(cx, ids!(rm_phys_ports_pick));
            let sel = pp.selected_item();
            pp.set_labels(
                cx,
                vec![self
                    .tr("点击左侧扫描串口…", "Click Scan USB Serial Ports…")
                    .to_string()],
            );
            pp.set_selected_item(cx, sel);
        }
        {
            let ttp = self.root.drop_down(cx, ids!(rm_teleop_target_pick));
            let sel = ttp.selected_item();
            ttp.set_labels(
                cx,
                if zh {
                    vec![
                        "仿真遥操测试 (Sim)".into(),
                        "已选实体机遥操测试 (Physical)".into(),
                    ]
                } else {
                    vec![
                        "Simulation Teleop Test (Sim)".into(),
                        "Selected Physical Robot (Physical)".into(),
                    ]
                },
            );
            ttp.set_selected_item(cx, sel);
        }
        {
            let tsp = self.root.drop_down(cx, ids!(rm_teleop_source_pick));
            let sel = tsp.selected_item();
            tsp.set_labels(
                cx,
                if zh {
                    vec![
                        "页面模拟遥操".into(),
                        "PICO 4 / WebXR".into(),
                        "USB 主臂直连 (SO-100/101)".into(),
                        "内置合成轨迹 (Synthetic)".into(),
                    ]
                } else {
                    vec![
                        "In-Page Simulated Teleop".into(),
                        "PICO 4 / WebXR Headset".into(),
                        "USB Leader Arm Direct (SO-100/101)".into(),
                        "Built-in Synthetic Trajectory".into(),
                    ]
                },
            );
            tsp.set_selected_item(cx, sel);
        }
        self.operate_localizer.apply_panel(
            cx,
            &self.root.widget(cx, ids!(rm_operate_play)),
            self.language,
        );
        if self.selected.is_none() && self.selected_device.is_none() && self.mode == Mode::Browse {
            let empty_body = self.tr(
                "选好后中间会展示 3D 模型，右边直接选场景进入物理仿真、训练或装配。",
                "Pick a built-in robot below to preview its 3D model, then run simulation, training, or assembly on the right.",
            );
            self.root.label(cx, ids!(rm_preview_state)).set_text(cx, "");
            self.root.label(cx, ids!(rm_empty_message)).set_text(cx, empty_body);
        }
        let mut search = self.root.widget(cx, ids!(rm_search));
        let search_text = search.as_text_input().text();
        let value = self.tr("搜索名称或本体", "Search name or body");
        script_apply_eval!(cx,search,{empty_text:#(value)});
        search.as_text_input().set_text(cx, &search_text);
        self.root.button(cx, ids!(rm_show_archived)).set_text(
            cx,
            if self.show_archived {
                self.tr("隐藏已归档版本", "Hide archived")
            } else {
                self.tr("显示已归档版本", "Show archived")
            },
        );
        let pick = self.root.drop_down(cx, ids!(rm_filter));
        let index = pick.selected_item();
        pick.set_labels(
            cx,
            std::iter::once(self.tr("所有类型", "All types").to_string())
                .chain((0..8).map(|i| self.category_name(i).to_string()))
                .collect(),
        );
        pick.set_selected_item(cx, index);
        let cfg_placeholder = self
            .tr("输入新场景名称…", "Enter new scene name…")
            .to_string();
        let cfg_input = self.root.text_input(cx, ids!(rm_cfg_name));
        if cfg_input.empty_text() != cfg_placeholder {
            cfg_input.set_empty_text(cx, cfg_placeholder);
        }
        self.root.drop_down(cx, ids!(rm_base_pick)).set_labels(
            cx,
            vec![
                self.tr("固定基座", "Fixed base").into(),
                self.tr("自由基座", "Floating base").into(),
            ],
        );
        self.root
            .drop_down(cx, ids!(rm_base_pick))
            .set_selected_item(cx, self.base);
        self.last_transport_idx = usize::MAX;
        self.last_ep_preview_key.clear();
        self.sync_onboarding_hints(cx);
        self.sync_teleop_tab(cx);
        self.theme = None;
    }
    fn import_request(&mut self, s: &RoboticsSnapshot) -> Result<RoboticsIntent, String> {
        self.remember();
        let name = self.input("name");
        if name.is_empty() {
            return Err(self.tr("请填写机器人名称。", "Enter a robot name.").into());
        }
        let version = s
            .resources
            .robot_assets
            .values()
            .filter(|a| a.meta.reference.id == self.import_id)
            .map(|a| a.meta.reference.version)
            .max()
            .unwrap_or(0)
            + 1;
        let srdf = self.input("srdf");
        let category = if self.category == 7 && !self.input("custom_category").is_empty() {
            self.input("custom_category")
        } else {
            robot_assets::CATEGORIES[self.category.min(7)].into()
        };
        Ok(RoboticsIntent::ImportRobot(RobotImportRequest {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: self.import_id.clone(),
                    version,
                },
                name,
                description: String::new(),
            },
            package_root: self.input("package").into(),
            urdf: self.input("urdf").into(),
            srdf: (!srdf.is_empty()).then(|| srdf.into()),
            category,
            source: self.input("source"),
            license: self.input("license"),
        }))
    }
    fn config_request(&mut self) -> Result<RoboticsIntent, String> {
        self.remember();
        let asset = self.selected.clone().ok_or_else(|| {
            self.tr("请选择描述资产。", "Select a description.")
                .to_string()
        })?;
        let name = self.input("configuration_name");
        if name.is_empty() {
            return Err(self
                .tr("请填写配置名称。", "Enter a configuration name.")
                .into());
        }
        let id = unique("robot.configuration");
        let scene = ResourceMeta {
            reference: ResourceRef {
                id: format!("{id}.scene"),
                version: 1,
            },
            name: format!("{name} · Scene"),
            description: String::new(),
        };
        Ok(RoboticsIntent::ConfigureRobot(RobotConfigurationRequest {
            meta: ResourceMeta {
                reference: ResourceRef { id, version: 1 },
                name,
                description: String::new(),
            },
            asset,
            base_mode: if self.base == 0 {
                BaseMode::Fixed
            } else {
                BaseMode::Floating
            },
            scene: Some(scene),
        }))
    }
    fn active_control_reason(&self, backend: &dyn Backend) -> Option<String> {
        // Minimal-unwind E-STOP: once halted by E-STOP, motion is stopped so user may observe or leave freely.
        if self.teleop.state().running && !self.teleop.state().estop_latched {
            return Some(
                self.tr(
                    "正在运行遥操测试会话",
                    "A teleop test session is currently running",
                )
                .into(),
            );
        }
        if backend.hardware().nano.as_ref().is_some_and(|n| n.active) {
            return Some(
                self.tr(
                    "Nano 底盘总线控制会话处于活跃状态",
                    "Adora Nano base bus control is active",
                )
                .into(),
            );
        }
        if backend.workflow().simulation && backend.workflow().ready {
            return Some(
                self.tr("仿真控制会话正在运行", "A simulation control session is active")
                    .into(),
            );
        }
        if backend.playback().live.is_some() {
            return Some(
                self.tr("实时机器人流处于连接状态", "Live robot stream is connected")
                    .into(),
            );
        }
        None
    }
    fn stop_active_control_ordered(&mut self, cx: &mut Cx, backend: &mut dyn Backend) {
        if self.teleop.state().running {
            self.teleop.stop();
        }
        self.teleop_sim_grip_held = false;
        self.teleop_sim_gripper_closed = false;
        self.sync_teleop_tab(cx);
        if backend.hardware().nano.as_ref().is_some_and(|n| n.active) {
            backend.dispatch(Intent::DisconnectNanoBase);
        }
        if backend.workflow().simulation && backend.workflow().ready {
            backend.dispatch(Intent::StopSimulation);
        }
        if backend.playback().live.is_some() {
            backend.dispatch(Intent::DisconnectLive);
        }
    }
    fn trigger_estop_one_shot(&mut self, cx: &mut Cx, backend: &mut dyn Backend) {
        let phys_active = self.teleop.state().mode.is_physical()
            || backend.hardware().nano.as_ref().is_some_and(|n| n.active)
            || backend.playback().live.is_some();
        self.teleop.trigger_estop();
        self.teleop_sim_grip_held = false;
        self.rearm_feedback = None;
        if phys_active {
            self.last_host_estop_epoch =
                dorobot_studio_core::whole_body::trigger_host_estop("robot_manager_teleop");
        }
        if backend.hardware().nano.as_ref().is_some_and(|n| n.active) {
            backend.dispatch(Intent::DisconnectNanoBase);
        }
        if backend.workflow().simulation && backend.workflow().ready {
            backend.dispatch(Intent::StopSimulation);
        }
        if backend.playback().live.is_some() {
            backend.dispatch(Intent::DisconnectLive);
        }
        self.sync_teleop_tab(cx);
        self.sync_header_estop(cx, backend);
    }
    fn rearm_feedback_text(&self, zh: bool) -> Option<String> {
        match self.rearm_feedback.as_ref()? {
            RearmFeedback::Waiting {
                timed_out: false, ..
            } => Some(
                if zh {
                    "已向后端请求复位确认，等待确认后解除全局急停…"
                } else {
                    "Rearm requested; waiting for backend confirmation before clearing host E-STOP…"
                }
                .to_string(),
            ),
            RearmFeedback::Waiting {
                timed_out: true, ..
            } => Some(
                if zh {
                    "尚未收到后端复位确认，急停仍锁存，请核查后端后重试。"
                } else {
                    "Backend rearm confirmation timed out; E-STOP remains latched. Check backend and retry."
                }
                .to_string(),
            ),
            RearmFeedback::Message { text, .. } => Some(text.clone()),
        }
    }
    fn poll_rearm_feedback(&mut self, cx: &mut Cx) {
        let host_latched = dorobot_studio_core::whole_body::is_host_estop_latched();
        let cur_epoch = self.last_host_estop_epoch;
        let Some(state) = self.rearm_feedback.as_ref() else {
            return;
        };
        if !host_latched {
            self.rearm_feedback = None;
            self.sync_teleop_tab(cx);
            return;
        }
        let (epoch, result, elapsed, already_timed_out) = match state {
            RearmFeedback::Waiting {
                epoch,
                source,
                since,
                timed_out,
            } => (*epoch, source.try_result(), since.elapsed(), *timed_out),
            RearmFeedback::Message { epoch, .. } => {
                if *epoch != cur_epoch {
                    self.rearm_feedback = None;
                    self.sync_teleop_tab(cx);
                }
                return;
            }
        };
        if epoch != cur_epoch {
            self.rearm_feedback = None;
            self.sync_teleop_tab(cx);
            return;
        }
        match result {
            Some(Ok(())) => {
                let latest_latched = dorobot_studio_core::whole_body::is_host_estop_latched();
                let latest_epoch = dorobot_studio_core::whole_body::host_estop_epoch();
                if !latest_latched || latest_epoch != epoch {
                    self.rearm_feedback = None;
                } else {
                    let msg = self
                        .tr(
                            "后端已响应复位，但全局急停仍处于锁存状态，请重新检查并确认。",
                            "Backend responded to rearm, but host E-STOP remains latched. Verify state and retry.",
                        )
                        .to_string();
                    self.rearm_feedback = Some(RearmFeedback::Message {
                        epoch,
                        text: msg.clone(),
                    });
                    self.notice_error(cx, &msg);
                }
                self.sync_teleop_tab(cx);
            }
            Some(Err(err_msg)) => {
                self.rearm_feedback = Some(RearmFeedback::Message {
                    epoch,
                    text: err_msg.clone(),
                });
                self.notice_error(cx, &err_msg);
                self.sync_teleop_tab(cx);
            }
            None if !already_timed_out && elapsed >= REARM_WAIT_TIMEOUT => {
                if let Some(RearmFeedback::Waiting { timed_out, .. }) = self.rearm_feedback.as_mut()
                {
                    *timed_out = true;
                }
                let msg = self
                    .tr(
                        "尚未收到后端复位确认，急停仍锁存，请核查后端后重试。",
                        "Backend rearm confirmation timed out; E-STOP remains latched. Check backend and retry.",
                    )
                    .to_string();
                self.notice_error(cx, &msg);
                self.sync_teleop_tab(cx);
            }
            None => {}
        }
    }
    fn sync_header_estop(&self, cx: &mut Cx, backend: &dyn Backend) {
        let active = self.active_control_reason(backend).is_some();
        let estop_btn = self.root.button(cx, ids!(rm_header_estop_btn));
        estop_btn.set_visible(cx, active);
        estop_btn.set_text(cx, self.tr("■ 急停", "■ E-STOP"));
        let host_latched = dorobot_studio_core::whole_body::is_host_estop_latched();
        let show_halted = self.teleop.state().estop_latched || host_latched;
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        let badge = self.root.widget(cx, ids!(rm_header_estop_badge));
        if !badge.is_empty() {
            badge.set_visible(cx, show_halted);
            if show_halted {
                dorobot_robotics_ui::set_chip_tone(
                    cx,
                    &badge,
                    self.tr("⏸ 已急停 · 现场数据已保留", "⏸ E-STOP · Data Preserved"),
                    light,
                    2,
                );
            }
        }
        let rearm_btn = self.root.button(cx, ids!(rm_header_rearm_btn));
        rearm_btn.set_visible(cx, show_halted);
        rearm_btn.set_text(cx, self.tr("恢复待命", "Resume"));
        self.root
            .widget(cx, ids!(rm_header_estop_divider))
            .set_visible(cx, active || show_halted);
    }
    fn open_physical_delete_confirm(&mut self, cx: &mut Cx, robot_id: String) {
        self.pending = None;
        self.pending_leave = None;
        self.pending_physical_delete = Some(robot_id.clone());
        self.reset_confirm_modal(cx);
        self.root
            .label(cx, ids!(rm_confirm_title))
            .set_text(cx, self.tr("确认删除实机记录", "Confirm Delete Physical Robot"));
        let msg = if self.language == Language::Chinese {
            format!("确定要删除实体机器人记录 {robot_id} 吗？")
        } else {
            format!("Delete physical robot record {robot_id}?")
        };
        self.root.label(cx, ids!(rm_confirmation)).set_text(cx, &msg);
        self.root
            .button(cx, ids!(rm_accept))
            .set_text(cx, self.tr("确认删除", "Delete"));
        self.root.modal(cx, ids!(rm_confirm)).open(cx);
    }
    fn reset_confirm_modal(&mut self, cx: &mut Cx) {
        self.rm_ref_blocked_btns.clear();
        self.root.widget(cx, ids!(rm_ref_blocked_list)).set_visible(cx, false);
        let acc = self.root.button(cx, ids!(rm_accept));
        acc.set_visible(cx, true);
        acc.set_enabled(cx, true);
        self.root
            .button(cx, ids!(rm_cancel))
            .set_text(cx, self.tr("取消", "Cancel"));
        self.root
            .button(cx, ids!(rm_accept))
            .set_text(cx, self.tr("确认", "Confirm"));
    }
    fn request_leave(
        &mut self,
        cx: &mut Cx,
        backend: &dyn Backend,
        target: RmPendingLeave,
    ) -> bool {
        let Some(reason) = self.active_control_reason(backend) else {
            return false;
        };
        self.pending = None;
        self.pending_leave = Some(target);
        self.reset_confirm_modal(cx);
        self.root
            .label(cx, ids!(rm_confirm_title))
            .set_text(cx, self.tr("正在运行机器人控制任务", "Active Robot Control"));
        self.root.label(cx, ids!(rm_confirmation)).set_text(
            cx,
            &format!(
                "{reason}\n{}",
                self.tr(
                    "操作中不能直接离开当前页面。请选择取消离页，或按顺序停机后再离开。",
                    "Cannot leave while active. Stay on this page or stop the operation before leaving."
                )
            ),
        );
        self.root
            .button(cx, ids!(rm_cancel))
            .set_text(cx, self.tr("取消离页", "Cancel"));
        self.root
            .button(cx, ids!(rm_accept))
            .set_text(cx, self.tr("停机并离开", "Stop & Leave"));
        self.root.modal(cx, ids!(rm_confirm)).open(cx);
        true
    }
    fn apply_pending_leave(
        &mut self,
        cx: &mut Cx,
        s: Option<&RoboticsSnapshot>,
        target: RmPendingLeave,
    ) {
        // Leaving TeleopTest after E-STOP halt stops local teleop only; NEVER clear global host E-STOP.
        if self.physical.tab == crate::physical_tab::RobotManagerTab::TeleopTest
            && self.teleop.state().estop_latched
        {
            self.teleop.stop();
            self.teleop_sim_grip_held = false;
            self.teleop_sim_gripper_closed = false;
        }
        match target {
            RmPendingLeave::Tab(tab) => {
                self.physical.tab = tab;
                if tab == crate::physical_tab::RobotManagerTab::UnifiedList {
                    self.unified_list_sig.clear();
                    self.list_insp_sig.clear();
                    self.sync_physical_tab(cx);
                    if let Some(snap) = s {
                        self.rebuild_unified_robot_cards(cx, snap);
                    }
                } else {
                    self.sync_physical_tab(cx);
                }
            }
            RmPendingLeave::HwGroup(grp) => {
                self.physical.hw_group = grp;
                self.sync_hw_tools_group_visibility(cx);
            }
            RmPendingLeave::ImportNew => {
                self.physical.tab = crate::physical_tab::RobotManagerTab::Models;
                self.import_id = unique("robot");
                self.revision_import = false;
                if let Some(snap) = s {
                    self.switch(cx, snap, Mode::Import);
                }
                self.sync_physical_tab(cx);
            }
            RmPendingLeave::RegisterNew => {
                self.physical.cancel_edit();
                self.clear_onboarding_form(cx);
                self.open_wizard_step1(cx);
                self.sync_physical_tab(cx);
            }
            RmPendingLeave::Navigate(nav, lab_scene) => {
                if let Some((lab, scene_ref, principal)) = lab_scene {
                    dorobot_robotics_ui::select_robot_scene(lab, scene_ref, principal);
                }
                self.navigation = Some(nav.into());
            }
            RmPendingLeave::EnterSimCapture => {
                dorobot_robotics_ui::open_training_capture();
                self.navigation = Some("robotics_training_lab".into());
            }
        }
    }
    fn open_ref_blocked_modal(
        &mut self,
        cx: &mut Cx,
        subject: &str,
        blockers: Vec<(String, RmBlockerJump)>,
    ) {
        let zh = self.language == Language::Chinese;
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        self.pending = None;
        self.pending_leave = None;
        self.rm_ref_blocked_btns.clear();
        self.root
            .label(cx, ids!(rm_confirm_title))
            .set_text(
                cx,
                if zh {
                    "无法删除：存在下游引用"
                } else {
                    "Cannot Delete: Referenced Downstream"
                },
            );
        self.root.label(cx, ids!(rm_confirmation)).set_text(
            cx,
            &if zh {
                format!("「{subject}」正在被以下 {} 项资产/工程引用。请先解绑或替换后再删除：", blockers.len())
            } else {
                format!("'{subject}' is referenced by {} downstream item(s). Unbind or replace them before deleting:", blockers.len())
            },
        );
        let list = self.root.widget(cx, ids!(rm_ref_blocked_list));
        dorobot_robotics_ui::clear_web_children(cx, &list);
        for (idx, (desc, target_nav)) in blockers.into_iter().enumerate() {
            let row = dorobot_robotics_ui::make_web_subcard(cx, light);
            let h = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotmanager.Body{width:Fill max_lines:2 text:""}
                });
                WidgetRef::script_from_value(vm, v)
            });
            lbl.set_text(cx, &desc);
            let btn = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotmanager.Action{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            btn.set_text(cx, if zh { "前往处理 ↗" } else { "Open ↗" });
            self.append(cx, &h, lbl);
            self.append(cx, &h, btn.clone());
            self.append(cx, &row, h);
            dorobot_robotics_ui::append_web_child(
                cx,
                &list,
                LiveId::from_str(&format!("rm_blk_{idx}")),
                row,
            );
            self.rm_ref_blocked_btns.push((btn, target_nav));
        }
        dorobot_robotics_ui::apply_page_theme(cx, &list, light);
        list.set_visible(cx, true);
        let acc = self.root.button(cx, ids!(rm_accept));
        acc.set_visible(cx, false);
        acc.set_enabled(cx, false);
        self.root
            .button(cx, ids!(rm_cancel))
            .set_text(cx, if zh { "我知道了" } else { "Close" });
        self.root.modal(cx, ids!(rm_confirm)).open(cx);
    }
    fn confirm(&mut self, cx: &mut Cx, intent: RoboticsIntent) {
        self.pending_leave = None;
        self.reset_confirm_modal(cx);
        self.root
            .label(cx, ids!(rm_confirm_title))
            .set_text(cx, self.tr("确认", "Confirm"));
        self.root
            .button(cx, ids!(rm_accept))
            .set_text(cx, self.tr("确认", "Confirm"));
        let text=match &intent{
            RoboticsIntent::ImportRobot(r)=>format!("{} · v{}\n{}",r.meta.name,r.meta.reference.version,self.tr("将原始URDF、可选SRDF及资产复制到项目内按哈希归档，不覆盖旧版本。导入与预览不代表仿真或训练已就绪。","Copy original URDF, optional SRDF and assets into immutable project storage. Existing versions are retained. Import and preview do not qualify simulation or training.")),
            RoboticsIntent::SetRobotArchived{archived,..}=>if *archived{self.tr("从默认列表归档此版本，文件、配置、数据及历史任务引用全部保留，可以恢复。","Hide this version from the default library. Files, configurations, data and historical task references are retained; it can be restored.")}else{self.tr("恢复此版本到资产列表。","Restore this version to the library.")}.into(),
            RoboticsIntent::DeleteRobotAsset{asset}=>format!("{}\n{}", asset.key(), self.tr("将安全删除未被任何配置/场景/任务引用的本体版本；若存在引用，后台会列出阻断清单并拒绝删除。","Safely delete this unreferenced robot version. If referenced by devices, scenes, or tasks, deletion is blocked with a list of blockers.")),
            _=>self.tr("保存新本体配置与仅含一个主机器人的场景。未知本体仍需仿真、采集和训练适配，不能直接运行G1策略。","Save a configuration and scene with one principal robot. Unknown robots require simulation, capture and training adapters; G1 policies are incompatible.").into()
        };
        self.root
            .label(cx, ids!(rm_confirmation))
            .set_text(cx, &text);
        self.pending = Some(intent);
        self.root.modal(cx, ids!(rm_confirm)).open(cx);
    }
    fn select_asset(&mut self, cx: &mut Cx, s: &RoboticsSnapshot, r: ResourceRef) {
        self.remember();
        self.drafts.remove("meta_name");
        self.drafts.remove("meta_profile");
        self.selected = Some(r);
        self.selected_device = None;
        self.sim_playing = false;
        self.sim_play_started = None;
        self.sim_frame_idx = 0;
        self.mode = Mode::Browse;
        self.preview_key.clear();
        self.refresh_preview(cx, s);
        self.build(cx, s);
    }
    fn apply_sim_frame(&mut self, cx: &mut Cx, frame_idx: usize) {
        let Some(outcome) = &self.sim_outcome else {
            return;
        };
        if !self.preview_loaded || outcome.frames.is_empty() {
            return;
        }
        let idx = frame_idx.min(outcome.frames.len() - 1);
        let frame = &outcome.frames[idx];
        let origin = &outcome.frames[0].base_pos;
        let viewport = self.root.widget(cx, ids!(rm_viewport));
        if let Some(mut view) = viewport.borrow_mut::<RobotView>() {
            let names = view.movable_joint_names();
            let angles: Vec<f32> = names
                .iter()
                .map(|n| frame.joints.get(n).copied().unwrap_or(0.0))
                .collect();
            view.set_joint_angles(cx, &angles);
            if outcome.base_mode == "floating" {
                let rel_pos = [
                    frame.base_pos[0] - origin[0],
                    frame.base_pos[1] - origin[1],
                    frame.base_pos[2] - origin[2],
                ];
                view.set_base_pose(cx, rel_pos, frame.base_quat_xyzw);
            }
        }
        let extra = if let Some(lidar_min) = frame.lidar_min_m {
            format!(
                "Odom=({:.2},{:.2})m · LiDAR min={:.2}m · IMU wz={:.2}",
                frame.base_pos[0], frame.base_pos[1], lidar_min, frame.imu_wz
            )
        } else {
            format!(
                "EE=({:.2},{:.2},{:.2})m · IMU wz={:.2}",
                frame.ee_pos[0], frame.ee_pos[1], frame.ee_pos[2], frame.imu_wz
            )
        };
        let label = format!(
            "F-06.1 {} 3D同步 · t={:.2}s · {}/{} · {}",
            outcome.engine,
            frame.time_s,
            idx + 1,
            outcome.frames.len(),
            extra,
        );
        self.root
            .label(cx, ids!(rm_preview_state))
            .set_text(cx, &label);
    }
    fn refresh_preview(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.mode == Mode::Import {
            let key = format!("draft:{}:{}", self.import_id, self.language.code());
            if self.preview_key != key {
                self.loader.clear();
                self.preview_key = key;
                let message = self
                    .tr(
                        "导入草稿：校验并导入后显示新资产预览。",
                        "Import draft: validate and import to preview the new asset.",
                    )
                    .to_string();
                self.hide_preview(cx, message.clone());
                self.root
                    .label(cx, ids!(rm_preview_state))
                    .set_text(cx, &message);
                self.root.label(cx,ids!(rm_capabilities)).set_text(cx,self.tr("尚未导入此草稿；已保存的资产与配置保持原版本。", "This draft has not been imported. Saved assets and configurations retain their versions."));
            }
            return;
        }
        let Some(asset) = self
            .selected
            .as_ref()
            .and_then(|r| s.resources.robot_assets.get(&r.key()))
        else {
            if let Some(dev) = self
                .selected_device
                .as_ref()
                .and_then(|r| s.resources.devices.get(&r.key()))
            {
                let key = format!(
                    "device:{}:{}:{}",
                    dev.meta.reference.key(),
                    dev.contract.robot_profile,
                    self.language.code()
                );
                if key == self.preview_key {
                    return;
                }
                self.preview_key = key;
                let msg = self
                    .tr("后台加载内置本体模型…", "Loading built-in robot geometry…")
                    .to_string();
                self.hide_preview(cx, msg.clone());
                self.loader.clear();
                self.loader
                    .request_builtin_profile(s.data_root.clone(), dev.contract.robot_profile.clone());
                self.root
                    .label(cx, ids!(rm_preview_state))
                    .set_text(cx, &msg);
                self.root
                    .label(cx, ids!(rm_empty_message))
                    .set_text(cx, &msg);
                let base_lbl = match dev.contract.base_mode {
                    dorobot_studio_core::api::robotics::BaseMode::Fixed => {
                        self.tr("固定基座", "Fixed")
                    }
                    dorobot_studio_core::api::robotics::BaseMode::Floating => {
                        self.tr("浮动基座", "Floating")
                    }
                };
                self.root.label(cx, ids!(rm_capabilities)).set_text(
                    cx,
                    &format!(
                        "{}\nProfile: {}\n{}: {base_lbl} · {}: {}\n{}: {}",
                        dev.meta.name,
                        dev.contract.robot_profile,
                        self.tr("基座", "Base"),
                        self.tr("传感器", "Sensor"),
                        dev.contract.sensor_profile,
                        self.tr("就绪态", "Readiness"),
                        dev.readiness
                    ),
                );
            }
            return;
        };
        let key = asset.meta.reference.key() + &asset.content_sha256 + self.language.code();
        if key == self.preview_key {
            return;
        }
        self.preview_key = key;
        self.hide_preview(
            cx,
            self.tr("后台加载或检查模型…", "Loading or checking geometry…")
                .to_string(),
        );
        self.loader.clear();
        self.update_capabilities_label(cx, asset);
        let text = if asset.preview.available {
            self.loader.request(s.data_root.clone(), asset.clone());
            self.tr("后台加载真实模型…", "Loading geometry in background…")
                .to_string()
        } else {
            asset
                .preview
                .missing
                .iter()
                .map(|m| diagnostic(m, self.language))
                .collect::<Vec<_>>()
                .join("; ")
        };
        self.root
            .label(cx, ids!(rm_preview_state))
            .set_text(cx, &text);
        self.root
            .label(cx, ids!(rm_empty_message))
            .set_text(cx, &text);
    }
    fn update_capabilities_label(&self, cx: &mut Cx, asset: &RobotAsset) {
        let status = |c: &robot_assets::Compatibility| {
            if c.available {
                self.tr("已检查", "Checked").to_string()
            } else {
                format!(
                    "{}: {}",
                    self.tr("未就绪", "Not ready"),
                    c.missing
                        .iter()
                        .map(|m| diagnostic(m, self.language))
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            }
        };
        let sim_status = if let Some(outcome) = self
            .sim_outcome
            .as_ref()
            .filter(|o| o.asset_key == asset.meta.reference.key() && o.passed)
        {
            format!(
                "{} (F-06.1 {}, {})",
                self.tr("已验证闭环", "Verified"),
                outcome.engine,
                outcome.planner_backend
            )
        } else {
            status(&asset.simulation)
        };
        self.root.label(cx, ids!(rm_capabilities)).set_text(
            cx,
            &format!(
                "{}: {}\n{}: {}\n{}: {}\n{}: {}",
                self.tr("导入", "Import"),
                status(&asset.import),
                self.tr("完整预览", "Complete preview"),
                status(&asset.preview),
                self.tr("仿真", "Simulation"),
                sim_status,
                self.tr("训练", "Training"),
                status(&asset.training)
            ),
        );
    }
    fn hide_preview(&mut self, cx: &mut Cx, message: String) {
        self.preview_loaded = false;
        self.root.robot_view(cx, ids!(rm_viewport)).clear_robot(cx);
        self.root
            .widget(cx, ids!(rm_viewport))
            .set_visible(cx, false);
        self.root.widget(cx, ids!(rm_empty)).set_visible(cx, true);
        self.root.button(cx, ids!(rm_fit)).set_enabled(cx, false);
        self.root
            .label(cx, ids!(rm_empty_message))
            .set_text(cx, &message);
    }
    fn adopt_preview(&mut self, cx: &mut Cx, robot: robot_assets::robot::Robot) -> bool {
        let viewport = self.root.widget(cx, ids!(rm_viewport));
        let Some(mut view) = viewport.borrow_mut::<RobotView>() else {
            return false;
        };
        view.set_robot(cx, robot);
        drop(view);
        self.root.robot_view(cx, ids!(rm_viewport)).reset_view(cx);
        self.preview_loaded = true;
        viewport.set_visible(cx, true);
        self.root.widget(cx, ids!(rm_empty)).set_visible(cx, false);
        self.root.button(cx, ids!(rm_fit)).set_enabled(cx, true);
        true
    }
    fn lists(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let query = self
            .root
            .text_input(cx, ids!(rm_search))
            .text()
            .to_lowercase();
        let filter = self.filter_chip;
        let signature = format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{}|{}|{}|{}",
            s.resources.robot_assets.keys().collect::<Vec<_>>(),
            s.resources.archived_robot_assets,
            s.resources.devices.keys().collect::<Vec<_>>(),
            s.resources.scenes.keys().collect::<Vec<_>>(),
            self.selected_device,
            query,
            filter,
            self.show_archived,
            self.language.code()
        ) + &format!("|{:?}", self.selected);
        if signature == self.list_signature {
            self.sync_scene_pickers(cx, s);
            return;
        }
        self.list_signature = signature;
        let chip_paths: [&[LiveId]; 4] = [
            ids!(rm_chip_all),
            ids!(rm_chip_humanoid),
            ids!(rm_chip_mobile),
            ids!(rm_chip_arm),
        ];
        for (idx, path) in chip_paths.iter().enumerate() {
            let on = if idx == self.filter_chip { 1.0 } else { 0.0 };
            let mut chip = self.root.widget(cx, path);
            script_apply_eval!(cx, chip, { draw_bg +: { on: #(on) } draw_text +: { on: #(on) } });
        }
        let parent = self.root.widget(cx, ids!(rm_assets));
        if let Some(mut v) = parent.borrow_mut::<View>() {
            v.children.clear();
        }
        self.rows.clear();
        self.builtin_rows.clear();
        self.fallback_device_rows.clear();
        let mut child_idx = 0usize;
        // 1. Imported models (green tint)
        for asset in s
            .resources
            .robot_assets
            .values()
            .filter(|a| {
                self.show_archived
                    || !s
                        .resources
                        .archived_robot_assets
                        .contains(&a.meta.reference.key())
            })
            .filter(|a| {
                a.meta.name.to_lowercase().contains(&query)
                    || a.robot_name.to_lowercase().contains(&query)
                    || a.meta.reference.id.to_lowercase().contains(&query)
                    || a.meta.reference.key().to_lowercase().contains(&query)
            })
            .filter(|a| match filter {
                1 => a.category == "humanoid",
                2 => a.category == "mobile_manipulator" || a.category == "mobile_chassis",
                3 => a.category == "fixed_arm" || a.category == "dual_arm",
                _ => true,
            })
        {
            let row_wrap = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View {
                        width: Fill height: 40 flow: Right spacing: 8 align: Align{y: 0.5}
                        thumb := Image{width: 34 height: 34 fit: ImageFit.Smallest}
                        btn := mod.widgets.robotmanager.ResourceRow{width: Fill height: 36 text: ""}
                    }
                });
                WidgetRef::script_from_value(vm, v)
            });
            let thumb_bytes =
                thumbnail_bytes_for_asset(&asset.meta.name, &asset.robot_name, &asset.category);
            let _ = row_wrap
                .image(cx, ids!(thumb))
                .load_jpg_from_data(cx, thumb_bytes);
            let row = row_wrap.widget(cx, ids!(btn));
            let is_active = self.selected.as_ref() == Some(&asset.meta.reference);
            let is_archived = s
                .resources
                .archived_robot_assets
                .contains(&asset.meta.reference.key());
            let ver_tag = if asset.meta.reference.version > 1 {
                format!(" v{}", asset.meta.reference.version)
            } else {
                String::new()
            };
            let status_tag = if is_archived {
                self.tr("（已归档）", " (archived)")
            } else if is_active {
                self.tr(" · 当前", " · Active")
            } else {
                ""
            };
            row.set_text(cx, &format!("{}{}{}", asset.meta.name, ver_tag, status_tag));
            let selected = if is_active { 1.0 } else { 0.0 };
            let mut painted = row.clone();
            script_apply_eval!(cx,painted,{draw_bg+:{on:#(selected)} draw_text+:{on:#(selected)}});
            if let Some(mut v) = parent.borrow_mut::<View>() {
                v.children
                    .push((LiveId::from_str(&format!("rm_asset_{child_idx}")), row_wrap));
            }
            child_idx += 1;
            self.rows.push((row, asset.meta.reference.clone()));
        }
        // 2. Unimported built-in models (neutral tint, click to import)
        for preset in BUILTIN_IMPORT_PRESETS
            .iter()
            .filter(|p| {
                p.name.to_lowercase().contains(&query)
                    || p.zh_label.to_lowercase().contains(&query)
                    || p.en_label.to_lowercase().contains(&query)
            })
            .filter(|p| match filter {
                1 => p.category_index == 0,
                2 => p.category_index == 5 || p.category_index == 4,
                3 => p.category_index == 3 || p.category_index == 2,
                _ => true,
            })
        {
            let already_imported = s.resources.robot_assets.values().any(|a| {
                !s.resources
                    .archived_robot_assets
                    .contains(&a.meta.reference.key())
                    && (a.meta.name.eq_ignore_ascii_case(preset.name)
                        || a.robot_name.to_lowercase().contains(preset.data_subdir))
            });
            if already_imported {
                continue;
            }
            let row_wrap = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View {
                        width: Fill height: 40 flow: Right spacing: 8 align: Align{y: 0.5}
                        thumb := Image{width: 34 height: 34 fit: ImageFit.Smallest}
                        btn := mod.widgets.robotmanager.ResourceRow{width: Fill height: 36 text: ""}
                    }
                });
                WidgetRef::script_from_value(vm, v)
            });
            let thumb_bytes = thumbnail_bytes_for_asset(preset.name, preset.data_subdir, "");
            let _ = row_wrap
                .image(cx, ids!(thumb))
                .load_jpg_from_data(cx, thumb_bytes);
            let btn = row_wrap.widget(cx, ids!(btn));
            btn.set_text(
                cx,
                &format!("{}{}", preset.name, self.tr(" · + 导入", " · + Import")),
            );
            let mut painted = btn.clone();
            script_apply_eval!(cx,painted,{draw_bg+:{on:0.0} draw_text+:{on:0.0}});
            if let Some(mut v) = parent.borrow_mut::<View>() {
                v.children
                    .push((LiveId::from_str(&format!("rm_asset_{child_idx}")), row_wrap));
            }
            child_idx += 1;
            self.builtin_rows.push((btn, preset.button_id));
        }
        // 3. Fallback device rows for devices without an imported robot_asset
        let mut fallback_idx = 0usize;
        for dev in s.resources.devices.values() {
            let linked_exists = dev
                .configuration
                .get("robot_asset")
                .and_then(|v| serde_json::from_value::<ResourceRef>(v.clone()).ok())
                .is_some_and(|r| s.resources.robot_assets.contains_key(&r.key()));
            if linked_exists {
                continue;
            }
            if !query.is_empty()
                && !dev.meta.name.to_lowercase().contains(&query)
                && !dev.meta.reference.id.to_lowercase().contains(&query)
                && !dev.meta.reference.key().to_lowercase().contains(&query)
                && !dev.contract.robot_profile.to_lowercase().contains(&query)
            {
                continue;
            }
            let row = cx.with_vm(|vm| {
                let v = vm.eval(dynamic_script(DynamicWidget::ResourceRow));
                WidgetRef::script_from_value(vm, v)
            });
            row.set_text(
                cx,
                &format!("{} · v{}", dev.meta.name, dev.meta.reference.version),
            );
            let selected = if self.selected.is_none()
                && self.selected_device.as_ref() == Some(&dev.meta.reference)
            {
                1.
            } else {
                0.
            };
            let mut painted = row.clone();
            script_apply_eval!(cx, painted, {draw_bg+:{on:#(selected)} draw_text+:{on:#(selected)}});
            if let Some(mut v) = parent.borrow_mut::<View>() {
                v.children.push((
                    LiveId::from_str(&format!("rm_dev_fallback_{fallback_idx}")),
                    row.clone(),
                ));
            }
            self.fallback_device_rows
                .push((row, dev.meta.reference.clone()));
            fallback_idx += 1;
        }
        cx.widget_tree_mark_dirty(parent.widget_uid());
        parent.redraw(cx);
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        dorobot_robotics_ui::apply_page_theme(cx, &parent, light);
        self.device_refs = s
            .resources
            .devices
            .values()
            .map(|d| d.meta.reference.clone())
            .collect();
        self.root.drop_down(cx, ids!(rm_devices)).set_labels(
            cx,
            std::iter::once(self.tr("选择配置", "Select configuration").to_string())
                .chain(
                    s.resources
                        .devices
                        .values()
                        .map(|d| {
                            dorobot_robotics_ui::truncate_display_units(&d.meta.name, 24)
                        }),
                )
                .collect(),
        );
        let index = self
            .selected_device
            .as_ref()
            .and_then(|r| self.device_refs.iter().position(|d| d == r))
            .map(|i| i + 1)
            .unwrap_or(0);
        self.root
            .drop_down(cx, ids!(rm_devices))
            .set_selected_item(cx, index);
        self.sync_scene_pickers(cx, s);
    }
    fn sync_scene_pickers(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let previous = self
            .root
            .drop_down(cx, ids!(rm_scenes))
            .selected_item()
            .checked_sub(1)
            .and_then(|i| self.scene_refs.get(i))
            .cloned();
        let expected_base = if self.base == 0 {
            BaseMode::Fixed
        } else {
            BaseMode::Floating
        };
        let next_refs: Vec<ResourceRef> = s
            .resources
            .scenes
            .values()
            .filter(|v| {
                self.selected_device
                    .as_ref()
                    .is_none_or(|r| r == &v.principal_device)
            })
            .filter(|v| v.contract.base_mode == expected_base)
            .map(|v| v.meta.reference.clone())
            .collect();
        let changed = next_refs != self.scene_refs;
        self.scene_refs = next_refs;
        if changed || self.root.drop_down(cx, ids!(rm_scenes)).selected_item() == 0 && !self.scene_refs.is_empty() {
            let (labels, index) = self.compute_scene_options(s, previous.as_ref());
            self.root.drop_down(cx, ids!(rm_scenes)).set_labels(cx, labels);
            self.root
                .drop_down(cx, ids!(rm_scenes))
                .set_selected_item(cx, index);
        }
        self.update_active_scene_hint(cx, s);
    }
    fn compute_scene_options(
        &self,
        s: &RoboticsSnapshot,
        previous: Option<&ResourceRef>,
    ) -> (Vec<String>, usize) {
        let labels: Vec<String> = std::iter::once(
            self.tr("选择匹配场景", "Choose matching scene")
                .to_string(),
        )
        .chain(
            self.scene_refs
                .iter()
                .filter_map(|r| s.resources.scenes.get(&r.key()))
                .map(|v| v.meta.name.clone()),
        )
        .collect();
        let index = previous
            .and_then(|r| self.scene_refs.iter().position(|sc| sc == r))
            .map(|i| i + 1)
            .unwrap_or_else(|| if self.scene_refs.is_empty() { 0 } else { 1 });
        (labels, index)
    }
    fn update_active_scene_hint(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let base_tag = if self.base == 0 {
            self.tr("固定基座", "Fixed base")
        } else {
            self.tr("自由基座", "Floating base")
        };
        let index = self.root.drop_down(cx, ids!(rm_scenes)).selected_item();
        let text = if let Some(scene) = index
            .checked_sub(1)
            .and_then(|i| self.scene_refs.get(i))
            .and_then(|r| s.resources.scenes.get(&r.key()))
        {
            format!(
                "{}：{}（{}）",
                self.tr("当前场景", "Scene"),
                scene.meta.name,
                base_tag
            )
        } else {
            format!(
                "{}：{}（{}）",
                self.tr("当前场景", "Scene"),
                self.tr("暂无匹配场景，可展开上方新建", "No matching scene"),
                base_tag
            )
        };
        if self.last_scene_hint != text {
            self.last_scene_hint = text.clone();
            self.root
                .label(cx, ids!(rm_active_scene_hint))
                .set_text(cx, &text);
        }
    }
    fn browse(&mut self, cx: &mut Cx, target: &'static str, folder: bool, extension: &'static str) {
        if self.dialog.is_some() {
            let text = self
                .tr("已有文件选择窗口。", "A file dialog is already open.")
                .to_string();
            self.notice(cx, &text);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.dialog = Some(rx);
        std::thread::spawn(move || {
            let d = rfd::FileDialog::new();
            let file = if folder {
                d.pick_folder()
            } else if extension == "urdf" {
                d.add_filter("URDF / MJCF XML", &["urdf", "xml"]).pick_file()
            } else {
                d.add_filter(extension, &[extension]).pick_file()
            };
            let _ = tx.send((target, file));
            SignalToUI::set_ui_signal();
        });
    }
    fn open_wizard_step1(&mut self, cx: &mut Cx) {
        self.wizard_open = true;
        self.wizard_step = 1;
        self.root.label(cx, ids!(rm_wizard_error_lbl)).set_text(cx, "");
        self.sync_wizard_modal(cx);
    }
    fn select_wizard_preset(
        &mut self,
        cx: &mut Cx,
        preset: crate::physical_tab::OnboardingRobotPreset,
    ) {
        let zh = self.language == Language::Chinese;
        self.wizard_preset = preset;
        let info = crate::physical_tab::preset_catalog(zh)
            .into_iter()
            .find(|p| p.preset == preset)
            .unwrap();
        if self.physical.editing_robot_id.is_none() {
            self.root
                .text_input(cx, ids!(rm_onboard_profile))
                .set_text(cx, info.profile_id);
            self.root
                .drop_down(cx, ids!(rm_onboard_transport_pick))
                .set_selected_item(cx, info.default_transport_idx);
        }
        self.wizard_step = 2;
        self.last_transport_idx = usize::MAX;
        self.last_ep_preview_key.clear();
        self.root.label(cx, ids!(rm_wizard_error_lbl)).set_text(cx, "");
        self.sync_onboarding_hints(cx);
        self.sync_wizard_modal(cx);
    }
    fn close_wizard_modal(&mut self, cx: &mut Cx) {
        self.wizard_open = false;
        self.wizard_step = 1;
        self.sync_wizard_modal(cx);
    }
    fn sync_wizard_modal(&self, cx: &mut Cx) {
        let zh = self.language == Language::Chinese;
        let modal = self.root.modal(cx, ids!(rm_wizard_modal));
        if modal.is_empty() {
            return;
        }
        let info = crate::physical_tab::preset_catalog(zh)
            .into_iter()
            .find(|p| p.preset == self.wizard_preset)
            .unwrap();
        let editing = self.physical.editing_robot_id.is_some();
        self.root.label(cx, ids!(rm_wizard_title)).set_text(
            cx,
            if editing {
                if zh { "编辑实体机器人连接配置" } else { "Edit Physical Robot Connection" }
            } else if zh {
                "注册实体机器人向导"
            } else {
                "Physical Robot Onboarding Wizard"
            },
        );
        self.root
            .widget(cx, ids!(rm_wizard_step1_box))
            .set_visible(cx, self.wizard_step == 1);
        self.root
            .widget(cx, ids!(rm_wizard_step2_box))
            .set_visible(cx, self.wizard_step == 2);
        let is_custom = self.wizard_preset == crate::physical_tab::OnboardingRobotPreset::Custom;
        self.root
            .widget(cx, ids!(rm_onboard_profile_row))
            .set_visible(cx, is_custom);
        self.root
            .widget(cx, ids!(rm_onboard_transport_row))
            .set_visible(cx, !info.is_serial_only);
        self.root
            .widget(cx, ids!(rm_wizard_back_step1))
            .set_visible(cx, !editing);
        self.root.label(cx, ids!(rm_wizard_preset_summary)).set_text(
            cx,
            &if zh {
                if is_custom {
                    format!("已选机型：{}", info.title)
                } else {
                    format!("已选机型：{} · Profile: {}", info.title, info.profile_id)
                }
            } else if is_custom {
                format!("Model: {}", info.title)
            } else {
                format!("Model: {} · Profile: {}", info.title, info.profile_id)
            },
        );
        if self.wizard_open {
            if !modal.is_open() {
                modal.open(cx);
            }
        } else if modal.is_open() {
            modal.close(cx);
        }
    }
    fn sync_onboarding_hints(&mut self, cx: &mut Cx) {
        let zh = self.language == Language::Chinese;
        let idx = self
            .root
            .drop_down(cx, ids!(rm_onboard_transport_pick))
            .selected_item();
        if idx != self.last_transport_idx {
            self.last_transport_idx = idx;
            let (hint_a, hint_b) = crate::physical_tab::transport_field_hints(idx, zh);
            self.root
                .text_input(cx, ids!(rm_onboard_endpoint_a))
                .set_empty_text(cx, hint_a.into());
            self.root
                .text_input(cx, ids!(rm_onboard_endpoint_b))
                .set_empty_text(cx, hint_b.into());
            let (lbl_a, lbl_b, help_txt) =
                crate::physical_tab::transport_field_labels_and_help(idx, zh);
            self.root
                .label(cx, ids!(rm_onboard_label_a))
                .set_text(cx, lbl_a);
            self.root
                .label(cx, ids!(rm_onboard_label_b))
                .set_text(cx, lbl_b);
            self.root
                .label(cx, ids!(rm_onboard_source_help))
                .set_text(cx, help_txt);
            let is_serial = idx == 3;
            self.root
                .widget(cx, ids!(rm_onboard_net_group))
                .set_visible(cx, !is_serial);
            self.root
                .widget(cx, ids!(rm_onboard_mac_group))
                .set_visible(cx, !is_serial);
            self.root
                .widget(cx, ids!(rm_onboard_effective_endpoint))
                .set_visible(cx, !is_serial);
            self.root
                .widget(cx, ids!(rm_phys_serial_group))
                .set_visible(cx, is_serial);
        }
        let is_serial = idx == 3;
        let ep_a = if is_serial {
            self.root.text_input(cx, ids!(rm_phys_follower_port)).text()
        } else {
            self.root.text_input(cx, ids!(rm_onboard_endpoint_a)).text()
        };
        let ep_b = if is_serial {
            self.root.text_input(cx, ids!(rm_phys_leader_port)).text()
        } else {
            self.root.text_input(cx, ids!(rm_onboard_endpoint_b)).text()
        };
        let key = format!("{idx}|{zh}|{ep_a}|{ep_b}");
        if key != self.last_ep_preview_key {
            self.last_ep_preview_key = key;
            let preview = crate::physical_tab::preview_effective_endpoint(idx, &ep_a, &ep_b);
            let label = if is_serial {
                if zh {
                    format!("生效串口端点：{preview}")
                } else {
                    format!("Effective serial port: {preview}")
                }
            } else if zh {
                format!("生效状态通道 (Zenoh)：{preview}（系统自动补全）")
            } else {
                format!("Effective Zenoh endpoint: {preview} (auto-completed)")
            };
            self.root
                .label(cx, ids!(rm_onboard_effective_endpoint))
                .set_text(cx, &label);
        }
        let editing = self.physical.editing_robot_id.is_some();
        self.root
            .widget(cx, ids!(rm_onboard_cancel_edit_btn))
            .set_visible(cx, editing);
        self.root.button(cx, ids!(rm_onboard_save_btn)).set_text(
            cx,
            if editing {
                if zh { "更新登记" } else { "Update robot" }
            } else if zh {
                "保存登记"
            } else {
                "Save robot"
            },
        );
    }
    fn rebuild_phys_kpi_strips(&mut self, cx: &mut Cx) {
        use dorobot_robotics_ui::web_kit::{
            make_kpi_card, rebuild_web_grid, ICON_ACTIVITY, ICON_CPU, ICON_HARD_DRIVE,
            ICON_RADIO, ICON_SHIELD_CHECK, ICON_WIFI,
        };
        let zh = self.language == Language::Chinese;
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        let live = self.physical.telemetry_connected
            && self.physical.latest_4layer.is_some()
            && self.physical.has_fresh_telemetry(Duration::from_secs(5));
        let (cpu_val, ram_val, npu_val, node_val) = if let Some(ref m) = self.physical.latest_4layer {
            let npu = m
                .layers
                .hardware
                .npu
                .temp_c
                .map(|t| format!("{t:.0}°C"))
                .unwrap_or_else(|| "—".into());
            (
                format!("{:.2}", m.layers.hardware.cpu_load1),
                format!("{:.0}/{:.0}MB", m.layers.hardware.mem_used_mb, m.layers.hardware.mem_total_mb),
                npu,
                format!("{}", m.layers.middleware.nodes_alive),
            )
        } else {
            ("—".into(), "—".into(), "—".into(), "—".into())
        };
        let fsm_val = if self.physical.last_lowstate_at.is_some() {
            self.physical.lowstate.format_fsm_display(!zh)
        } else {
            if zh { "等待设备" } else { "WAIT" }.into()
        };
        let bms_val = if self.physical.last_lowstate_at.is_some() {
            self.physical.lowstate.format_battery_display(!zh)
        } else {
            "—".into()
        };
        let q_len = format!("{}", self.physical.lowstate.q.len());
        let link_val = if live {
            if zh { "在线" } else { "LIVE" }
        } else if self.physical.telemetry_connected {
            if zh { "已订阅" } else { "SUB" }
        } else {
            if zh { "未连接" } else { "OFF" }
        };
        let sig = format!("{zh}|{light}|{live}|{cpu_val}|{ram_val}|{npu_val}|{node_val}|{fsm_val}|{bms_val}|{q_len}|{link_val}");
        if sig == self.phys_kpi_strip_sig {
            return;
        }
        self.phys_kpi_strip_sig = sig;
        let t_strip = self.root.widget(cx, ids!(rm_phys_telemetry_strip));
        let t_cards = vec![
            make_kpi_card(cx, if zh { "L1 硬件 CPU 负载" } else { "L1 CPU Load" }, &cpu_val, ICON_CPU, 0, light),
            make_kpi_card(cx, if zh { "L1 内存占用" } else { "L1 RAM Usage" }, &ram_val, ICON_HARD_DRIVE, 1, light),
            make_kpi_card(cx, if zh { "L2 NPU 温度" } else { "L2 NPU Temp" }, &npu_val, ICON_ACTIVITY, 2, light),
            make_kpi_card(cx, if zh { "L3 Dora 存活节点" } else { "L3 Dora Nodes" }, &node_val, ICON_RADIO, 3, light),
        ];
        rebuild_web_grid(cx, &t_strip, t_cards, 4, 12.0);
        let l_strip = self.root.widget(cx, ids!(rm_phys_lowstate_strip));
        let l_cards = vec![
            make_kpi_card(cx, if zh { "FSM 状态机" } else { "FSM Mode" }, &fsm_val, ICON_SHIELD_CHECK, if self.physical.last_lowstate_at.is_some() { 3 } else { 5 }, light),
            make_kpi_card(cx, if zh { "BMS 电池" } else { "BMS Battery" }, &bms_val, ICON_ACTIVITY, 2, light),
            make_kpi_card(cx, if zh { "关节反馈通道" } else { "Joint Channels" }, &q_len, ICON_CPU, 1, light),
            make_kpi_card(cx, if zh { "L4 遥测链路" } else { "L4 Link State" }, link_val, ICON_WIFI, if live { 3 } else { 5 }, light),
        ];
        rebuild_web_grid(cx, &l_strip, l_cards, 4, 12.0);
    }
    fn rebuild_fleet_cards(&mut self, cx: &mut Cx) {
        let zh = self.language == Language::Chinese;
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        let sig = format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{zh}|{light}",
            self.physical.registry.robots,
            self.physical.registry.default_robot_id,
            self.physical.selected_robot_id,
            self.physical.editing_robot_id,
            self.physical.probing_robot_id,
            self.physical.last_probe_by_robot,
        );
        if sig == self.fleet_cards_sig {
            return;
        }
        self.fleet_cards_sig = sig;
        self.fleet_edit_btns.clear();
        self.fleet_probe_btns.clear();
        self.fleet_default_btns.clear();
        self.fleet_delete_btns.clear();
        self.fleet_select_btns.clear();
        let empty = self.physical.registry.robots.is_empty();
        self.root
            .widget(cx, ids!(rm_fleet_empty))
            .set_visible(cx, empty);
        self.root.label(cx, ids!(rm_fleet_empty)).set_text(
            cx,
            if zh {
                "尚未登记实体机器人 — 点击右上角「+ 注册实体机 (向导)」按机型快速接入。"
            } else {
                "No physical robots registered — click + Register Robot (Wizard) above."
            },
        );
        let container = self.root.widget(cx, ids!(rm_fleet_cards));
        dorobot_robotics_ui::clear_web_children(cx, &container);
        let records = self.physical.registry.robots.clone();
        let default_id = self.physical.registry.default_robot_id.clone();
        let selected_id = self.physical.selected_robot_id.clone();
        let editing_id = self.physical.editing_robot_id.clone();
        let probes = self.physical.last_probe_by_robot.clone();
        let mut fleet_cards: Vec<WidgetRef> = Vec::new();
        for rec in records.iter() {
            let is_default = default_id.as_deref() == Some(rec.robot_id.as_str());
            let is_selected = selected_id.as_deref() == Some(rec.robot_id.as_str());
            let is_editing = editing_id.as_deref() == Some(rec.robot_id.as_str());
            let endpoint_text = match &rec.transport {
                dorobot_studio_core::fleet_registry::PhysicalRobotTransport::SerialUsb {
                    follower_port,
                    leader_port,
                    baud_rate,
                    ..
                } => {
                    let leader_part = leader_port
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(|lp| {
                            if zh {
                                format!(" · 主臂 {lp}")
                            } else {
                                format!(" · Leader {lp}")
                            }
                        })
                        .unwrap_or_default();
                    let ready_badge = if rec.hardware_identity_ready() {
                        "[USB READY]"
                    } else if zh {
                        "[WAIT_DEVICE · 串口未连接]"
                    } else {
                        "[WAIT_DEVICE · serial disconnected]"
                    };
                    if zh {
                        format!("USB 串口 · 从臂 {follower_port}{leader_part} · {baud_rate} bps · {ready_badge}")
                    } else {
                        format!("USB Serial · Follower {follower_port}{leader_part} · {baud_rate} bps · {ready_badge}")
                    }
                }
                _ => {
                    let effective = dorobot_studio_core::fleet_registry::effective_zenoh_endpoint(rec)
                        .unwrap_or_else(|e| format!("invalid: {e}"));
                    let mac = rec
                        .confirmed_mac
                        .as_deref()
                        .unwrap_or(if zh { "MAC 未确认" } else { "MAC unconfirmed" });
                    format!("Zenoh: {effective} · {mac}")
                }
            };
            let badge = match (is_default, is_editing, zh) {
                (true, true, true) => " ★ 默认 · 编辑中",
                (true, true, false) => " ★ Default · Editing",
                (true, false, true) => " ★ 默认",
                (true, false, false) => " ★ Default",
                (false, true, true) => " · 编辑中",
                (false, true, false) => " · Editing",
                _ => "",
            };
            let title_text = format!("{}{badge}", rec.display_name);
            let meta_text = format!(
                "{} · {} · {}",
                rec.robot_id,
                rec.profile_id,
                rec.transport.short_label()
            );
            let is_probing = self.physical.probing_robot_id.as_deref() == Some(rec.robot_id.as_str());
            let probe_text = if is_probing {
                if zh {
                    "正在探测 TCP 连通性…".to_string()
                } else {
                    "Probing TCP connectivity…".to_string()
                }
            } else {
                probes
                    .get(&rec.robot_id)
                    .map(|p| {
                        if zh {
                            format!("连通性探测：{p}")
                        } else {
                            format!("Probe: {p}")
                        }
                    })
                    .unwrap_or_default()
            };

            let card = dorobot_robotics_ui::make_web_surface_card(cx, is_selected, light);

            let hdr = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let t_lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotmanager.Title{width:Fill max_lines:1 text:""}
                });
                WidgetRef::script_from_value(vm, v)
            });
            t_lbl.set_text(cx, &title_text);
            let st_chip = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotmanager.StatusChip{}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let (st_txt, st_tone) = if rec.builtin_sample {
                (if zh { "示例离线" } else { "Sample" }, 0)
            } else if rec.hardware_identity_ready() {
                (if zh { "已核验" } else { "Ready" }, 1)
            } else {
                (if zh { "待核验" } else { "Pending" }, 2)
            };
            dorobot_robotics_ui::set_chip_tone(cx, &st_chip, st_txt, light, st_tone);
            self.append(cx, &hdr, t_lbl);
            self.append(cx, &hdr, st_chip);
            self.append(cx, &card, hdr);

            let tag_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let mc = dorobot_robotics_ui::make_mono_chip(cx, &rec.robot_id, light);
            let ot1 = dorobot_robotics_ui::make_outline_tag(cx, &rec.profile_id, light);
            let ot2 = dorobot_robotics_ui::make_outline_tag(cx, rec.transport.short_label(), light);
            self.append(cx, &tag_row, mc);
            self.append(cx, &tag_row, ot1);
            self.append(cx, &tag_row, ot2);
            self.append(cx, &card, tag_row);

            let _ = meta_text;
            let ep_lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotmanager.Caption{max_lines:2 text:""}
                });
                WidgetRef::script_from_value(vm, v)
            });
            ep_lbl.set_text(cx, &endpoint_text);
            self.append(cx, &card, ep_lbl);

            if !probe_text.is_empty() {
                let probe_lbl = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Caption{max_lines:3 text:""}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                probe_lbl.set_text(cx, &probe_text);
                self.append(cx, &card, probe_lbl);
            }
            let hl = dorobot_robotics_ui::make_web_hairline(cx, light);
            self.append(cx, &card, hl);

            let btn_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right{wrap:true} spacing:6}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let mk_btn = |cx: &mut Cx, label: &str| {
                let b = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Action{width:Fit height:28 min_height:28 padding:Inset{left:8 right:8 top:0 bottom:0}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                b.set_text(cx, label);
                b
            };
            let mk_ghost = |cx: &mut Cx, label: &str| {
                let b = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Ghost{width:Fit height:28 min_height:28 padding:Inset{left:8 right:8 top:0 bottom:0}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                b.set_text(cx, label);
                b
            };
            let mk_danger = |cx: &mut Cx, label: &str| {
                let b = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.SoftDanger{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                b.set_text(cx, label);
                b
            };
            let sel_b = mk_btn(cx, if zh { "查看详情" } else { "Inspect" });
            crate::style::set_toggle_active(cx, &sel_b, is_selected);
            let edit_b = mk_ghost(cx, if zh { "编辑" } else { "Edit" });
            let probe_b = mk_btn(
                cx,
                if is_probing {
                    if zh { "探测中…" } else { "Probing…" }
                } else if zh {
                    "探测连通"
                } else {
                    "Probe"
                },
            );
            dorobot_robotics_ui::set_button_enabled(cx, &probe_b, !is_probing);
            let default_b = mk_ghost(
                cx,
                if is_default {
                    if zh { "当前默认" } else { "Default" }
                } else if zh {
                    "设为默认"
                } else {
                    "Set default"
                },
            );
            dorobot_robotics_ui::set_button_enabled(cx, &default_b, !is_default);
            let del_b = mk_danger(cx, if zh { "删除" } else { "Delete" });

            self.append(cx, &btn_row, sel_b.clone());
            self.append(cx, &btn_row, edit_b.clone());
            self.append(cx, &btn_row, probe_b.clone());
            self.append(cx, &btn_row, default_b.clone());
            self.append(cx, &btn_row, del_b.clone());
            self.append(cx, &card, btn_row);

            fleet_cards.push(card);
            self.fleet_select_btns.push((sel_b, rec.robot_id.clone()));
            self.fleet_edit_btns.push((edit_b, rec.robot_id.clone()));
            self.fleet_probe_btns.push((probe_b, rec.robot_id.clone()));
            self.fleet_default_btns
                .push((default_b, rec.robot_id.clone()));
            self.fleet_delete_btns.push((del_b, rec.robot_id.clone()));
        }
        dorobot_robotics_ui::rebuild_web_grid(cx, &container, fleet_cards, 2, 12.0);
        dorobot_robotics_ui::apply_page_theme(
            cx,
            &container,
            dorobot_studio_core::ui::frame::light_mode() > 0.5,
        );
        cx.widget_tree_mark_dirty(container.widget_uid());
        container.redraw(cx);
    }
    fn load_record_into_form(
        &mut self,
        cx: &mut Cx,
        rec: &dorobot_studio_core::fleet_registry::PhysicalRobotRecord,
    ) {
        self.physical.editing_robot_id = Some(rec.robot_id.clone());
        self.physical.selected_robot_id = Some(rec.robot_id.clone());
        self.wizard_preset = crate::physical_tab::infer_preset_from_profile(&rec.profile_id);
        self.wizard_step = 2;
        self.root
            .text_input(cx, ids!(rm_onboard_name))
            .set_text(cx, &rec.display_name);
        self.root
            .text_input(cx, ids!(rm_onboard_profile))
            .set_text(cx, &rec.profile_id);
        let (idx, a, b) = match &rec.transport {
            dorobot_studio_core::fleet_registry::PhysicalRobotTransport::DirectEthernet {
                interface_name,
                robot_ip,
                ..
            } => (0usize, interface_name.clone(), robot_ip.clone()),
            dorobot_studio_core::fleet_registry::PhysicalRobotTransport::SshCompanionTunnel {
                host,
                username,
                ..
            } => (1usize, host.clone(), username.clone()),
            dorobot_studio_core::fleet_registry::PhysicalRobotTransport::ExistingArpZenoh {
                arp_ws_url,
                zenoh_endpoint,
            } => (2usize, arp_ws_url.clone(), zenoh_endpoint.clone()),
            dorobot_studio_core::fleet_registry::PhysicalRobotTransport::SerialUsb {
                follower_port,
                leader_port,
                calibration_dir,
                baud_rate,
            } => {
                self.root
                    .text_input(cx, ids!(rm_phys_follower_port))
                    .set_text(cx, follower_port);
                self.root
                    .text_input(cx, ids!(rm_phys_leader_port))
                    .set_text(cx, leader_port.as_deref().unwrap_or(""));
                self.root
                    .text_input(cx, ids!(rm_phys_calib_dir))
                    .set_text(cx, calibration_dir.as_deref().unwrap_or(""));
                self.root
                    .text_input(cx, ids!(rm_phys_baud_rate))
                    .set_text(cx, &baud_rate.to_string());
                (3usize, String::new(), String::new())
            }
        };
        self.root
            .drop_down(cx, ids!(rm_onboard_transport_pick))
            .set_selected_item(cx, idx);
        self.root
            .text_input(cx, ids!(rm_onboard_endpoint_a))
            .set_text(cx, &a);
        self.root
            .text_input(cx, ids!(rm_onboard_endpoint_b))
            .set_text(cx, &b);
        self.root
            .text_input(cx, ids!(rm_onboard_mac_input))
            .set_text(cx, rec.confirmed_mac.as_deref().unwrap_or(""));
        self.physical.mac_confirmed = rec.confirmed_mac.is_some();
        self.last_transport_idx = usize::MAX;
        self.last_ep_preview_key.clear();
    }
    fn clear_onboarding_form(&mut self, cx: &mut Cx) {
        self.root
            .text_input(cx, ids!(rm_onboard_name))
            .set_text(cx, "");
        self.root
            .text_input(cx, ids!(rm_onboard_profile))
            .set_text(cx, "");
        self.root
            .text_input(cx, ids!(rm_onboard_endpoint_a))
            .set_text(cx, "");
        self.root
            .text_input(cx, ids!(rm_onboard_endpoint_b))
            .set_text(cx, "");
        self.root
            .text_input(cx, ids!(rm_onboard_mac_input))
            .set_text(cx, "");
        self.root
            .text_input(cx, ids!(rm_phys_follower_port))
            .set_text(cx, "");
        self.root
            .text_input(cx, ids!(rm_phys_leader_port))
            .set_text(cx, "");
        self.root
            .text_input(cx, ids!(rm_phys_calib_dir))
            .set_text(cx, "");
        self.root
            .text_input(cx, ids!(rm_phys_baud_rate))
            .set_text(cx, "1000000");
        self.physical.mac_confirmed = false;
        self.last_ep_preview_key.clear();
    }
    fn rebuild_discovered_cards(&mut self, cx: &mut Cx) {
        let zh = self.language == Language::Chinese;
        let sig = format!("{:?}|{zh}", self.physical.discovered);
        if sig == self.discovered_cards_sig {
            return;
        }
        self.discovered_cards_sig = sig;
        self.discovered_import_btns.clear();
        let has_items = !self.physical.discovered.is_empty();
        self.root
            .widget(cx, ids!(rm_discovered_section))
            .set_visible(cx, has_items);
        let container = self.root.widget(cx, ids!(rm_discovered_cards));
        dorobot_robotics_ui::clear_web_children(cx, &container);
        let discovered = self.physical.discovered.clone();
        for (i, disc) in discovered.iter().enumerate() {
            let row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{
                        width:Fill height:Fit flow:Right spacing:6 padding:6
                        show_bg:true
                        draw_bg+:{color:#x262B33 border_size:1.0 border_color:#x4A5464 border_radius:4.0}
                    }
                });
                WidgetRef::script_from_value(vm, v)
            });
            let mac = disc
                .mac_address
                .as_deref()
                .unwrap_or(if zh { "未上报" } else { "unreported" });
            let text = format!(
                "{} · {} | {} | MAC: {mac}",
                disc.robot_id,
                if disc.model.is_empty() {
                    "unknown"
                } else {
                    disc.model.as_str()
                },
                if disc.zenoh_endpoint.is_empty() {
                    disc.arp_ws_url.as_str()
                } else {
                    disc.zenoh_endpoint.as_str()
                }
            );
            let lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotmanager.Caption{width:Fill max_lines:2 text:""}
                });
                WidgetRef::script_from_value(vm, v)
            });
            lbl.set_text(cx, &text);
            let btn = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotmanager.Action{width:Fit height:28 min_height:28 padding:Inset{left:8 right:8 top:0 bottom:0}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            btn.set_text(cx, if zh { "一键导入登记" } else { "Import" });
            self.append(cx, &row, lbl);
            self.append(cx, &row, btn.clone());
            if let Some(mut v) = container.borrow_mut::<View>() {
                v.children
                    .push((LiveId::from_str(&format!("rm_disc_card_{i}")), row));
            }
            self.discovered_import_btns.push((btn, i));
        }
        dorobot_robotics_ui::apply_page_theme(
            cx,
            &container,
            dorobot_studio_core::ui::frame::light_mode() > 0.5,
        );
        cx.widget_tree_mark_dirty(container.widget_uid());
        container.redraw(cx);
    }
    fn start_teleop_test(&mut self, cx: &mut Cx, start_webxr: bool, port: u16) {
        use dorobot_robotics_ui::unified_orchestration::teleop_test::TeleopTestMode;
        let idx = self
            .root
            .drop_down(cx, ids!(rm_teleop_target_pick))
            .selected_item();
        let (mode, profile_id) = if idx == 1 {
            let Some(rec) = self.physical.active_robot().cloned() else {
                self.physical.status_text =
                    "WAIT_DEVICE: 请先在「实体机器人」页登记实体机器人。".into();
                self.root
                    .label(cx, ids!(rm_teleop_status_card))
                    .set_text(cx, &self.physical.status_text);
                return;
            };
            let (ep, mac_ok) = if rec.is_serial_usb() {
                let follower = match &rec.transport {
                    dorobot_studio_core::fleet_registry::PhysicalRobotTransport::SerialUsb {
                        follower_port,
                        ..
                    } => follower_port.clone(),
                    _ => String::new(),
                };
                (format!("serial://{follower}"), rec.hardware_identity_ready())
            } else {
                let e = match dorobot_studio_core::fleet_registry::effective_zenoh_endpoint(&rec) {
                    Ok(e) => e,
                    Err(err) => {
                        self.root
                            .label(cx, ids!(rm_teleop_status_card))
                            .set_text(cx, &err);
                        return;
                    }
                };
                (e, rec.confirmed_mac.is_some() || self.physical.mac_confirmed)
            };
            (
                TeleopTestMode::Physical {
                    robot_id: rec.robot_id,
                    display_name: rec.display_name,
                    endpoint: ep,
                    mac_confirmed: mac_ok,
                },
                rec.profile_id,
            )
        } else {
            (TeleopTestMode::Sim, "unitree_g1_23dof_dex1".to_string())
        };
        let _ = self
            .teleop
            .start(mode, profile_id, start_webxr, port, None);
        self.teleop_sim_grip_held = false;
        self.teleop_sim_gripper_closed = false;
        self.sync_teleop_tab(cx);
    }
    fn sync_teleop_tab(&mut self, cx: &mut Cx) {
        if self.teleop.state().running {
            self.teleop.poll();
        }
        let st = self.teleop.state();
        let zh = self.language == Language::Chinese;
        let pairing_text = if st.running {
            let url = st
                .pairing_url
                .as_deref()
                .unwrap_or(if zh { "未启用 WebXR 监听" } else { "WebXR listener disabled" });
            let pin = st.pairing_pin.as_deref().unwrap_or("—");
            let xr = if st.headset_connected {
                st.headset_client.as_deref().unwrap_or("connected")
            } else if zh {
                "等待头显配对"
            } else {
                "waiting headset"
            };
            let target = st.mode.label(zh);
            let hw = if st.mode.is_physical() {
                if st.physical_ready {
                    if zh {
                        " · 端口可达，等待设备确认 (WAIT_DEVICE)"
                    } else {
                        " · Port reachable, awaiting feedback (WAIT_DEVICE)"
                    }
                } else {
                    " · WAIT_DEVICE"
                }
            } else {
                ""
            };
            if zh {
                format!(
                    "目标：{target}{hw}\n短 URL：{url} | 6 位 PIN：{pin} | 头显：{xr}\n安全契约：dataset_writes={} · tasks_created={}",
                    st.dataset_writes, st.tasks_created
                )
            } else {
                format!(
                    "Target: {target}{hw}\nShort URL: {url} | 6-digit PIN: {pin} | Headset: {xr}\nSafety: dataset_writes={} · tasks_created={}",
                    st.dataset_writes, st.tasks_created
                )
            }
        } else if zh {
            format!(
                "WebXR 配对：未启动 · 仅测试模式（dataset_writes={} · tasks_created={}）",
                st.dataset_writes, st.tasks_created
            )
        } else {
            format!(
                "WebXR Pairing: Stopped · Test-only (dataset_writes={} · tasks_created={})",
                st.dataset_writes, st.tasks_created
            )
        };
        self.root
            .label(cx, ids!(rm_teleop_pairing_card))
            .set_text(cx, &pairing_text);

        let grip_text = match (self.teleop_sim_grip_held, zh) {
            (true, true) => "握持使能: 开 (跟手中)",
            (false, true) => "握持使能: 关 (松手即停)",
            (true, false) => "Grip Enable: ON (tracking)",
            (false, false) => "Grip Enable: OFF (release stops)",
        };
        self.root
            .button(cx, ids!(rm_teleop_grip_btn))
            .set_text(cx, grip_text);
        let gripper_val = if self.teleop_sim_gripper_closed { 0.85 } else { 0.0 };
        self.root.button(cx, ids!(rm_teleop_gripper_btn)).set_text(
            cx,
            &if zh {
                format!(
                    "夹爪: {} ({gripper_val:.2})",
                    if self.teleop_sim_gripper_closed { "合" } else { "开" }
                )
            } else {
                format!(
                    "Gripper: {} ({gripper_val:.2})",
                    if self.teleop_sim_gripper_closed { "Closed" } else { "Open" }
                )
            },
        );

        let pose_text = if !st.running {
            if zh {
                format!(
                    "实时位姿：测试已停止（端点待命 · 0 Hz） | 急停：{}\n安全契约：dataset_writes={} · tasks_created={}",
                    if st.estop_latched { "已锁存 (E-STOP)" } else { "正常" },
                    st.dataset_writes,
                    st.tasks_created
                )
            } else {
                format!(
                    "Live Pose: Stopped (Standby · 0 Hz) | E-STOP: {}\nSafety: dataset_writes={} · tasks_created={}",
                    if st.estop_latched { "LATCHED" } else { "Normal" },
                    st.dataset_writes,
                    st.tasks_created
                )
            }
        } else if zh {
            format!(
                "标定：{} (seq={}) | 急停：{} | 10cm防跳变：{}\n左臂 XYZ=[{:.3}, {:.3}, {:.3}] 夹爪={:.2} | 有效帧={} | 防跳变阻断={} | 关节数={}",
                if st.calibrated { "已标定" } else { "未标定" },
                st.calibration_seq,
                if st.estop_latched { "已锁存 (E-STOP)" } else { "正常" },
                if st.anti_jump_blocked {
                    format!("已阻断 (Δ={:.1}cm)", st.anti_jump_delta_m * 100.0)
                } else {
                    "正常".into()
                },
                st.pose.left_xyz[0],
                st.pose.left_xyz[1],
                st.pose.left_xyz[2],
                st.pose.left_gripper,
                st.frames_applied,
                st.frames_rejected_anti_jump,
                st.last_joint_positions.len()
            )
        } else {
            format!(
                "Calibration: {} (seq={}) | E-STOP: {} | 10cm Anti-Jump: {}\nLeft XYZ=[{:.3}, {:.3}, {:.3}] Gripper={:.2} | Applied={} | Blocked={} | Joints={}",
                if st.calibrated { "Calibrated" } else { "Uncalibrated" },
                st.calibration_seq,
                if st.estop_latched { "LATCHED" } else { "Normal" },
                if st.anti_jump_blocked {
                    format!("Blocked (Δ={:.1}cm)", st.anti_jump_delta_m * 100.0)
                } else {
                    "Normal".into()
                },
                st.pose.left_xyz[0],
                st.pose.left_xyz[1],
                st.pose.left_xyz[2],
                st.pose.left_gripper,
                st.frames_applied,
                st.frames_rejected_anti_jump,
                st.last_joint_positions.len()
            )
        };
        self.root
            .label(cx, ids!(rm_teleop_pose_card))
            .set_text(cx, &pose_text);
        let status_txt = if let Some(fb) = self.rearm_feedback_text(zh) {
            fb
        } else if zh {
            st.status.clone()
        } else {
            localize_teleop_status_en(&st.status)
        };
        self.root
            .label(cx, ids!(rm_teleop_status_card))
            .set_text(cx, &status_txt);
        let host_latched = dorobot_studio_core::whole_body::is_host_estop_latched();
        self.root
            .button(cx, ids!(rm_teleop_start_btn))
            .set_enabled(cx, !st.running && !host_latched && !st.estop_latched);
        self.root
            .button(cx, ids!(rm_teleop_stop_btn))
            .set_enabled(cx, st.running);
        self.root
            .button(cx, ids!(rm_teleop_rotate_pin_btn))
            .set_enabled(cx, st.running && st.pairing_pin.is_some());
        let teleop_rearm = self.root.button(cx, ids!(rm_teleop_rearm_btn));
        teleop_rearm.set_visible(cx, false);
        self.root
            .widget(cx, ids!(rm_teleop_estop_btn))
            .set_visible(cx, false);
    }
    fn rebuild_phys_inspector(&mut self, cx: &mut Cx) {
        let zh = self.language == Language::Chinese;
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        let insp = self.root.widget(cx, ids!(rm_phys_inspector));
        let sel_rec = self.physical.selected_robot_id.as_deref().and_then(|id| {
            self.physical
                .registry
                .robots
                .iter()
                .find(|r| r.robot_id == id)
                .cloned()
        });
        let Some(rec) = sel_rec else {
            if !insp.is_empty() {
                insp.set_visible(cx, false);
            }
            self.phys_insp_close_btn = None;
            self.phys_insp_sig.clear();
            return;
        };
        if !insp.is_empty() {
            insp.set_visible(cx, true);
        }
        let probe_hint = self
            .physical
            .last_probe_by_robot
            .get(&rec.robot_id)
            .cloned()
            .unwrap_or_default();
        let sig = format!("{zh}|{light}|{:?}|{probe_hint}", rec);
        if sig == self.phys_insp_sig {
            return;
        }
        self.phys_insp_sig = sig;
        let hdr_host = self.root.widget(cx, ids!(rm_phys_insp_header));
        dorobot_robotics_ui::clear_web_children(cx, &hdr_host);
        let badge = if rec.is_serial_usb() {
            if zh { "实体 · USB 串口" } else { "Physical · Serial" }
        } else if zh {
            "实体 · 网络"
        } else {
            "Physical · Network"
        };
        let (hdr, close_btn) = dorobot_robotics_ui::make_web_inspector_header(
            cx,
            badge,
            if rec.hardware_identity_ready() { 1 } else { 2 },
            &rec.display_name,
            light,
        );
        self.append(cx, &hdr_host, hdr);
        self.phys_insp_close_btn = Some(close_btn);

        let kv_host = self.root.widget(cx, ids!(rm_phys_insp_kv));
        dorobot_robotics_ui::clear_web_children(cx, &kv_host);
        let sub = dorobot_robotics_ui::make_web_subcard(cx, light);
        let id_row = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "唯一 ID" } else { "ID" }, &rec.robot_id);
        let prof_row = dorobot_robotics_ui::make_web_kv_row(cx, "Profile", &rec.profile_id);
        let tr_row = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "接入方式" } else { "Transport" }, rec.transport.short_label());
        self.append(cx, &sub, id_row);
        self.append(cx, &sub, prof_row);
        self.append(cx, &sub, tr_row);
        let ep_val = match &rec.transport {
            dorobot_studio_core::fleet_registry::PhysicalRobotTransport::SerialUsb {
                follower_port,
                leader_port,
                baud_rate,
                ..
            } => format!(
                "{}{} @ {baud_rate} bps",
                follower_port,
                leader_port
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|l| format!(" / {l}"))
                    .unwrap_or_default()
            ),
            _ => dorobot_studio_core::fleet_registry::effective_zenoh_endpoint(&rec)
                .unwrap_or_else(|e| e),
        };
        let ep_row = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "生效端点" } else { "Endpoint" }, &ep_val);
        self.append(cx, &sub, ep_row);
        if !rec.is_serial_usb() {
            let mac_val = rec
                .confirmed_mac
                .as_deref()
                .unwrap_or(if zh { "待核验 (R1)" } else { "Pending (R1)" });
            let mac_row = dorobot_robotics_ui::make_web_kv_row(cx, "MAC", mac_val);
            self.append(cx, &sub, mac_row);
        }
        if !probe_hint.is_empty() {
            let pr_row = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "最近探测" } else { "Last Probe" }, &probe_hint);
            self.append(cx, &sub, pr_row);
        }
        self.append(cx, &kv_host, sub);
        dorobot_robotics_ui::apply_page_theme(cx, &insp, light);
        cx.widget_tree_mark_dirty(insp.widget_uid());
        insp.redraw(cx);
    }
    fn rebuild_list_inspector(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let zh = self.language == Language::Chinese;
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        let insp = self.root.widget(cx, ids!(rm_list_inspector));
        let Some(sel) = self.selected_list_item.clone() else {
            if !insp.is_empty() {
                insp.set_visible(cx, false);
            }
            self.list_insp_close_btn = None;
            self.list_insp_action_open = None;
            self.list_insp_action_teleop = None;
            self.list_insp_action_edit = None;
            self.list_insp_action_probe = None;
            self.list_insp_action_default = None;
            self.list_insp_action_delete = None;
            self.list_insp_action_copy_id = None;
            self.list_insp_sig.clear();
            return;
        };
        if !insp.is_empty() {
            insp.set_visible(cx, true);
        }
        let sig = format!(
            "{zh}|{light}|{sel:?}|{:?}|{:?}",
            self.physical.registry.default_robot_id,
            self.physical.last_probe_by_robot,
        );
        if sig == self.list_insp_sig {
            return;
        }
        self.list_insp_sig = sig;
        self.list_insp_action_open = None;
        self.list_insp_action_teleop = None;
        self.list_insp_action_edit = None;
        self.list_insp_action_probe = None;
        self.list_insp_action_default = None;
        self.list_insp_action_delete = None;
        self.list_insp_action_copy_id = None;
        let body = self.root.widget(cx, ids!(rm_list_insp_body));
        dorobot_robotics_ui::clear_web_children(cx, &body);
        let mk_btn = |cx: &mut Cx, label: &str, primary: bool| {
            let b = cx.with_vm(|vm| {
                let v = if primary {
                    script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Primary{width:Fit height:30 min_height:30 padding:Inset{left:10 right:10 top:0 bottom:0}}
                    })
                } else {
                    script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Action{width:Fit height:30 min_height:30 padding:Inset{left:10 right:10 top:0 bottom:0}}
                    })
                };
                WidgetRef::script_from_value(vm, v)
            });
            b.set_text(cx, label);
            b
        };
        let mk_row = |cx: &mut Cx| {
            cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right{wrap:true} spacing:6}
                });
                WidgetRef::script_from_value(vm, v)
            })
        };
        match sel.clone() {
            RmSelectedListItem::SimAsset(rref) => {
                let Some(asset) = s.resources.robot_assets.get(&rref.key()) else {
                    self.selected_list_item = None;
                    insp.set_visible(cx, false);
                    return;
                };
                let (hdr, close_btn) = dorobot_robotics_ui::make_web_inspector_header(
                    cx,
                    if zh { "仿真本体" } else { "Simulation" },
                    0,
                    &asset.meta.name,
                    light,
                );
                self.append(cx, &body, hdr);
                self.list_insp_close_btn = Some(close_btn);
                let sub = dorobot_robotics_ui::make_web_subcard(cx, light);
                let r1 = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "唯一 ID" } else { "ID" }, &asset.meta.reference.key());
                let r2 = dorobot_robotics_ui::make_web_kv_row(cx, "Profile", asset.mapped_profile_id.as_deref().unwrap_or("—"));
                let r3 = dorobot_robotics_ui::make_web_kv_row(
                    cx,
                    if zh { "结构规格" } else { "Structure" },
                    &if zh {
                        format!("{} 连杆 / {} 关节 / {} 传感器", asset.links.len(), asset.joints.len(), asset.sensors.len())
                    } else {
                        format!("{} links / {} joints / {} sensors", asset.links.len(), asset.joints.len(), asset.sensors.len())
                    },
                );
                self.append(cx, &sub, r1);
                self.append(cx, &sub, r2);
                self.append(cx, &sub, r3);
                self.append(cx, &body, sub);
                let row = mk_row(cx);
                let b_open = mk_btn(cx, if zh { "3D 预览与配置 →" } else { "3D Preview & Config →" }, true);
                let b_tele = mk_btn(cx, if zh { "遥操测试" } else { "Teleop Test" }, false);
                let b_copy = mk_btn(cx, if zh { "复制 ID" } else { "Copy ID" }, false);
                self.append(cx, &row, b_open.clone());
                self.append(cx, &row, b_tele.clone());
                self.append(cx, &row, b_copy.clone());
                self.append(cx, &body, row);
                self.list_insp_action_open = Some((b_open, sel));
                self.list_insp_action_teleop = Some((b_tele, None));
                self.list_insp_action_copy_id = Some((b_copy, asset.meta.reference.key()));
            }
            RmSelectedListItem::DeviceTemplate(rref) => {
                let Some(dev) = s.resources.devices.get(&rref.key()) else {
                    self.selected_list_item = None;
                    insp.set_visible(cx, false);
                    return;
                };
                let is_real = dev.contract.robot_profile.ends_with("_real")
                    || dev.configuration.get("provenance").and_then(|v| v.as_str()) == Some("real");
                let (hdr, close_btn) = dorobot_robotics_ui::make_web_inspector_header(
                    cx,
                    if is_real {
                        if zh { "实机模板" } else { "Physical Template" }
                    } else if zh {
                        "仿真本体"
                    } else {
                        "Simulation"
                    },
                    if is_real { 2 } else { 0 },
                    &dev.meta.name,
                    light,
                );
                self.append(cx, &body, hdr);
                self.list_insp_close_btn = Some(close_btn);
                let sub = dorobot_robotics_ui::make_web_subcard(cx, light);
                let r1 = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "唯一 ID" } else { "ID" }, &dev.meta.reference.key());
                let r2 = dorobot_robotics_ui::make_web_kv_row(cx, "Profile", &dev.contract.robot_profile);
                let r3 = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "就绪状态" } else { "Readiness" }, &format!("{}", dev.readiness));
                self.append(cx, &sub, r1);
                self.append(cx, &sub, r2);
                self.append(cx, &sub, r3);
                self.append(cx, &body, sub);
                let row = mk_row(cx);
                let b_open = mk_btn(cx, if zh { "3D 预览与配置 →" } else { "3D Preview & Config →" }, true);
                let b_tele = mk_btn(cx, if zh { "遥操测试" } else { "Teleop Test" }, false);
                let b_copy = mk_btn(cx, if zh { "复制 ID" } else { "Copy ID" }, false);
                self.append(cx, &row, b_open.clone());
                self.append(cx, &row, b_tele.clone());
                self.append(cx, &row, b_copy.clone());
                self.append(cx, &body, row);
                self.list_insp_action_open = Some((b_open, sel));
                self.list_insp_action_teleop = Some((b_tele, None));
                self.list_insp_action_copy_id = Some((b_copy, dev.meta.reference.key()));
            }
            RmSelectedListItem::Physical(rid) => {
                let Some(rec) = self
                    .physical
                    .registry
                    .robots
                    .iter()
                    .find(|r| r.robot_id == rid)
                    .cloned()
                else {
                    self.selected_list_item = None;
                    insp.set_visible(cx, false);
                    return;
                };
                let (hdr, close_btn) = dorobot_robotics_ui::make_web_inspector_header(
                    cx,
                    if zh { "已登记实体机" } else { "Registered Physical" },
                    if rec.hardware_identity_ready() { 1 } else { 2 },
                    &rec.display_name,
                    light,
                );
                self.append(cx, &body, hdr);
                self.list_insp_close_btn = Some(close_btn);
                let sub = dorobot_robotics_ui::make_web_subcard(cx, light);
                let r1 = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "唯一 ID" } else { "ID" }, &rec.robot_id);
                let r2 = dorobot_robotics_ui::make_web_kv_row(cx, "Profile", &rec.profile_id);
                let r3 = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "接入方式" } else { "Transport" }, rec.transport.short_label());
                let ep = match &rec.transport {
                    dorobot_studio_core::fleet_registry::PhysicalRobotTransport::SerialUsb {
                        follower_port,
                        leader_port,
                        baud_rate,
                        ..
                    } => format!(
                        "{}{} @ {baud_rate} bps",
                        follower_port,
                        leader_port
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(|l| format!(" / {l}"))
                            .unwrap_or_default()
                    ),
                    _ => dorobot_studio_core::fleet_registry::effective_zenoh_endpoint(&rec)
                        .unwrap_or_else(|e| e),
                };
                let r4 = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "生效端点" } else { "Endpoint" }, &ep);
                self.append(cx, &sub, r1);
                self.append(cx, &sub, r2);
                self.append(cx, &sub, r3);
                self.append(cx, &sub, r4);
                if !rec.is_serial_usb() {
                    let mac = rec
                        .confirmed_mac
                        .as_deref()
                        .unwrap_or(if zh { "待核验 (R1)" } else { "Pending (R1)" });
                    let r5 = dorobot_robotics_ui::make_web_kv_row(cx, "MAC", mac);
                    self.append(cx, &sub, r5);
                }
                if let Some(p) = self.physical.last_probe_by_robot.get(&rec.robot_id) {
                    let r6 = dorobot_robotics_ui::make_web_kv_row(cx, if zh { "最近探测" } else { "Last Probe" }, p);
                    self.append(cx, &sub, r6);
                }
                self.append(cx, &body, sub);
                let is_default =
                    self.physical.registry.default_robot_id.as_deref() == Some(rec.robot_id.as_str());
                let row1 = mk_row(cx);
                let b_open = mk_btn(cx, if zh { "连接与自检 →" } else { "Connect & Check →" }, true);
                let b_edit = mk_btn(cx, if zh { "编辑向导" } else { "Edit" }, false);
                let b_probe = mk_btn(cx, if zh { "探测连通" } else { "Probe" }, false);
                self.append(cx, &row1, b_open.clone());
                self.append(cx, &row1, b_edit.clone());
                self.append(cx, &row1, b_probe.clone());
                self.append(cx, &body, row1);
                let row2 = mk_row(cx);
                let b_tele = mk_btn(cx, if zh { "遥操测试" } else { "Teleop Test" }, false);
                let b_def = mk_btn(
                    cx,
                    if is_default {
                        if zh { "当前默认" } else { "Default" }
                    } else if zh {
                        "设为默认"
                    } else {
                        "Set Default"
                    },
                    false,
                );
                dorobot_robotics_ui::set_button_enabled(cx, &b_def, !is_default);
                let b_del = mk_btn(cx, if zh { "删除" } else { "Delete" }, false);
                let b_copy = mk_btn(cx, if zh { "复制 ID" } else { "Copy ID" }, false);
                self.append(cx, &row2, b_tele.clone());
                self.append(cx, &row2, b_def.clone());
                self.append(cx, &row2, b_copy.clone());
                self.append(cx, &row2, b_del.clone());
                self.append(cx, &body, row2);
                self.list_insp_action_open = Some((b_open, sel));
                self.list_insp_action_edit = Some((b_edit, rec.robot_id.clone()));
                self.list_insp_action_probe = Some((b_probe, rec.robot_id.clone()));
                self.list_insp_action_teleop = Some((b_tele, Some(rec.robot_id.clone())));
                self.list_insp_action_default = Some((b_def, rec.robot_id.clone()));
                self.list_insp_action_delete = Some((b_del, rec.robot_id.clone()));
                self.list_insp_action_copy_id = Some((b_copy, rec.robot_id));
            }
        }
        dorobot_robotics_ui::apply_page_theme(cx, &body, light);
        cx.widget_tree_mark_dirty(insp.widget_uid());
    }
    fn rebuild_unified_robot_cards(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        use crate::physical_tab::RobotListFilter;
        let zh = self.language == Language::Chinese;
        let query = self
            .root
            .text_input(cx, ids!(rm_list_search))
            .text()
            .trim()
            .to_lowercase();
        let filter = self.physical.list_filter;
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        let sim_assets: Vec<&RobotAsset> = s
            .resources
            .robot_assets
            .values()
            .filter(|a| {
                !s.resources
                    .archived_robot_assets
                    .contains(&a.meta.reference.key())
            })
            .map(std::ops::Deref::deref)
            .collect();
        // Fallback devices without a matching robot_asset so seeded G1/SO-101/Nano sims always appear.
        let asset_profiles: std::collections::BTreeSet<String> = sim_assets
            .iter()
            .filter_map(|a| a.mapped_profile_id.clone())
            .collect();
        let asset_keys: std::collections::BTreeSet<String> = sim_assets
            .iter()
            .map(|a| a.meta.reference.key())
            .collect();
        let fallback_devices: Vec<&DeviceDefinition> = s
            .resources
            .devices
            .values()
            .filter(|d| {
                let asset_ref = d
                    .configuration
                    .get("robot_asset")
                    .and_then(|v| serde_json::from_value::<ResourceRef>(v.clone()).ok());
                if let Some(r) = asset_ref {
                    if asset_keys.contains(&r.key()) {
                        return false;
                    }
                }
                !asset_profiles.contains(&d.contract.robot_profile)
            })
            .collect();
        let is_real_template_dev = |d: &&DeviceDefinition| -> bool {
            d.contract.robot_profile.ends_with("_real")
                || d.configuration
                    .get("provenance")
                    .and_then(|v| v.as_str())
                    == Some("real")
        };
        let sim_dev_count = fallback_devices.iter().filter(|d| !is_real_template_dev(d)).count();
        let phys_tmpl_count = fallback_devices.iter().filter(|d| is_real_template_dev(d)).count();
        let sim_total = sim_assets.len() + sim_dev_count;
        let phys_robots = self.physical.registry.robots.clone();
        let phys_total = phys_robots.len();
        let total = sim_total + phys_tmpl_count + phys_total;
        let kpi_sig = format!("{zh}|{light}|{total}|{sim_total}|{phys_total}|{phys_tmpl_count}");
        if kpi_sig != self.rm_kpi_strip_sig {
            use dorobot_robotics_ui::web_kit::{
                make_kpi_card, rebuild_web_grid, ICON_BOT, ICON_CPU, ICON_GAMEPAD,
                ICON_HARD_DRIVE,
            };
            self.rm_kpi_strip_sig = kpi_sig;
            let strip = self.root.widget(cx, ids!(rm_kpi_strip));
            let kpis = vec![
                make_kpi_card(
                    cx,
                    if zh { "总资产数" } else { "Total Assets" },
                    &total.to_string(),
                    ICON_BOT,
                    0,
                    light,
                ),
                make_kpi_card(
                    cx,
                    if zh { "仿真本体" } else { "Simulation" },
                    &sim_total.to_string(),
                    ICON_CPU,
                    1,
                    light,
                ),
                make_kpi_card(
                    cx,
                    if zh { "已登记实体机" } else { "Physical Fleet" },
                    &phys_total.to_string(),
                    ICON_HARD_DRIVE,
                    3,
                    light,
                ),
                make_kpi_card(
                    cx,
                    if zh { "实机模板" } else { "Physical Templates" },
                    &phys_tmpl_count.to_string(),
                    ICON_GAMEPAD,
                    2,
                    light,
                ),
            ];
            rebuild_web_grid(cx, &strip, kpis, 4, 12.0);
        }
        self.root.label(cx, ids!(rm_list_summary)).set_text(
            cx,
            &if zh {
                format!("共 {total} 台（仿真本体 {sim_total} · 实机模板 {phys_tmpl_count} · 已登记实体机 {phys_total}）· 列表优先视图，点击卡片进入预览/连接")
            } else {
                format!("{total} robots ({sim_total} sim · {phys_tmpl_count} physical template · {phys_total} registered) · Select a card to inspect or connect")
            },
        );
        for (btn_id, target) in [
            (ids!(rm_list_filter_all) as &[LiveId], RobotListFilter::All),
            (ids!(rm_list_filter_sim), RobotListFilter::SimOnly),
            (ids!(rm_list_filter_template), RobotListFilter::PhysicalTemplates),
            (ids!(rm_list_filter_physical), RobotListFilter::PhysicalOnly),
        ] {
            crate::style::set_toggle_active(
                cx,
                &self.root.widget(cx, btn_id),
                filter == target,
            );
        }

        let selected_item = self.selected_list_item.clone();
        let sig = format!(
            "{zh}|{light}|{filter:?}|{query}|{selected_item:?}|{:?}|{:?}|{:?}|{:?}",
            sim_assets
                .iter()
                .map(|a| (&a.meta.reference.id, a.meta.reference.version, &a.meta.name))
                .collect::<Vec<_>>(),
            fallback_devices
                .iter()
                .map(|d| (&d.meta.reference.id, d.meta.reference.version, &d.meta.name))
                .collect::<Vec<_>>(),
            phys_robots
                .iter()
                .map(|r| (&r.robot_id, &r.display_name, &r.confirmed_mac, r.builtin_sample))
                .collect::<Vec<_>>(),
            self.physical.registry.default_robot_id,
        );
        if sig == self.unified_list_sig {
            return;
        }
        self.unified_list_sig = sig;
        self.unified_sim_open_btns.clear();
        self.unified_phys_open_btns.clear();
        self.unified_teleop_btns.clear();
        self.unified_inspect_btns.clear();

        let container = self.root.widget(cx, ids!(rm_unified_cards));
        dorobot_robotics_ui::clear_web_children(cx, &container);
        let mk_card = |cx: &mut Cx, highlight: bool| {
            dorobot_robotics_ui::make_web_surface_card(cx, highlight, light)
        };
        let mk_btn = |cx: &mut Cx, label: &str, primary: bool| {
            let b = cx.with_vm(|vm| {
                let v = if primary {
                    script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Primary{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
                    })
                } else {
                    script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Ghost{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
                    })
                };
                WidgetRef::script_from_value(vm, v)
            });
            b.set_text(cx, label);
            b
        };

        let mut cards: Vec<WidgetRef> = Vec::new();
        let mut shown = 0usize;
        let mut selected_still_shown = false;
        if matches!(
            filter,
            RobotListFilter::All | RobotListFilter::SimOnly | RobotListFilter::PhysicalTemplates
        ) {
            if matches!(filter, RobotListFilter::All | RobotListFilter::SimOnly) {
                for asset in sim_assets {
                let profile = asset.mapped_profile_id.as_deref().unwrap_or("—");
                let hay = format!(
                    "{} {} {} {}",
                    asset.meta.name,
                    asset.robot_name,
                    asset.meta.reference.key(),
                    profile
                )
                .to_lowercase();
                if !query.is_empty() && !hay.contains(&query) {
                    continue;
                }
                let item_key = RmSelectedListItem::SimAsset(asset.meta.reference.clone());
                let is_sel = selected_item.as_ref() == Some(&item_key);
                if is_sel {
                    selected_still_shown = true;
                }
                let card = mk_card(cx, is_sel);
                let is_sample = asset.source.to_lowercase().contains("builtin")
                    || asset.source.to_lowercase().contains("bundled")
                    || asset.source.to_lowercase().contains("sample");
                let hdr = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let title_lbl = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Title{width:Fill max_lines:1 text:""}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                title_lbl.set_text(cx, &asset.meta.name);
                let st_chip = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.StatusChip{}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                dorobot_robotics_ui::set_chip_tone(
                    cx,
                    &st_chip,
                    if is_sample {
                        if zh { "仿真示例" } else { "Sim Sample" }
                    } else if zh {
                        "仿真本体"
                    } else {
                        "Simulation"
                    },
                    light,
                    0,
                );
                self.append(cx, &hdr, title_lbl);
                self.append(cx, &hdr, st_chip);
                self.append(cx, &card, hdr);
                let tags = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let mc = dorobot_robotics_ui::make_mono_chip(cx, &asset.meta.reference.key(), light);
                let ot1 = dorobot_robotics_ui::make_outline_tag(cx, profile, light);
                let ot2 = dorobot_robotics_ui::make_outline_tag(
                    cx,
                    &format!("{} DoF", asset.joints.len()),
                    light,
                );
                self.append(cx, &tags, mc);
                self.append(cx, &tags, ot1);
                self.append(cx, &tags, ot2);
                self.append(cx, &card, tags);
                let meta = if zh {
                    format!(
                        "{} 连杆 · {} 关节 · {} 传感器",
                        asset.links.len(),
                        asset.joints.len(),
                        asset.sensors.len()
                    )
                } else {
                    format!(
                        "{} links · {} joints · {} sensors",
                        asset.links.len(),
                        asset.joints.len(),
                        asset.sensors.len()
                    )
                };
                self.body(cx, &card, &meta);
                let hl = dorobot_robotics_ui::make_web_hairline(cx, light);
            self.append(cx, &card, hl);
                let row = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let open_b = mk_btn(cx, if zh { "3D 预览与配置" } else { "3D Preview & Config" }, true);
                let insp_b = mk_btn(cx, if zh { "查看详情" } else { "Inspect" }, false);
                let tele_b = mk_btn(cx, if zh { "遥操测试" } else { "Teleop Test" }, false);
                self.append(cx, &row, open_b.clone());
                self.append(cx, &row, insp_b.clone());
                self.append(cx, &row, tele_b.clone());
                self.append(cx, &card, row);
                cards.push(card);
                self.unified_sim_open_btns.push((open_b, asset.meta.reference.clone(), false));
                self.unified_inspect_btns.push((insp_b, item_key));
                self.unified_teleop_btns.push((tele_b, None));
                shown += 1;
                }
            }
            for dev in fallback_devices {
                let is_real_def = is_real_template_dev(&dev);
                if is_real_def && filter == RobotListFilter::SimOnly {
                    continue;
                }
                if !is_real_def && filter == RobotListFilter::PhysicalTemplates {
                    continue;
                }
                let hay = format!(
                    "{} {} {}",
                    dev.meta.name,
                    dev.meta.reference.key(),
                    dev.contract.robot_profile
                )
                .to_lowercase();
                if !query.is_empty() && !hay.contains(&query) {
                    continue;
                }
                let item_key = RmSelectedListItem::DeviceTemplate(dev.meta.reference.clone());
                let is_sel = selected_item.as_ref() == Some(&item_key);
                if is_sel {
                    selected_still_shown = true;
                }
                let card = mk_card(cx, is_sel);
                let is_real_def = dev.contract.robot_profile.ends_with("_real")
                    || dev
                        .configuration
                        .get("provenance")
                        .and_then(|v| v.as_str())
                        == Some("real");
                let hdr = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let title_lbl = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Title{width:Fill max_lines:1 text:""}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                title_lbl.set_text(cx, &dev.meta.name);
                let st_chip = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.StatusChip{}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                dorobot_robotics_ui::set_chip_tone(
                    cx,
                    &st_chip,
                    if is_real_def {
                        if zh { "实机模板" } else { "Physical Template" }
                    } else if zh {
                        "仿真示例"
                    } else {
                        "Sim Sample"
                    },
                    light,
                    if is_real_def { 2 } else { 0 },
                );
                self.append(cx, &hdr, title_lbl);
                self.append(cx, &hdr, st_chip);
                self.append(cx, &card, hdr);
                let tags = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let mc = dorobot_robotics_ui::make_mono_chip(cx, &dev.meta.reference.key(), light);
                let ot1 = dorobot_robotics_ui::make_outline_tag(cx, &dev.contract.robot_profile, light);
                self.append(cx, &tags, mc);
                self.append(cx, &tags, ot1);
                self.append(cx, &card, tags);
                let meta = if zh {
                    format!("就绪状态: {}", dev.readiness)
                } else {
                    format!("Status: {}", dev.readiness)
                };
                self.body(cx, &card, &meta);
                let hl = dorobot_robotics_ui::make_web_hairline(cx, light);
            self.append(cx, &card, hl);
                let row = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let open_b = mk_btn(cx, if zh { "3D 预览与配置" } else { "3D Preview & Config" }, true);
                let insp_b = mk_btn(cx, if zh { "查看详情" } else { "Inspect" }, false);
                let tele_b = mk_btn(cx, if zh { "遥操测试" } else { "Teleop Test" }, false);
                self.append(cx, &row, open_b.clone());
                self.append(cx, &row, insp_b.clone());
                self.append(cx, &row, tele_b.clone());
                self.append(cx, &card, row);
                cards.push(card);
                self.unified_sim_open_btns.push((open_b, dev.meta.reference.clone(), true));
                self.unified_inspect_btns.push((insp_b, item_key));
                self.unified_teleop_btns.push((tele_b, None));
                shown += 1;
            }
        }
        if matches!(filter, RobotListFilter::All | RobotListFilter::PhysicalOnly) {
            let default_id = self.physical.registry.default_robot_id.clone();
            for rec in &phys_robots {
                let effective = match &rec.transport {
                    dorobot_studio_core::fleet_registry::PhysicalRobotTransport::SerialUsb {
                        follower_port,
                        leader_port,
                        ..
                    } => {
                        format!(
                            "{} {}",
                            follower_port,
                            leader_port.as_deref().unwrap_or("")
                        )
                    }
                    _ => dorobot_studio_core::fleet_registry::effective_zenoh_endpoint(rec)
                        .unwrap_or_else(|e| format!("invalid: {e}")),
                };
                let hay = format!(
                    "{} {} {} {}",
                    rec.display_name, rec.robot_id, rec.profile_id, effective
                )
                .to_lowercase();
                if !query.is_empty() && !hay.contains(&query) {
                    continue;
                }
                let is_default = default_id.as_deref() == Some(rec.robot_id.as_str());
                let item_key = RmSelectedListItem::Physical(rec.robot_id.clone());
                let is_sel = selected_item.as_ref() == Some(&item_key);
                if is_sel {
                    selected_still_shown = true;
                }
                let card = mk_card(cx, is_sel || is_default);
                let default_tag = if is_default {
                    if zh { " ★ 默认" } else { " ★ Default" }
                } else {
                    ""
                };
                let hdr = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let title_lbl = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.Title{width:Fill max_lines:1 text:""}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                title_lbl.set_text(cx, &format!("{}{default_tag}", rec.display_name));
                let st_chip = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotmanager.StatusChip{}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let (st_txt, st_tone) = if rec.builtin_sample {
                    (if zh { "实体示例" } else { "Sample" }, 0)
                } else if rec.hardware_identity_ready() {
                    (if zh { "实体就绪" } else { "Ready" }, 1)
                } else {
                    (if zh { "待核验" } else { "WAIT_DEVICE" }, 2)
                };
                dorobot_robotics_ui::set_chip_tone(cx, &st_chip, st_txt, light, st_tone);
                self.append(cx, &hdr, title_lbl);
                self.append(cx, &hdr, st_chip);
                self.append(cx, &card, hdr);
                let tags = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let mc = dorobot_robotics_ui::make_mono_chip(cx, &rec.robot_id, light);
                let ot1 = dorobot_robotics_ui::make_outline_tag(cx, &rec.profile_id, light);
                let ot2 = dorobot_robotics_ui::make_outline_tag(cx, rec.transport.short_label(), light);
                self.append(cx, &tags, mc);
                self.append(cx, &tags, ot1);
                self.append(cx, &tags, ot2);
                self.append(cx, &card, tags);
                let meta = match &rec.transport {
                    dorobot_studio_core::fleet_registry::PhysicalRobotTransport::SerialUsb {
                        follower_port,
                        leader_port,
                        baud_rate,
                        ..
                    } => {
                        let leader_part = leader_port
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(|lp| {
                                if zh {
                                    format!(" · 主臂 {lp}")
                                } else {
                                    format!(" · Leader {lp}")
                                }
                            })
                            .unwrap_or_default();
                        let ready_badge = if rec.builtin_sample {
                            if zh {
                                "示例离线 · 未连接实体机（插入 USB 机械臂后探测）"
                            } else {
                                "Sample offline · plug USB arm to probe"
                            }
                        } else if rec.hardware_identity_ready() {
                            if zh { "USB 就绪" } else { "USB READY" }
                        } else if zh {
                            "WAIT_DEVICE · 串口未连接"
                        } else {
                            "WAIT_DEVICE · serial disconnected"
                        };
                        if zh {
                            format!(
                                "USB 串口 · 从臂 {follower_port}{leader_part} · {baud_rate} bps · {ready_badge}"
                            )
                        } else {
                            format!(
                                "USB Serial · Follower {follower_port}{leader_part} · {baud_rate} bps · {ready_badge}"
                            )
                        }
                    }
                    _ => {
                        let status_tag = if rec.builtin_sample {
                            if zh {
                                "示例离线 · 未连接实体机（占位地址，离线不报错）"
                            } else {
                                "Sample offline · placeholder only (no auto-connect)"
                            }
                        } else if rec.confirmed_mac.is_some() {
                            if zh { "MAC 已核验 (R1)" } else { "MAC confirmed (R1)" }
                        } else if zh {
                            "待核验 MAC (R1)"
                        } else {
                            "MAC unconfirmed (R1)"
                        };
                        format!("Zenoh: {effective} · {status_tag}")
                    }
                };
                self.body(cx, &card, &meta);
                let hl = dorobot_robotics_ui::make_web_hairline(cx, light);
            self.append(cx, &card, hl);
                let row = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                let open_b = mk_btn(cx, if zh { "连接与自检" } else { "Connect & Check" }, true);
                let insp_b = mk_btn(cx, if zh { "查看详情" } else { "Inspect" }, false);
                let tele_b = mk_btn(cx, if zh { "遥操测试" } else { "Teleop Test" }, false);
                self.append(cx, &row, open_b.clone());
                self.append(cx, &row, insp_b.clone());
                self.append(cx, &row, tele_b.clone());
                self.append(cx, &card, row);
                cards.push(card);
                self.unified_phys_open_btns.push((open_b, rec.robot_id.clone()));
                self.unified_inspect_btns.push((insp_b, item_key));
                self.unified_teleop_btns.push((tele_b, Some(rec.robot_id.clone())));
                shown += 1;
            }
        }
        dorobot_robotics_ui::rebuild_web_grid(cx, &container, cards, 2, 14.0);
        if shown == 0 {
            self.body(
                cx,
                &container,
                if zh {
                    "没有匹配的机器人，请调整筛选条件或点击上方按钮导入/注册。"
                } else {
                    "No matching robots. Adjust filters or import/register one above."
                },
            );
        }
        if self.selected_list_item.is_some() && !selected_still_shown {
            self.selected_list_item = None;
        }
        dorobot_robotics_ui::apply_page_theme(cx, &container, light);
        cx.widget_tree_mark_dirty(container.widget_uid());
        container.redraw(cx);
        self.rebuild_list_inspector(cx, s);
    }
    fn sync_primary_tab_chrome(&self, cx: &mut Cx) {
        let tab = self.physical.tab;
        self.root
            .widget(cx, ids!(rm_back_to_list))
            .set_visible(cx, false);
        self.root
            .widget(cx, ids!(rm_new))
            .set_visible(cx, tab == crate::physical_tab::RobotManagerTab::Models);
        self.root
            .widget(cx, ids!(rm_fit))
            .set_visible(cx, tab == crate::physical_tab::RobotManagerTab::Models);
        for (btn_id, target) in [
            (ids!(rm_tab_list) as &[LiveId], crate::physical_tab::RobotManagerTab::UnifiedList),
            (ids!(rm_tab_models), crate::physical_tab::RobotManagerTab::Models),
            (ids!(rm_tab_physical), crate::physical_tab::RobotManagerTab::Physical),
            (ids!(rm_tab_teleop), crate::physical_tab::RobotManagerTab::TeleopTest),
            (ids!(rm_tab_hw_tools), crate::physical_tab::RobotManagerTab::HwTools),
        ] {
            crate::style::set_toggle_active(
                cx,
                &self.root.widget(cx, btn_id),
                tab == target,
            );
        }
    }
    fn sync_physical_tab(&mut self, cx: &mut Cx) {
        self.physical.poll_job();
        self.physical.poll_telemetry();
        let tab = self.physical.tab;
        self.sync_primary_tab_chrome(cx);
        self.root
            .widget(cx, ids!(rm_list_page))
            .set_visible(cx, tab == crate::physical_tab::RobotManagerTab::UnifiedList);
        self.root
            .widget(cx, ids!(rm_models_page))
            .set_visible(cx, tab == crate::physical_tab::RobotManagerTab::Models);
        self.root
            .widget(cx, ids!(rm_physical_page))
            .set_visible(cx, tab == crate::physical_tab::RobotManagerTab::Physical);
        self.root
            .widget(cx, ids!(rm_teleop_page))
            .set_visible(cx, tab == crate::physical_tab::RobotManagerTab::TeleopTest);
        self.root
            .widget(cx, ids!(rm_hw_page))
            .set_visible(cx, tab == crate::physical_tab::RobotManagerTab::HwTools);
        self.sync_hw_tools_group_visibility(cx);
        let zh = self.language == Language::Chinese;
        self.root
            .widget(cx, ids!(rm_enter_sim_capture))
            .set_visible(cx, self.mode != Mode::Import);
        self.sync_onboarding_hints(cx);
        self.root
            .check_box(cx, ids!(rm_onboard_mac_confirm_chk))
            .set_active(cx, self.physical.mac_confirmed, Animate::No);
        self.root
            .button(cx, ids!(rm_btn_telemetry_toggle))
            .set_text(
                cx,
                if self.physical.telemetry_worker.is_some() {
                    if zh { "断开实时遥测" } else { "Disconnect telemetry" }
                } else if zh {
                    "连接实时遥测"
                } else {
                    "Connect telemetry"
                },
            );
        self.rebuild_discovered_cards(cx);
        self.rebuild_phys_kpi_strips(cx);
        self.rebuild_fleet_cards(cx);
        self.rebuild_phys_inspector(cx);
        self.sync_wizard_modal(cx);
        self.root
            .label(cx, ids!(rm_telemetry_4layer_card))
            .set_text(cx, &self.physical.format_4layer_summary(!zh));
        self.root
            .label(cx, ids!(rm_telemetry_lowstate_card))
            .set_text(cx, &self.physical.format_lowstate_summary(!zh));
        let status_head = localize_physical_status(&self.physical.status_text, zh);
        let status = if !self.physical.doctor_output.is_empty() {
            format!("{status_head}\n{}", self.physical.doctor_output)
        } else {
            status_head
        };
        self.root
            .label(cx, ids!(rm_physical_status))
            .set_text(cx, &status);
        if tab == crate::physical_tab::RobotManagerTab::TeleopTest {
            self.sync_teleop_tab(cx);
        }
    }
    fn sync_hw_tools_group_visibility(&self, cx: &mut Cx) {
        let g = self.physical.hw_group;
        self.root
            .widget(cx, ids!(rm_hw_calib_box))
            .set_visible(cx, g == crate::physical_tab::HwToolsGroup::Calibration);
        self.root
            .widget(cx, ids!(rm_hw_nano_box))
            .set_visible(cx, g == crate::physical_tab::HwToolsGroup::NanoBase);
        self.root
            .widget(cx, ids!(rm_hw_mirror_box))
            .set_visible(cx, g == crate::physical_tab::HwToolsGroup::LiveMirror);
        let mm = self.physical.mirror_mode;
        self.root
            .widget(cx, ids!(rm_mirror_3d_box))
            .set_visible(cx, mm == crate::physical_tab::LiveMirrorViewMode::Mirror3D);
        self.root
            .widget(cx, ids!(rm_operate_box))
            .set_visible(cx, mm == crate::physical_tab::LiveMirrorViewMode::OperatePlay);
        for (btn_id, target) in [
            (ids!(rm_hw_grp_calib) as &[LiveId], crate::physical_tab::HwToolsGroup::Calibration),
            (ids!(rm_hw_grp_nano), crate::physical_tab::HwToolsGroup::NanoBase),
            (ids!(rm_hw_grp_mirror), crate::physical_tab::HwToolsGroup::LiveMirror),
        ] {
            crate::style::set_toggle_active(
                cx,
                &self.root.widget(cx, btn_id),
                g == target,
            );
        }
        crate::style::set_toggle_active(
            cx,
            &self.root.widget(cx, ids!(rm_mirror_mode_3d)),
            mm == crate::physical_tab::LiveMirrorViewMode::Mirror3D,
        );
        crate::style::set_toggle_active(
            cx,
            &self.root.widget(cx, ids!(rm_mirror_mode_operate)),
            mm == crate::physical_tab::LiveMirrorViewMode::OperatePlay,
        );
    }
    fn sync_hw_tools_tab(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        use dorobot_studio_core::{
            api::{telemetry::MirrorPhase, JointProgress},
            data::telemetry_model::{TelemetryModel, SO101_MODEL_ID},
            ui::play::PlayScreenWidgetRefExt,
        };
        let zh = self.language == Language::Chinese;
        self.sync_hw_tools_group_visibility(cx);

        // Group 1: 6-joint calibration wizard + 3D viewport (isolated from Group 2 Nano state).
        let hw = context.backend.hardware();
        let nano_selected = hw.nano.is_some();
        self.hw_nano_active = nano_selected;
        let steps_txt = if nano_selected || hw.steps.is_empty() {
            if zh {
                "配置 → 设备 → 标定 → 相机 → 录制".to_string()
            } else {
                "Profile → Devices → Calibrate → Cameras → Record".to_string()
            }
        } else {
            hw.steps
                .iter()
                .map(|s| localize_hw_step_title(&s.title, zh))
                .collect::<Vec<_>>()
                .join(" → ")
        };
        self.root
            .label(cx, ids!(rm_hw_steps_lbl))
            .set_text(cx, &steps_txt);
        let is_nano_inst = nano_selected
            || hw.instruction.trim_start().starts_with("Mobile base:");
        let inst = if is_nano_inst || hw.instruction.is_empty() {
            let done = if nano_selected { 0 } else { hw.joints_done() };
            let total = if nano_selected { 0 } else { hw.joints.len() };
            if zh {
                format!(
                    "已标定 {done}/{total} 关节 · 连接串口臂后点击「开始 / 继续标定」(WAIT_DEVICE)"
                )
            } else {
                format!(
                    "{done}/{total} joints done · connect serial arm to calibrate (WAIT_DEVICE)"
                )
            }
        } else {
            format!(
                "{} ({}/{})",
                localize_hw_instruction(&hw.instruction, zh),
                hw.joints_done(),
                hw.joints.len()
            )
        };
        self.root
            .label(cx, ids!(rm_hw_calib_inst))
            .set_text(cx, &inst);
        let joint_ids = [
            ids!(rm_hw_joint_0) as &[LiveId],
            ids!(rm_hw_joint_1),
            ids!(rm_hw_joint_2),
            ids!(rm_hw_joint_3),
            ids!(rm_hw_joint_4),
            ids!(rm_hw_joint_5),
        ];
        for (i, jid) in joint_ids.iter().enumerate() {
            let txt = if let Some(j) = hw.joints.get(i) {
                let st = match j.progress {
                    JointProgress::Done => if zh { "已完成" } else { "Done" },
                    JointProgress::Partial => if zh { "标定中" } else { "Keep moving" },
                    JointProgress::NotStarted => if zh { "待扫行程" } else { "Not started" },
                };
                let pct = (j.swept * 100.0).clamp(0.0, 100.0);
                format!(
                    "{} · {:.1}° [{:.0}..{:.0}] · {pct:.0}% · {st}",
                    j.name, j.current_deg, j.min_deg, j.max_deg
                )
            } else if self.hw_calib_joint_deg[i].abs() > 0.1 {
                if zh {
                    format!("joint_{i} · 预览角 {:.0}°（拖动滑块实时预览）", self.hw_calib_joint_deg[i])
                } else {
                    format!("joint_{i} · Preview {:.0}°", self.hw_calib_joint_deg[i])
                }
            } else {
                format!("joint_{i} · {}", if zh { "待扫行程 0%" } else { "Pending 0%" })
            };
            self.root.label(cx, jid).set_text(cx, &txt);
        }
        let live_arm_urdf = if nano_selected {
            None
        } else {
            hw.robot_urdf.clone().filter(|(urdf, assets)| {
                let urdf_lc = urdf.to_string_lossy().to_ascii_lowercase();
                let assets_lc = assets.to_string_lossy().to_ascii_lowercase();
                !urdf_lc.contains("adora_nano") && !assets_lc.contains("adora_nano")
            })
        };
        let is_live_urdf = live_arm_urdf.is_some();
        let is_live_mirror = is_live_urdf && !hw.live_angles.is_empty();
        let desired_urdf = live_arm_urdf.or_else(|| {
            TelemetryModel::resolve(SO101_MODEL_ID, &dorobot_studio_core::runtime::root())
                .map(|m| (m.urdf, m.assets))
        });
        self.root.label(cx, ids!(rm_hw_viewport_hint)).set_text(
            cx,
            if is_live_mirror {
                if zh { "标定 3D 实时镜像" } else { "Live 3D calibration mirror" }
            } else if desired_urdf.is_some() {
                if zh {
                    "标定 3D 参考模型 · SO-101（待配置/连接实机套件）"
                } else {
                    "3D Reference Model · SO-101 (awaiting physical rig)"
                }
            } else if zh {
                "标定 3D 实时镜像（未找到参考模型）"
            } else {
                "3D calibration mirror (no model found)"
            },
        );
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        let vp_badge = self.root.widget(cx, ids!(rm_hw_viewport_badge));
        dorobot_robotics_ui::set_chip_tone(
            cx,
            &vp_badge,
            if is_live_mirror {
                if zh { "实时镜像" } else { "LIVE" }
            } else if zh {
                "等待设备"
            } else {
                "WAIT_DEVICE"
            },
            light,
            if is_live_mirror { 1 } else { 2 },
        );
        if self.hw_urdf_loaded != desired_urdf {
            self.hw_urdf_loaded = desired_urdf.clone();
            self.hw_urdf_ready = false;
            self.root.robot_view(cx, ids!(rm_hw_viewport)).clear_robot(cx);
            self.hw_loader.request(desired_urdf);
        }
        if let Some(res) = self.hw_loader.take_ready() {
            if let Ok(robot) = res {
                let vp = self.root.robot_view(cx, ids!(rm_hw_viewport));
                let loaded = if let Some(mut v) = vp.borrow_mut() {
                    v.set_robot(cx, robot);
                    if !is_live_urdf && self.hw_calib_joint_deg.iter().any(|d| d.abs() > 1e-4) {
                        let rads: Vec<f32> = self
                            .hw_calib_joint_deg
                            .iter()
                            .map(|d| d.to_radians())
                            .collect();
                        v.set_joint_angles(cx, &rads);
                    }
                    self.hw_urdf_ready = true;
                    true
                } else {
                    false
                };
                if loaded {
                    vp.redraw(cx);
                }
            }
        }
        if self.hw_urdf_ready && is_live_mirror {
            let vp = self.root.robot_view(cx, ids!(rm_hw_viewport));
            if let Some(mut v) = vp.borrow_mut() {
                v.set_joint_angles(cx, &hw.live_angles);
            };
        }
        if is_live_mirror {
            let slider_ids = [
                ids!(rm_hw_joint_slider_0) as &[LiveId],
                ids!(rm_hw_joint_slider_1),
                ids!(rm_hw_joint_slider_2),
                ids!(rm_hw_joint_slider_3),
                ids!(rm_hw_joint_slider_4),
                ids!(rm_hw_joint_slider_5),
            ];
            for (i, sid) in slider_ids.iter().enumerate() {
                if let Some(j) = hw.joints.get(i) {
                    let deg = j.current_deg.clamp(-90.0, 90.0);
                    self.root.slider(cx, sid).set_value(cx, deg as f64);
                }
            }
        }

        // Group 2: Adora Nano Feetech base serial + bus test
        if let Some(nano) = &hw.nano {
            let mode_tag = if nano.mock {
                if zh { "仿真总线 (OFFLINE_MOCK)" } else { "Simulated bus (OFFLINE_MOCK)" }
            } else if zh {
                "实体串口"
            } else {
                "Physical serial"
            };
            self.root.label(cx, ids!(rm_nano_state_lbl)).set_text(
                cx,
                &format!(
                    "{}：{} · {mode_tag}",
                    if zh { "状态" } else { "State" },
                    localize_nano_phase(&nano.phase, zh)
                ),
            );
            self.root
                .label(cx, ids!(rm_nano_detail_lbl))
                .set_text(cx, &localize_nano_detail(&nano.detail, zh));
            self.root.label(cx, ids!(rm_nano_wheels_lbl)).set_text(
                cx,
                &format!(
                    "{}：{:?} · {}：{}",
                    if zh { "轮速指令计数" } else { "Command ticks" },
                    nano.command_ticks,
                    if zh { "应答" } else { "Acks" },
                    nano.acks
                ),
            );
        } else {
            self.root.label(cx, ids!(rm_nano_state_lbl)).set_text(
                cx,
                if zh { "状态：未连接 (WAIT_DEVICE)" } else { "State: disconnected (WAIT_DEVICE)" },
            );
            self.root.label(cx, ids!(rm_nano_detail_lbl)).set_text(
                cx,
                if zh {
                    "选择 USB 串口连接实体底盘，或使用仿真总线测试 (OFFLINE_MOCK)"
                } else {
                    "Select a USB serial port or run simulated bus test (OFFLINE_MOCK)"
                },
            );
        }

        // Group 3a: Zenoh Live 3D Mirror
        if let Some(state) = context.backend.telemetry() {
            let model_id = state.selected.as_ref().and_then(|sel| {
                state
                    .sources
                    .iter()
                    .find(|src| &src.source == sel)
                    .map(|src| src.model_id.as_str())
            });
            let viewer = self.root.robot_view(cx, ids!(rm_mirror_viewport));
            if model_id.is_some() || state.selected.is_none() {
                if self.mirror_desired_model.as_deref() != model_id {
                    self.mirror_desired_model = model_id.map(str::to_owned);
                    self.mirror_model = model_id.and_then(|id| {
                        TelemetryModel::resolve(id, &dorobot_studio_core::runtime::root())
                    });
                    self.mirror_loaded_model = None;
                    self.mirror_applied = None;
                    self.mirror_model_error = None;
                    viewer.clear_robot(cx);
                    self.mirror_loader.request(
                        self.mirror_model
                            .as_ref()
                            .map(|m| (m.urdf.clone(), m.assets.clone())),
                    );
                }
            }
            if let Some(res) = self.mirror_loader.take_ready() {
                match res {
                    Ok(robot) => {
                        if let Some(mut v) = viewer.borrow_mut() {
                            v.set_robot(cx, robot);
                            self.mirror_loaded_model.clone_from(&self.mirror_desired_model);
                        }
                    }
                    Err(e) => self.mirror_model_error = Some(e),
                }
            }
            if let (Some(model), Some(sel), Some(mid)) =
                (&self.mirror_model, &state.selected, &self.mirror_loaded_model)
            {
                if let Some(frame) = state.render_frame(sel, mid, Instant::now()) {
                    let same = self
                        .mirror_applied
                        .as_ref()
                        .is_some_and(|(s, seq)| s == sel && *seq == frame.sequence);
                    if !same {
                        if let Some(mut v) = viewer.borrow_mut() {
                            match model.viewer_angles(&frame.joints, &v.movable_joint_names()) {
                                Ok(angles) => {
                                    v.set_joint_angles(cx, &angles);
                                    self.mirror_model_error = None;
                                }
                                Err(err) => self.mirror_model_error = Some(err.to_string()),
                            }
                        }
                        self.mirror_applied = Some((sel.clone(), frame.sequence));
                    }
                }
            }
            let phase_txt = match state.phase {
                MirrorPhase::Searching => if zh { "正在搜索 Zenoh 机器人" } else { "Searching for Zenoh robots" },
                MirrorPhase::ChooseSource => if zh { "请选择机器人会话" } else { "Select a robot session" },
                MirrorPhase::Waiting => if zh { "等待关节数据" } else { "Waiting for joints" },
                MirrorPhase::Live if self.mirror_loader.loading() => {
                    if zh { "正在加载机器人模型" } else { "Loading robot model" }
                }
                MirrorPhase::Live => if zh { "实时同步" } else { "Live" },
                MirrorPhase::Stale => if zh { "信号陈旧 · 保持末姿态" } else { "Stale · holding last pose" },
                MirrorPhase::Disconnected => {
                    if zh { "已断开 · 保持末姿态" } else { "Disconnected · holding last pose" }
                }
                MirrorPhase::UnsupportedModel => {
                    if zh { "不支持的模型 · 显示关节数据" } else { "Unsupported model · showing joint data" }
                }
                MirrorPhase::Error => if zh { "Zenoh 连接错误" } else { "Zenoh connection error" },
            };
            let mut stream_text = phase_txt.to_owned();
            if let Some(src) = &state.selected {
                let short_sid: String = src.session_id.chars().take(8).collect();
                stream_text.push_str(&format!(" · {} / {short_sid}", src.robot_id));
            }
            if let Some(pose) = &state.latest {
                stream_text.push_str(&format!(
                    " · {:.1} Hz · {} ms · {} missed",
                    pose.receive_hz,
                    pose.received_at.elapsed().as_millis(),
                    pose.missed_samples
                ));
            }
            if let Some(err) = self.mirror_model_error.as_ref().or(state.error.as_ref()) {
                stream_text.push_str(&format!(" · {err}"));
            }
            self.root
                .label(cx, ids!(rm_mirror_stream_lbl))
                .set_text(cx, &stream_text);
            self.root
                .button(cx, ids!(rm_mirror_next_src))
                .set_enabled(cx, state.can_select_source());
            let jtxt = if state.phase == MirrorPhase::UnsupportedModel {
                state
                    .latest
                    .as_ref()
                    .map(|pose| {
                        pose.frame
                            .joints
                            .iter()
                            .map(|j| format!("{}  {:.2} {}", j.name, j.position, j.unit.label()))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            self.root
                .label(cx, ids!(rm_mirror_joints_lbl))
                .set_text(cx, &jtxt);
        }

        // Group 3b: Live operate PlayScreen + Nano sim controls
        let wf = context.backend.workflow();
        let phase_lbl = localize_wf_phase(&wf.phase, zh);
        let op_status = match context.backend.status() {
            Some(s)
                if !s.is_empty()
                    && !s.starts_with("Robot setup · choose Nano simulation")
                    && !s.starts_with("Choose Simulation or Real robot") =>
            {
                let loc = localize_operate_status(s, zh);
                format!("{phase_lbl} · {loc}")
            }
            _ => phase_lbl.to_string(),
        };
        self.root
            .label(cx, ids!(rm_op_status_lbl))
            .set_text(cx, &op_status);
        self.root
            .widget(cx, ids!(rm_operate_play))
            .as_play_screen()
            .sync(cx, context.backend.playback());
        self.operate_localizer.apply_panel(
            cx,
            &self.root.widget(cx, ids!(rm_operate_play)),
            self.language,
        );
    }
}
pub(crate) fn normalize_and_validate_rig_inputs(
    robot_type: &str,
    follower: &str,
    leader: &str,
    cameras: &str,
    task: &str,
    destination: &str,
    zh: bool,
) -> Result<String, String> {
    let norm = match robot_type.trim().to_ascii_lowercase().as_str() {
        "so101" | "so101_follower" | "so-101" => "so101",
        "so100" | "so100_follower" | "so-100" => "so100",
        _ => {
            return Err(if zh {
                "机器人类型必须为 so100 或 so101。".into()
            } else {
                "Robot type must be so100 or so101.".into()
            });
        }
    };
    let f = follower.trim();
    let l = leader.trim();
    if f.is_empty() || l.is_empty() || f == l {
        return Err(if zh {
            "请填写两个不同的从臂与主臂串口。".into()
        } else {
            "Enter different follower and leader serial ports.".into()
        });
    }
    if task.trim().is_empty() {
        return Err(if zh {
            "请填写录制任务描述。".into()
        } else {
            "Describe the task to record.".into()
        });
    }
    if !std::path::Path::new(destination.trim()).is_absolute() {
        return Err(if zh {
            "请填写输出数据集的绝对路径。".into()
        } else {
            "Enter an absolute dataset folder.".into()
        });
    }
    let mut seen = Vec::<String>::new();
    for entry in cameras.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let key = if let Ok(idx) = entry.parse::<u32>() {
            format!("idx:{idx}")
        } else if entry.starts_with('/') {
            format!("path:{entry}")
        } else {
            return Err(if zh {
                "相机请填写数字编号（如 0,1）或以 / 开头的设备路径，并用逗号分隔。".into()
            } else {
                "Use camera numbers (0,1) or device paths starting with /, separated by commas.".into()
            });
        };
        if seen.iter().any(|x| x == &key) {
            return Err(if zh {
                "每个相机必须使用不同的设备。".into()
            } else {
                "Each camera must use a different device.".into()
            });
        }
        seen.push(key);
    }
    if seen.is_empty() {
        return Err(if zh {
            "请至少添加一个相机（例如 0 或 /dev/video0）。".into()
        } else {
            "Add at least one camera, for example 0.".into()
        });
    }
    Ok(norm.to_string())
}
fn localize_hw_step_title(title: &str, zh: bool) -> String {
    if !zh {
        return title.to_string();
    }
    match title.trim() {
        "Profile" => "套件配置",
        "Find port" => "识别串口",
        "Motors" => "舵机检查",
        "Devices" => "设备连接",
        "Calibrate" => "关节标定",
        "Cameras" => "相机配置",
        "Save profile" => "保存配置",
        "Record" => "准备录制",
        other => other,
    }
    .to_string()
}
fn localize_hw_instruction(inst: &str, zh: bool) -> String {
    if !zh {
        return inst.to_string();
    }
    let t = inst.trim();
    if t.starts_with("No serial ports") {
        "未检测到 USB 串口设备，请插入主/从臂后重试 (WAIT_DEVICE)".into()
    } else if t.starts_with("Connect follower") || t.starts_with("Connect the follower") {
        "请连接从臂与主臂串口，并确认供电正常 (WAIT_DEVICE)".into()
    } else if t.starts_with("Move every joint") {
        "请依次缓慢转动全部 6 个关节扫过完整行程".into()
    } else if t.starts_with("Calibration complete") {
        "标定完成，可前往采集页开始录制".into()
    } else {
        inst.to_string()
    }
}
fn localize_nano_phase(phase: &str, zh: bool) -> &str {
    if !zh {
        return phase;
    }
    match phase.trim() {
        "disconnected" => "未连接",
        "starting" => "启动中",
        "ready" | "connected" => "已连接",
        "fault" => "故障",
        "stopped" => "已断开",
        other => other,
    }
}
fn localize_physical_status(text: &str, zh: bool) -> String {
    if !zh {
        return text.to_string();
    }
    let t = text.trim();
    if t == "Tier-0 read-only doctor completed" {
        "Tier-0 只读健康体检已完成".into()
    } else if t == "Tier-0 doctor reported issues" {
        "Tier-0 只读体检发现待处理项".into()
    } else if let Some(rest) = t.strip_prefix("Zenoh discovery found ") {
        format!("Zenoh 发现 {rest}")
    } else if let Some(rest) = t.strip_prefix("Zenoh discovery failed-closed: ") {
        format!("Zenoh 发现已阻断：{rest}")
    } else {
        text.to_string()
    }
}
fn collect_robot_downstream_refs(
    s: &RoboticsSnapshot,
    asset_opt: Option<&ResourceRef>,
    phys_robot_id: Option<&str>,
    zh: bool,
) -> Vec<(String, RmBlockerJump)> {
    let mut blockers = Vec::new();
    let mut matched_devices = std::collections::BTreeSet::new();
    if let Some(asset) = asset_opt {
        let akey = asset.key();
        for (dk, dev) in &s.resources.devices {
            let refs_asset = dev
                .configuration
                .get("robot_asset")
                .and_then(|v| serde_json::from_value::<ResourceRef>(v.clone()).ok())
                .is_some_and(|r| r.key() == akey);
            if refs_asset {
                matched_devices.insert(dk.clone());
            }
        }
    }
    if let Some(rid) = phys_robot_id {
        for (dk, dev) in &s.resources.devices {
            let refs_phys = dev
                .configuration
                .get("physical_device_id")
                .and_then(|v| v.as_str())
                == Some(rid);
            if refs_phys {
                matched_devices.insert(dk.clone());
            }
        }
    }
    if asset_opt.is_some() || phys_robot_id.is_some() {
        for dev in s.resources.devices.values() {
            if matched_devices.contains(&dev.meta.reference.key()) {
                blockers.push((
                    if zh {
                        format!("[设备配置] {} ({})", dev.meta.name, dev.meta.reference.key())
                    } else {
                        format!("[Device] {} ({})", dev.meta.name, dev.meta.reference.key())
                    },
                    RmBlockerJump::Device(dev.meta.reference.clone()),
                ));
            }
        }
    }
    let mut matched_scenes = std::collections::BTreeSet::new();
    for scene in s.resources.scenes.values() {
        if matched_devices.contains(&scene.principal_device.key()) {
            matched_scenes.insert(scene.meta.reference.key());
            blockers.push((
                if zh {
                    format!("[场景] {} ({})", scene.meta.name, scene.meta.reference.key())
                } else {
                    format!("[Scene] {} ({})", scene.meta.name, scene.meta.reference.key())
                },
                RmBlockerJump::Plugin("robotics_scene_lab"),
            ));
        }
    }
    for task in s.resources.tasks.values() {
        if matched_scenes.contains(&task.scene.key()) {
            blockers.push((
                if zh {
                    format!("[任务] {} ({})", task.meta.name, task.meta.reference.key())
                } else {
                    format!("[Task] {} ({})", task.meta.name, task.meta.reference.key())
                },
                RmBlockerJump::Plugin("robotics_training_lab"),
            ));
        }
    }
    for proj in s.resources.assembly_projects.values() {
        let hits = match &proj.robot {
            AssemblyRobotBinding::SimDevice { device } => matched_devices.contains(&device.key()),
            AssemblyRobotBinding::PhysicalFleet {
                robot_id,
                fallback_device,
            } => {
                phys_robot_id.is_some_and(|rid| rid == robot_id)
                    || matched_devices.contains(&fallback_device.key())
            }
        };
        if hits {
            blockers.push((
                if zh {
                    format!("[装配项目] {} ({})", proj.meta.name, proj.meta.reference.key())
                } else {
                    format!("[Assembly] {} ({})", proj.meta.name, proj.meta.reference.key())
                },
                RmBlockerJump::Plugin("robotics_assembly_lab"),
            ));
        }
    }
    blockers
}
fn localize_nano_detail(detail: &str, zh: bool) -> String {
    if !zh {
        return detail.to_string();
    }
    let t = detail.trim();
    if t == "Choose a USB serial port, or test with a simulated bus." {
        "选择 USB 串口连接实体底盘，或使用仿真总线测试 (OFFLINE_MOCK)".into()
    } else if t == "Enter an existing USB serial device under /dev/." {
        "请输入一个已存在的 /dev/ 下 USB 串口设备路径".into()
    } else if t == "Disconnect the current base first." {
        "请先断开当前底盘连接".into()
    } else if t == "Starting Dora base driver…" {
        "正在启动 Dora 底盘驱动…".into()
    } else if t == "Stopping wheels and disabling torque…" {
        "正在停止车轮并关闭舵机力矩…".into()
    } else if let Some(rest) = t.strip_prefix("Cannot start the Nano runtime:") {
        let rest = rest.replace("Check the runtime installation.", "").trim().to_string();
        if rest.is_empty() {
            "无法启动 Nano 运行时（请检查运行时安装）".into()
        } else if rest.contains("No such file or directory")
            || rest.contains("os error 2")
            || rest.contains("系统找不到指定的文件")
            || rest.contains("program not found")
            || rest.contains("entity not found")
        {
            "无法启动 Nano 运行时：未检测到本机可执行文件（请检查运行时安装）".into()
        } else {
            format!("无法启动 Nano 运行时：{rest}（请检查运行时安装）")
        }
    } else {
        detail.to_string()
    }
}
fn localize_wf_phase(phase: &str, zh: bool) -> &str {
    if !zh {
        return phase;
    }
    match phase.trim() {
        "idle" => "待机",
        "starting" => "启动中",
        "ready" => "就绪",
        "recording" => "录制中",
        "review" => "待审",
        "saved" => "已保存",
        "error" => "异常",
        other => other,
    }
}
pub(crate) fn localize_operate_status(status: &str, zh: bool) -> String {
    if !zh {
        return status.to_string();
    }
    let t = status.trim();
    match t {
        "Simulation setup · Start a scene, then open controls." => {
            "仿真已就绪 · 启动场景后即可打开实时控制".into()
        }
        "Simulation setup · Start a scene when ready." => {
            "仿真已就绪 · 准备好后可启动场景".into()
        }
        "Real robot setup · Choose a driver and configure its devices." => {
            "实机配置 · 请选择驱动并配置设备".into()
        }
        _ => dorobot_studio_core::i18n::text(Language::Chinese, t),
    }
}
fn attr<'a>(v: &'a serde_json::Value, key: &str) -> &'a str {
    v["attributes"][key].as_str().unwrap_or("")
}
fn children(v: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    v["children"].as_array().into_iter().flatten()
}
fn joint_summary(j: &serde_json::Value, language: Language) -> String {
    let kind = attr(j, "type");
    let parent = children(j)
        .find(|n| n["tag"] == "parent")
        .map(|n| attr(n, "link"))
        .unwrap_or("");
    let child = children(j)
        .find(|n| n["tag"] == "child")
        .map(|n| attr(n, "link"))
        .unwrap_or("");
    let range = if kind == "continuous" {
        if language == Language::Chinese {
            "连续旋转".into()
        } else {
            "continuous rotation".into()
        }
    } else if let Some(limit) = children(j).find(|n| n["tag"] == "limit") {
        format!(
            "{} .. {} {}",
            attr(limit, "lower"),
            attr(limit, "upper"),
            if kind == "prismatic" { "m" } else { "rad" }
        )
    } else {
        String::new()
    };
    format!("{} · {kind}\n{parent} → {child}\n{range}", attr(j, "name"))
}
fn control_summary(c: &serde_json::Value) -> String {
    let mut rows = vec![format!("{} · {}", attr(c, "name"), attr(c, "type"))];
    for part in children(c) {
        let interfaces = children(part)
            .filter(|n| {
                matches!(
                    n["tag"].as_str(),
                    Some("command_interface" | "state_interface")
                )
            })
            .map(|n| format!("{}:{}", n["tag"].as_str().unwrap_or(""), attr(n, "name")))
            .collect::<Vec<_>>();
        if !interfaces.is_empty() {
            rows.push(format!("{}: {}", attr(part, "name"), interfaces.join(", ")));
        }
    }
    rows.join("\n")
}
fn localize_teleop_status_en(raw: &str) -> String {
    if raw.starts_with("未启动") {
        return "Stopped (test-only · no tasks / no dataset writes)".into();
    }
    if raw.starts_with("测试已停止") {
        return "Test stopped (standby · 0 Hz · no tasks / no dataset writes)".into();
    }
    if raw.starts_with("⏸ 已急停") {
        return "⏸ E-STOP halted: motion cut, pose & frame data preserved (leave freely or click Resume)".into();
    }
    if raw.starts_with("已解除急停") {
        return "E-STOP cleared: recalibrate before holding Grip to resume".into();
    }
    if raw.starts_with("仿真遥操测试已启动") {
        return "Simulation teleop test started (calibrate first · test-only, no tasks / no dataset writes)".into();
    }
    if raw.starts_with("实体机串口遥操测试已启动") {
        return "Physical USB serial teleop test started (test-only, no tasks / no dataset writes)".into();
    }
    if raw.starts_with("实体机测试已启动") {
        return "Physical teleop test started (port reachable · calibrate and hold Grip; no tasks / no dataset writes)".into();
    }
    if raw.starts_with("WAIT_DEVICE · 未检测到从臂串口") {
        return "WAIT_DEVICE · Follower USB serial port not found (connect arm before starting physical teleop)".into();
    }
    if raw.starts_with("WAIT_DEVICE：实体机链路未就绪") {
        return "WAIT_DEVICE: physical link not ready (preview pairing & safety gates only; no real commands sent)".into();
    }
    if raw.starts_with("R1 硬件安全门禁") {
        return "R1 safety gate: confirm physical MAC address before real teleop test.".into();
    }
    if raw.starts_with("已完成头显/手柄标定") {
        return "Headset/controller calibrated; 10cm anti-jump baseline locked.".into();
    }
    if raw.starts_with("未标定") {
        return "Uncalibrated: run headset/controller calibration first (pose frozen).".into();
    }
    if raw.starts_with("松手即停") {
        return "Release-to-stop: hold Grip enable to move (pose frozen).".into();
    }
    if raw.starts_with("10cm 防跳变阻断") {
        return "10cm anti-jump blocked: jump > 10.0cm (return to baseline or recalibrate).".into();
    }
    if raw.starts_with("已轮换 6 位配对 PIN") {
        return raw.replace("已轮换 6 位配对 PIN：", "Rotated 6-digit pairing PIN: ");
    }
    if raw.starts_with("WebXR 服务启动失败") {
        return raw.replace("WebXR 服务启动失败：", "WebXR server start failed: ");
    }
    if raw.starts_with("遥操跟手中") {
        return "Teleop tracking active (test-only · no dataset writes)".into();
    }
    if raw.starts_with("关节映射错误") {
        return raw.replace("关节映射错误：", "Joint mapping error: ");
    }
    raw.to_string()
}
fn diagnostic(message: &str, language: Language) -> String {
    if let Some((en, zh)) = message.split_once(" / ") {
        if language == Language::Chinese {
            zh.into()
        } else {
            en.into()
        }
    } else {
        message.into()
    }
}
impl PluginPanel for RobotManagerPanel {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }
    fn reapply_source(&self, vm: &mut ScriptVm) -> Option<ScriptValue> {
        Some(Self::template(vm))
    }
    fn wants_periodic_sync(&self) -> bool {
        true
    }
    fn wants_frame(&self) -> bool {
        self.hw_loader.loading()
            || self.mirror_loader.loading()
            || (self.physical.tab == crate::physical_tab::RobotManagerTab::HwTools
                && (self.physical.hw_group == crate::physical_tab::HwToolsGroup::LiveMirror
                    || self.hw_nano_active))
    }
    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        if dorobot_studio_core::real_teleop::take_open_robot_hw_calibration_tab_request() {
            self.physical.tab = crate::physical_tab::RobotManagerTab::HwTools;
            self.physical.hw_group = crate::physical_tab::HwToolsGroup::Calibration;
        }
        for cmd in dorobot_robotics_ui::take_sidebar_sub_nav_commands_for("robot_manager") {
            match cmd {
                dorobot_robotics_ui::SidebarSubNavCommand::RobotTab(idx) => {
                    let target = match idx {
                        0 => crate::physical_tab::RobotManagerTab::UnifiedList,
                        1 => crate::physical_tab::RobotManagerTab::Models,
                        2 => crate::physical_tab::RobotManagerTab::Physical,
                        3 => crate::physical_tab::RobotManagerTab::TeleopTest,
                        _ => crate::physical_tab::RobotManagerTab::HwTools,
                    };
                    if self.physical.tab != target
                        && !self.request_leave(cx, context.backend, RmPendingLeave::Tab(target))
                    {
                        self.apply_pending_leave(cx, context.backend.robotics(), RmPendingLeave::Tab(target));
                    }
                }
                dorobot_robotics_ui::SidebarSubNavCommand::OpenRobotWizard => {
                    // Sonnet P2-7: do not wipe half-filled wizard form if already open.
                    if !self.root.modal(cx, ids!(rm_wizard_modal)).is_open()
                        && !self.request_leave(cx, context.backend, RmPendingLeave::RegisterNew)
                    {
                        self.physical.cancel_edit();
                        self.clear_onboarding_form(cx);
                        self.open_wizard_step1(cx);
                    }
                }
                _ => {}
            }
        }
        let wizard_open = self.root.modal(cx, ids!(rm_wizard_modal)).is_open();
        let (sub_idx, leaf_zh, leaf_en) = if wizard_open {
            (1, "登记实体机器人", "Onboard Device")
        } else {
            match self.physical.tab {
                crate::physical_tab::RobotManagerTab::UnifiedList => (0, "机器人列表", "All Robots"),
                crate::physical_tab::RobotManagerTab::Models => (0, "本体模型库", "Sim Library"),
                crate::physical_tab::RobotManagerTab::Physical => (0, "实体机器人", "Physical Fleet"),
                crate::physical_tab::RobotManagerTab::HwTools => (2, "硬件标定与镜像", "Calibrate & Mirror"),
                crate::physical_tab::RobotManagerTab::TeleopTest => (3, "遥操测试", "Teleop Test"),
            }
        };
        let active_item_label = match self.physical.tab {
            crate::physical_tab::RobotManagerTab::Physical => self
                .physical
                .selected_robot_id
                .as_ref()
                .and_then(|id| self.physical.registry.robots.iter().find(|r| &r.robot_id == id))
                .map(|r| r.display_name.clone()),
            _ => None,
        };
        dorobot_robotics_ui::publish_host_sub_nav(dorobot_robotics_ui::HostSubNavSnapshot {
            plugin_id: "robot_manager",
            leaf_zh: leaf_zh.into(),
            leaf_en: leaf_en.into(),
            active_sub_idx: sub_idx,
            active_item_label,
        });
        let he = dorobot_studio_core::whole_body::host_estop_epoch();
        if he > self.last_host_estop_epoch {
            self.last_host_estop_epoch = he;
            self.rearm_feedback = None;
            if dorobot_studio_core::whole_body::is_host_estop_latched() {
                self.teleop.trigger_estop();
                self.teleop_sim_grip_held = false;
                self.sync_teleop_tab(cx);
            }
        }
        let hc = dorobot_studio_core::whole_body::host_estop_clear_epoch();
        if hc > self.last_host_estop_clear_epoch {
            self.last_host_estop_clear_epoch = hc;
            if !dorobot_studio_core::whole_body::is_host_estop_latched() {
                self.rearm_feedback = None;
                self.teleop.clear_estop();
                self.teleop_sim_grip_held = false;
                self.sync_teleop_tab(cx);
            }
        }
        self.poll_rearm_feedback(cx);
        let Some(s) = context.backend.robotics() else {
            return;
        };
        if self.language != context.language || self.last_revision == u64::MAX {
            self.remember();
            self.language = context.language;
            self.localize(cx);
            self.build(cx, s);
            self.preview_key.clear();
        }
        self.root
            .widget(cx, ids!(rm_configure_mode))
            .set_visible(cx, false);
        if self.last_revision != s.revision {
            self.last_revision = s.revision;
            if let Some(r) = self
                .pending_configuration
                .as_ref()
                .filter(|r| s.resources.devices.contains_key(&r.key()))
                .cloned()
            {
                self.remember();
                self.selected_device = Some(r);
                self.pending_configuration = None;
                self.mode = Mode::Browse;
                self.build(cx, s);
            }
            if let Some(import) = &s.robot_import {
                let key = format!(
                    "{}:{}:{}",
                    import.generation,
                    import.reference.key(),
                    import.phase
                );
                if key != self.last_import
                    && (self.mode != Mode::Import || import.reference.id == self.import_id)
                {
                    self.last_import = key;
                    let (phase, is_error) = match import.phase.as_str() {
                        "validating" => (self.tr("正在校验", "Validating"), false),
                        "completed" => (self.tr("导入完成", "Import complete"), false),
                        _ => (self.tr("导入失败", "Import failed"), true),
                    };
                    let text = format!("{phase}: {}", diagnostic(&import.message, self.language));
                    if is_error {
                        self.notice_error(cx, &text);
                    } else {
                        self.notice(cx, &text);
                    }
                    if import.phase == "completed" {
                        self.select_asset(cx, s, import.reference.clone());
                    }
                }
            }
            self.refresh_preview(cx, s);
        }
        let previous = self.list_signature.clone();
        self.lists(cx, s);
        if previous != self.list_signature && self.mode == Mode::Browse {
            self.remember();
            self.build(cx, s);
        }
        if let Some(result) = self
            .loader
            .take_ready()
            .filter(|_| self.mode != Mode::Import)
        {
            let text = match result {
                Ok(robot) => {
                    if self.adopt_preview(cx, robot) {
                        self.tr(
                            "真实模型已加载；拖动旋转、滚轮缩放。",
                            "Geometry loaded; drag to orbit, scroll to zoom.",
                        )
                        .to_string()
                    } else {
                        self.tr("预览控件不可用。", "Preview widget unavailable.")
                            .into()
                    }
                }
                Err(e) => format!(
                    "{}: {}",
                    self.tr("预览失败", "Preview failed"),
                    diagnostic(&e, self.language)
                ),
            };
            self.root
                .label(cx, ids!(rm_preview_state))
                .set_text(cx, &text);
            if !self.preview_loaded {
                self.hide_preview(cx, text);
            }
        }
        if let Some(sim_result) = self.sim_runner.take_ready() {
            match sim_result {
                Ok(outcome) => {
                    let msg = if outcome.passed {
                        format!(
                            "{}: {} ({}, {} steps, {} 3D同步帧)",
                            self.tr("F-06.1 物理仿真闭环通过", "F-06.1 Physics Sim PASS"),
                            outcome.robot_name,
                            outcome.engine,
                            outcome.steps,
                            outcome.frames.len(),
                        )
                    } else {
                        format!(
                            "{}: {}",
                            self.tr("F-06.1 物理仿真未达标", "F-06.1 Physics Sim FAIL"),
                            outcome.robot_name
                        )
                    };
                    self.sim_outcome = Some(outcome);
                    self.sim_playing = true;
                    self.sim_play_started = Some(Instant::now());
                    self.sim_frame_idx = 0;
                    self.build(cx, s);
                    if let Some(asset) = self
                        .selected
                        .as_ref()
                        .and_then(|r| s.resources.robot_assets.get(&r.key()))
                    {
                        self.update_capabilities_label(cx, asset);
                    }
                    self.apply_sim_frame(cx, 0);
                    self.notice(cx, &msg);
                }
                Err(e) => {
                    self.build(cx, s);
                    self.notice_error(cx, &diagnostic(&e, self.language));
                }
            }
        }
        {
            let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
            let spin_angle = if let Some(started) = self.refresh_spin_started {
                let t = (started.elapsed().as_secs_f64() / 0.55).clamp(0.0, 1.0);
                let eased = 1.0 - (1.0 - t).powi(3);
                if t >= 1.0 {
                    self.refresh_spin_started = None;
                    0.0_f32
                } else {
                    (eased * std::f64::consts::TAU) as f32
                }
            } else {
                0.0_f32
            };
            let refresh_w = self.root.widget(cx, ids!(rm_refresh));
            if let Some(mut btn) = refresh_w.borrow_mut::<Button>() {
                let mut changed = false;
                if btn.draw_icon.svg_doc.is_none() {
                    btn.draw_icon
                        .load_from_str(dorobot_robotics_ui::web_kit::ICON_ROTATE_CW);
                    changed = true;
                }
                let want_color = dorobot_robotics_ui::web_kit::hex_vec4f(if light {
                    0x1A202C
                } else {
                    0xEEF2F7
                });
                if btn.draw_icon.color != want_color {
                    btn.draw_icon.color = want_color;
                    changed = true;
                }
                if (btn.draw_icon.rotation - spin_angle).abs() > 1e-4 {
                    btn.draw_icon.rotation = spin_angle;
                    changed = true;
                }
                if changed {
                    btn.draw_icon.redraw(cx);
                    btn.redraw(cx);
                }
            };
        }
        if self.sim_playing && self.preview_loaded {
            if let (Some(started), Some(total)) = (
                self.sim_play_started,
                self.sim_outcome.as_ref().map(|o| o.frames.len()),
            ) {
                let target_idx = (started.elapsed().as_secs_f64() * 12.0) as usize;
                let clamped = target_idx.min(total.saturating_sub(1));
                if clamped != self.sim_frame_idx || target_idx == 0 {
                    self.sim_frame_idx = clamped;
                    self.apply_sim_frame(cx, clamped);
                }
                if target_idx >= total {
                    self.sim_playing = false;
                }
            }
        }
        if let Some(dialog) = &self.dialog {
            if let Ok((target, path)) = dialog.try_recv() {
                if let Some(path) = path {
                    let text = path.to_string_lossy().to_string();
                    self.drafts.insert(target, text.clone());
                    if let Some(w) = self.fields.get(target) {
                        w.as_text_input().set_text(cx, &text);
                    }
                }
                self.dialog = None;
            }
        }
        if !self.thumbnails_loaded {
            let _ = self
                .root
                .image(cx, ids!(rm_hero_img_g1))
                .load_jpg_from_data(cx, THUMB_G1);
            let _ = self
                .root
                .image(cx, ids!(rm_hero_img_nano))
                .load_jpg_from_data(cx, THUMB_NANO);
            let _ = self
                .root
                .image(cx, ids!(rm_hero_img_so101))
                .load_jpg_from_data(cx, THUMB_SO101);
            self.thumbnails_loaded = true;
        }
        if self.physical.tab == crate::physical_tab::RobotManagerTab::UnifiedList {
            self.root.widget(cx, ids!(rm_list_page)).set_visible(cx, true);
            self.root.widget(cx, ids!(rm_models_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_physical_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_teleop_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_hw_page)).set_visible(cx, false);
            self.rebuild_unified_robot_cards(cx, s);
        } else if self.physical.tab == crate::physical_tab::RobotManagerTab::Physical
            || self.physical.tab == crate::physical_tab::RobotManagerTab::TeleopTest
        {
            self.sync_physical_tab(cx);
        } else if self.physical.tab == crate::physical_tab::RobotManagerTab::HwTools {
            self.root.widget(cx, ids!(rm_list_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_models_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_physical_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_teleop_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_hw_page)).set_visible(cx, true);
            self.sync_hw_tools_tab(cx, context);
        } else {
            self.root.widget(cx, ids!(rm_list_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_models_page)).set_visible(cx, true);
            self.root.widget(cx, ids!(rm_physical_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_teleop_page)).set_visible(cx, false);
            self.root.widget(cx, ids!(rm_hw_page)).set_visible(cx, false);
        }
        let previous_theme = self.theme;
        style::theme_with_toast(cx, &self.root, &mut self.theme, self.toast_is_error);
        self.sync_primary_tab_chrome(cx);
        if self.theme != previous_theme {
            self.fleet_cards_sig.clear();
            self.discovered_cards_sig.clear();
            self.unified_list_sig.clear();
            self.rm_kpi_strip_sig.clear();
            self.phys_kpi_strip_sig.clear();
            self.list_insp_sig.clear();
            self.phys_insp_sig.clear();
            if self.physical.tab == crate::physical_tab::RobotManagerTab::UnifiedList {
                self.rebuild_unified_robot_cards(cx, s);
            } else if self.physical.tab == crate::physical_tab::RobotManagerTab::Physical {
                self.rebuild_discovered_cards(cx);
                self.rebuild_phys_kpi_strips(cx);
                self.rebuild_fleet_cards(cx);
                self.rebuild_phys_inspector(cx);
            }
            for vp_path in [
                ids!(rm_viewport) as &[LiveId],
                ids!(rm_hw_viewport),
                ids!(rm_mirror_viewport),
            ] {
                let mut viewport = self.root.widget(cx, vp_path);
                if dorobot_studio_core::ui::frame::light_mode() > 0.5 {
                    script_apply_eval!(cx,viewport,{sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B});
                } else {
                    script_apply_eval!(cx,viewport,{sky_horizon:#x252A32 sky_zenith:#x1D2229 ground_color:#x343B45 ground2_color:#x2D333D grid_color:#x596574});
                }
            }
        }
        self.root
            .widget(cx, ids!(rm_viewport))
            .set_visible(cx, self.preview_loaded);
        self.root
            .widget(cx, ids!(rm_stage_dock))
            .set_visible(cx, self.preview_loaded);
        self.root
            .widget(cx, ids!(rm_empty))
            .set_visible(cx, !self.preview_loaded);
        let show_robot_controls = self.mode != Mode::Import && self.selected.is_some();
        self.root
            .widget(cx, ids!(rm_config_box))
            .set_visible(cx, false);
        self.root
            .widget(cx, ids!(rm_cfg_header))
            .set_visible(cx, show_robot_controls);
        self.root
            .widget(cx, ids!(rm_cfg_body))
            .set_visible(cx, show_robot_controls && self.config_section_expanded);
        self.root
            .widget(cx, ids!(rm_detail_header))
            .set_visible(cx, show_robot_controls);
        self.root
            .widget(cx, ids!(rm_detail_body))
            .set_visible(cx, show_robot_controls && self.detail_section_expanded);
        let cfg_label = if self.config_section_expanded {
            self.tr("▾ 基座与场景配置", "▾ Base & scene config")
        } else {
            self.tr("▸ 基座与场景配置", "▸ Base & scene config")
        };
        if self.root.button(cx, ids!(rm_cfg_toggle)).text() != cfg_label {
            self.root.button(cx, ids!(rm_cfg_toggle)).set_text(cx, cfg_label);
            self.root.label(cx, ids!(rm_cfg_ghost)).set_text(cx, cfg_label);
        }
        let detail_label = if self.detail_section_expanded {
            self.tr("▾ 模型详情与版本管理", "▾ Model details & versions")
        } else {
            self.tr("▸ 模型详情与版本管理", "▸ Model details & versions")
        };
        if self.root.button(cx, ids!(rm_detail_section_toggle)).text() != detail_label {
            self.root
                .button(cx, ids!(rm_detail_section_toggle))
                .set_text(cx, detail_label);
        }
        self.root
            .button(cx, ids!(rm_fit))
            .set_enabled(cx, self.preview_loaded);
        self.sync_header_estop(cx, context.backend);
        if self.toast.is_some_and(|t| t > Instant::now()) {
            if !self.toast_shown {
                let rect = self.root.area().clipped_rect(cx);
                if rect.size.x > 0. && rect.size.y > 0. {
                    self.root.tooltip(cx, ids!(rm_toast)).show_anchored(
                        cx,
                        tooltip::TooltipAnchor {
                            rect: Rect {
                                pos: dvec2(
                                    (rect.pos.x + rect.size.x - 180.0).max(rect.pos.x + 16.0),
                                    rect.pos.y + 12.0,
                                ),
                                size: dvec2(1., 1.),
                            },
                            side: tooltip::TooltipPosition::Bottom,
                            gap: 0.,
                            natural_width: Some(340.),
                        },
                    );
                    self.toast_shown = true;
                }
            }
        } else if self.toast.is_some() || self.toast_shown {
            self.root.tooltip(cx, ids!(rm_toast)).hide(cx);
            self.toast = None;
            self.toast_shown = false;
        }
    }
    fn handle_actions(&mut self, cx: &mut Cx, a: &Actions, backend: &mut dyn Backend) -> bool {
        if self.clicked(cx, ids!(rm_wizard_close), a) {
            self.physical.cancel_edit();
            self.close_wizard_modal(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_wizard_back_step1), a) {
            self.wizard_step = 1;
            self.sync_wizard_modal(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_wiz_preset_g1), a) {
            self.select_wizard_preset(cx, crate::physical_tab::OnboardingRobotPreset::UnitreeG1);
            return true;
        }
        if self.clicked(cx, ids!(rm_wiz_preset_so101), a) {
            self.select_wizard_preset(cx, crate::physical_tab::OnboardingRobotPreset::So101Arm);
            return true;
        }
        if self.clicked(cx, ids!(rm_wiz_preset_so100), a) {
            self.select_wizard_preset(cx, crate::physical_tab::OnboardingRobotPreset::So100Arm);
            return true;
        }
        if self.clicked(cx, ids!(rm_wiz_preset_nano), a) {
            self.select_wizard_preset(cx, crate::physical_tab::OnboardingRobotPreset::AdoraNano);
            return true;
        }
        if self.clicked(cx, ids!(rm_wiz_preset_custom), a) {
            self.select_wizard_preset(cx, crate::physical_tab::OnboardingRobotPreset::Custom);
            return true;
        }
        if self.clicked(cx, ids!(rm_phys_btn_register), a) {
            self.physical.cancel_edit();
            self.clear_onboarding_form(cx);
            self.open_wizard_step1(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_wizard_scout_btn), a) {
            let ep = self.root.text_input(cx, ids!(rm_onboard_endpoint_b)).text();
            self.physical.start_zenoh_scout(ep);
            self.sync_physical_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_phys_scan_ports_btn), a) {
            let ports = crate::physical_tab::scan_serial_ports_readonly();
            self.scanned_serial_ports = ports.clone();
            let pick = self.root.drop_down(cx, ids!(rm_phys_ports_pick));
            if ports.is_empty() {
                pick.set_labels(cx, vec![self.tr("未检测到 USB 串口 (WAIT_DEVICE)", "No USB ports found (WAIT_DEVICE)").to_string()]);
                self.root.label(cx, ids!(rm_wizard_error_lbl)).set_text(
                    cx,
                    self.tr("未检测到 USB 串口，请确认数据线已插好（仍可先填写占位路径保存）。", "No USB serial port found. Check cable (or enter port manually)."),
                );
            } else {
                pick.set_labels(cx, ports.clone());
                pick.set_selected_item(cx, 0);
                self.root.text_input(cx, ids!(rm_phys_follower_port)).set_text(cx, &ports[0]);
                if ports.len() >= 2 && self.root.text_input(cx, ids!(rm_phys_leader_port)).text().trim().is_empty() {
                    self.root.text_input(cx, ids!(rm_phys_leader_port)).set_text(cx, &ports[1]);
                }
                self.root.label(cx, ids!(rm_wizard_error_lbl)).set_text(cx, "");
                self.sync_onboarding_hints(cx);
            }
            return true;
        }
        if self.root.drop_down(cx, ids!(rm_phys_ports_pick)).selected(a).is_some() {
            let idx = self.root.drop_down(cx, ids!(rm_phys_ports_pick)).selected_item();
            if let Some(p) = self.scanned_serial_ports.get(idx).cloned() {
                self.root.text_input(cx, ids!(rm_phys_follower_port)).set_text(cx, &p);
                self.sync_onboarding_hints(cx);
            }
            return true;
        }
        if self.root.modal(cx, ids!(rm_wizard_modal)).dismissed(a) {
            self.wizard_open = false;
            self.wizard_step = 1;
            return true;
        }
        if self
            .phys_insp_close_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(a))
        {
            self.physical.selected_robot_id = None;
            self.fleet_cards_sig.clear();
            self.rebuild_fleet_cards(cx);
            self.rebuild_phys_inspector(cx);
            self.root.redraw(cx);
            return true;
        }
        if self
            .list_insp_close_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(a))
        {
            self.selected_list_item = None;
            self.unified_list_sig.clear();
            self.list_insp_sig.clear();
            if let Some(snap) = backend.robotics() {
                self.rebuild_unified_robot_cards(cx, snap);
            }
            return true;
        }
        if let Some(item) = self
            .unified_inspect_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, it)| it.clone())
        {
            self.selected_list_item = Some(item);
            self.unified_list_sig.clear();
            self.list_insp_sig.clear();
            if let Some(snap) = backend.robotics() {
                self.rebuild_unified_robot_cards(cx, snap);
            }
            return true;
        }
        if let Some(rid) = self
            .fleet_select_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            self.physical.selected_robot_id = Some(rid);
            self.fleet_cards_sig.clear();
            self.phys_insp_sig.clear();
            self.rebuild_fleet_cards(cx);
            self.rebuild_phys_inspector(cx);
            self.root.redraw(cx);
            return true;
        }
        if self.root.button(cx, ids!(rm_header_estop_btn)).pressed(a)
            || self.root.button(cx, ids!(rm_header_estop_btn)).clicked(a)
            || self.root.button(cx, ids!(rm_teleop_estop_btn)).pressed(a)
            || self.root.button(cx, ids!(rm_teleop_estop_btn)).clicked(a)
        {
            self.trigger_estop_one_shot(cx, backend);
            return true;
        }
        if self.clicked(cx, ids!(rm_header_rearm_btn), a)
            || self.clicked(cx, ids!(rm_teleop_rearm_btn), a)
        {
            if dorobot_studio_core::whole_body::is_host_estop_latched() {
                match dorobot_robotics_ui::request_tracked_host_rearm(
                    self.last_host_estop_epoch,
                ) {
                    Ok(None) => {
                        self.rearm_feedback = None;
                        self.last_host_estop_clear_epoch =
                            dorobot_studio_core::whole_body::host_estop_clear_epoch();
                    }
                    Ok(Some(ticket)) => {
                        let msg = self
                            .tr(
                                "已向后端请求复位确认，等待确认后解除全局急停…",
                                "Rearm requested; waiting for backend confirmation before clearing host E-STOP…",
                            )
                            .to_string();
                        self.rearm_feedback = Some(RearmFeedback::Waiting {
                            epoch: self.last_host_estop_epoch,
                            source: RearmWaitSource::Ticket(ticket),
                            since: Instant::now(),
                            timed_out: false,
                        });
                        self.notice(cx, &msg);
                    }
                    Err(err) => {
                        self.rearm_feedback = Some(RearmFeedback::Message {
                            epoch: self.last_host_estop_epoch,
                            text: err.clone(),
                        });
                        self.notice_error(cx, &err);
                    }
                }
            }
            if !dorobot_studio_core::whole_body::is_host_estop_latched() {
                self.rearm_feedback = None;
                self.teleop.clear_estop();
                self.teleop_sim_grip_held = false;
            }
            self.sync_teleop_tab(cx);
            self.sync_header_estop(cx, backend);
            return true;
        }
        if self.root.modal(cx, ids!(rm_confirm)).dismissed(a) {
            self.pending = None;
            self.pending_leave = None;
            self.pending_physical_delete = None;
            self.reset_confirm_modal(cx);
        }
        if self.root.modal(cx, ids!(rm_confirm)).is_open() {
            if let Some(target_jump) = self
                .rm_ref_blocked_btns
                .iter()
                .find(|(b, _)| b.as_button().clicked(a))
                .map(|(_, nav)| nav.clone())
            {
                self.reset_confirm_modal(cx);
                self.root.modal(cx, ids!(rm_confirm)).close(cx);
                match target_jump {
                    RmBlockerJump::Plugin(plugin_id) => {
                        if plugin_id != "robot_manager"
                            && !self.request_leave(
                                cx,
                                backend,
                                RmPendingLeave::Navigate(plugin_id, None),
                            )
                        {
                            self.navigation = Some(plugin_id.into());
                        }
                    }
                    RmBlockerJump::Device(dev_ref) => {
                        if !self.request_leave(
                            cx,
                            backend,
                            RmPendingLeave::Tab(crate::physical_tab::RobotManagerTab::Models),
                        ) {
                            self.physical.tab = crate::physical_tab::RobotManagerTab::Models;
                            self.selected = None;
                            self.selected_device = Some(dev_ref);
                            self.sync_physical_tab(cx);
                            if let Some(snap) = backend.robotics().cloned() {
                                self.lists(cx, &snap);
                                self.build(cx, &snap);
                                self.refresh_preview(cx, &snap);
                            }
                        }
                    }
                }
                return true;
            }
            if self.clicked(cx, ids!(rm_cancel), a) {
                self.pending = None;
                self.pending_leave = None;
                self.pending_physical_delete = None;
                self.reset_confirm_modal(cx);
                self.root.modal(cx, ids!(rm_confirm)).close(cx);
            }
            if self.clicked(cx, ids!(rm_accept), a) {
                self.root.modal(cx, ids!(rm_confirm)).close(cx);
                self.reset_confirm_modal(cx);
                if let Some(target) = self.pending_leave.take() {
                    self.stop_active_control_ordered(cx, backend);
                    let snap = backend.robotics().cloned();
                    self.apply_pending_leave(cx, snap.as_ref(), target);
                    self.sync_header_estop(cx, backend);
                } else if let Some(rid) = self.pending_physical_delete.take() {
                    let Some(snap) = backend.robotics() else {
                        let msg = self
                            .tr(
                                "无法获取最新引用快照，已取消删除以防误删。",
                                "Cannot verify downstream references (robotics snapshot unavailable); deletion cancelled.",
                            )
                            .to_string();
                        self.notice_error(cx, &msg);
                        return true;
                    };
                    let zh = self.language == Language::Chinese;
                    let blockers = collect_robot_downstream_refs(snap, None, Some(&rid), zh);
                    if !blockers.is_empty() {
                        self.open_ref_blocked_modal(cx, &rid, blockers);
                        return true;
                    }
                    let was_editing =
                        self.physical.editing_robot_id.as_deref() == Some(rid.as_str());
                    if let Err(err) = self.physical.delete_robot(&rid) {
                        self.physical.status_text = err;
                    } else {
                        if was_editing {
                            self.clear_onboarding_form(cx);
                        }
                        if matches!(
                            &self.selected_list_item,
                            Some(RmSelectedListItem::Physical(id)) if id == &rid
                        ) {
                            self.selected_list_item = None;
                        }
                    }
                    self.unified_list_sig.clear();
                    self.list_insp_sig.clear();
                    self.fleet_cards_sig.clear();
                    if self.physical.tab == crate::physical_tab::RobotManagerTab::UnifiedList {
                        if let Some(snap) = backend.robotics() {
                            self.rebuild_unified_robot_cards(cx, snap);
                        }
                    } else {
                        self.sync_physical_tab(cx);
                    }
                } else if let Some(intent) = self.pending.take() {
                    if let RoboticsIntent::ConfigureRobot(r) = &intent {
                        self.pending_configuration = Some(r.meta.reference.clone());
                    }
                    backend.dispatch(Intent::Robotics(intent));
                    let text = self
                        .tr("已提交后台服务。", "Submitted to background service.")
                        .to_string();
                    self.notice(cx, &text);
                }
            }
            return true;
        }
        let Some(s) = backend.robotics().cloned() else {
            return false;
        };
        if self.clicked(cx, ids!(rm_back_to_list), a) || self.clicked(cx, ids!(rm_tab_list), a) {
            if self.physical.tab != crate::physical_tab::RobotManagerTab::UnifiedList
                && self.request_leave(
                    cx,
                    backend,
                    RmPendingLeave::Tab(crate::physical_tab::RobotManagerTab::UnifiedList),
                )
            {
                return true;
            }
            self.apply_pending_leave(
                cx,
                Some(&s),
                RmPendingLeave::Tab(crate::physical_tab::RobotManagerTab::UnifiedList),
            );
            return true;
        }
        if self.clicked(cx, ids!(rm_list_filter_all), a) {
            self.physical.list_filter = crate::physical_tab::RobotListFilter::All;
            self.unified_list_sig.clear();
            self.rebuild_unified_robot_cards(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_list_filter_sim), a) {
            self.physical.list_filter = crate::physical_tab::RobotListFilter::SimOnly;
            self.unified_list_sig.clear();
            self.rebuild_unified_robot_cards(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_list_filter_template), a) {
            self.physical.list_filter = crate::physical_tab::RobotListFilter::PhysicalTemplates;
            self.unified_list_sig.clear();
            self.rebuild_unified_robot_cards(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_list_filter_physical), a) {
            self.physical.list_filter = crate::physical_tab::RobotListFilter::PhysicalOnly;
            self.unified_list_sig.clear();
            self.rebuild_unified_robot_cards(cx, &s);
            return true;
        }
        if self.root.text_input(cx, ids!(rm_list_search)).changed(a).is_some() {
            self.unified_list_sig.clear();
            self.rebuild_unified_robot_cards(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_list_btn_import), a) {
            if self.request_leave(cx, backend, RmPendingLeave::ImportNew) {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::ImportNew);
            return true;
        }
        if self.clicked(cx, ids!(rm_list_btn_register), a) {
            if self.request_leave(cx, backend, RmPendingLeave::RegisterNew) {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::RegisterNew);
            return true;
        }
        if let Some(target_item) = self
            .list_insp_action_open
            .as_ref()
            .filter(|(b, _)| b.as_button().clicked(a))
            .map(|(_, it)| it.clone())
        {
            match target_item {
                RmSelectedListItem::SimAsset(rref) => {
                    self.physical.tab = crate::physical_tab::RobotManagerTab::Models;
                    self.select_asset(cx, &s, rref);
                    self.sync_physical_tab(cx);
                }
                RmSelectedListItem::DeviceTemplate(rref) => {
                    self.physical.tab = crate::physical_tab::RobotManagerTab::Models;
                    self.selected = None;
                    self.selected_device = Some(rref);
                    self.mode = Mode::Browse;
                    self.build(cx, &s);
                    self.refresh_preview(cx, &s);
                    self.sync_physical_tab(cx);
                }
                RmSelectedListItem::Physical(rid) => {
                    self.physical.tab = crate::physical_tab::RobotManagerTab::Physical;
                    self.physical.selected_robot_id = Some(rid);
                    self.phys_insp_sig.clear();
                    self.sync_physical_tab(cx);
                }
            }
            return true;
        }
        if let Some(phys_opt) = self
            .list_insp_action_teleop
            .as_ref()
            .filter(|(b, _)| b.as_button().clicked(a))
            .map(|(_, opt)| opt.clone())
        {
            self.physical.tab = crate::physical_tab::RobotManagerTab::TeleopTest;
            if let Some(rid) = phys_opt {
                self.physical.selected_robot_id = Some(rid);
                self.root
                    .drop_down(cx, ids!(rm_teleop_target_pick))
                    .set_selected_item(cx, 1);
            } else {
                self.root
                    .drop_down(cx, ids!(rm_teleop_target_pick))
                    .set_selected_item(cx, 0);
            }
            self.sync_physical_tab(cx);
            return true;
        }
        if let Some(rid) = self
            .list_insp_action_edit
            .as_ref()
            .filter(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            if let Some(rec) = self
                .physical
                .registry
                .robots
                .iter()
                .find(|r| r.robot_id == rid)
                .cloned()
            {
                self.load_record_into_form(cx, &rec);
                self.wizard_open = true;
                self.sync_physical_tab(cx);
            }
            return true;
        }
        if let Some(rid) = self
            .list_insp_action_probe
            .as_ref()
            .filter(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            self.physical.start_probe_robot(rid);
            self.list_insp_sig.clear();
            self.sync_physical_tab(cx);
            self.rebuild_list_inspector(cx, &s);
            return true;
        }
        if let Some(rid) = self
            .list_insp_action_default
            .as_ref()
            .filter(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            if let Err(err) = self.physical.set_default_robot(&rid) {
                self.physical.status_text = err;
            }
            self.unified_list_sig.clear();
            self.list_insp_sig.clear();
            self.rebuild_unified_robot_cards(cx, &s);
            return true;
        }
        if let Some(rid) = self
            .list_insp_action_delete
            .as_ref()
            .filter(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            let zh = self.language == Language::Chinese;
            let blockers = collect_robot_downstream_refs(&s, None, Some(&rid), zh);
            if !blockers.is_empty() {
                self.open_ref_blocked_modal(cx, &rid, blockers);
                return true;
            }
            self.open_physical_delete_confirm(cx, rid);
            return true;
        }
        if let Some(copy_val) = self
            .list_insp_action_copy_id
            .as_ref()
            .filter(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            cx.copy_to_clipboard(&copy_val);
            self.notice(
                cx,
                &format!("{} {copy_val}", self.tr("已复制 ID：", "Copied ID:")),
            );
            return true;
        }
        if let Some((target_ref, is_device)) = self
            .unified_sim_open_btns
            .iter()
            .find(|(b, _, _)| b.as_button().clicked(a))
            .map(|(_, r, is_dev)| (r.clone(), *is_dev))
        {
            self.physical.tab = crate::physical_tab::RobotManagerTab::Models;
            if is_device {
                self.selected = None;
                self.selected_device = Some(target_ref);
                self.mode = Mode::Browse;
                self.build(cx, &s);
                self.refresh_preview(cx, &s);
            } else {
                self.select_asset(cx, &s, target_ref);
            }
            self.sync_physical_tab(cx);
            return true;
        }
        if let Some(robot_id) = self
            .unified_phys_open_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            self.physical.tab = crate::physical_tab::RobotManagerTab::Physical;
            self.physical.selected_robot_id = Some(robot_id.clone());
            if let Some(rec) = self
                .physical
                .registry
                .robots
                .iter()
                .find(|r| r.robot_id == robot_id)
                .cloned()
            {
                self.load_record_into_form(cx, &rec);
            }
            self.sync_physical_tab(cx);
            return true;
        }
        if let Some(phys_opt) = self
            .unified_teleop_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, opt)| opt.clone())
        {
            self.physical.tab = crate::physical_tab::RobotManagerTab::TeleopTest;
            if let Some(rid) = phys_opt {
                self.physical.selected_robot_id = Some(rid);
                self.root
                    .drop_down(cx, ids!(rm_teleop_target_pick))
                    .set_selected_item(cx, 1);
            } else {
                self.root
                    .drop_down(cx, ids!(rm_teleop_target_pick))
                    .set_selected_item(cx, 0);
            }
            self.sync_physical_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_tab_models), a) {
            let tab = crate::physical_tab::RobotManagerTab::Models;
            if self.physical.tab != tab && self.request_leave(cx, backend, RmPendingLeave::Tab(tab))
            {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::Tab(tab));
            return true;
        }
        if self.clicked(cx, ids!(rm_tab_physical), a) {
            let tab = crate::physical_tab::RobotManagerTab::Physical;
            if self.physical.tab != tab && self.request_leave(cx, backend, RmPendingLeave::Tab(tab))
            {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::Tab(tab));
            return true;
        }
        if self.clicked(cx, ids!(rm_tab_teleop), a) {
            let tab = crate::physical_tab::RobotManagerTab::TeleopTest;
            if self.physical.tab != tab && self.request_leave(cx, backend, RmPendingLeave::Tab(tab))
            {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::Tab(tab));
            return true;
        }
        if self.clicked(cx, ids!(rm_tab_hw_tools), a) {
            let tab = crate::physical_tab::RobotManagerTab::HwTools;
            if self.physical.tab != tab && self.request_leave(cx, backend, RmPendingLeave::Tab(tab))
            {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::Tab(tab));
            return true;
        }
        if self.clicked(cx, ids!(rm_hw_grp_calib), a) {
            let grp = crate::physical_tab::HwToolsGroup::Calibration;
            if self.physical.hw_group != grp
                && self.request_leave(cx, backend, RmPendingLeave::HwGroup(grp))
            {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::HwGroup(grp));
            return true;
        }
        if self.clicked(cx, ids!(rm_hw_grp_nano), a) {
            let grp = crate::physical_tab::HwToolsGroup::NanoBase;
            if self.physical.hw_group != grp
                && self.request_leave(cx, backend, RmPendingLeave::HwGroup(grp))
            {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::HwGroup(grp));
            return true;
        }
        if self.clicked(cx, ids!(rm_hw_grp_mirror), a) {
            let grp = crate::physical_tab::HwToolsGroup::LiveMirror;
            if self.physical.hw_group != grp
                && self.request_leave(cx, backend, RmPendingLeave::HwGroup(grp))
            {
                return true;
            }
            self.apply_pending_leave(cx, Some(&s), RmPendingLeave::HwGroup(grp));
            return true;
        }
        if self.clicked(cx, ids!(rm_mirror_mode_3d), a) {
            self.physical.mirror_mode = crate::physical_tab::LiveMirrorViewMode::Mirror3D;
            self.sync_hw_tools_group_visibility(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_mirror_mode_operate), a) {
            self.physical.mirror_mode = crate::physical_tab::LiveMirrorViewMode::OperatePlay;
            self.sync_hw_tools_group_visibility(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_hw_calib_advance), a) {
            if self.hw_nano_active {
                backend.dispatch(Intent::SelectNanoBase(false));
            }
            backend.dispatch(Intent::WizardAdvance);
            if backend.hardware().robot_urdf.is_none() && backend.record().profile_label.is_empty() {
                self.root.label(cx, ids!(rm_hw_calib_status)).set_text(
                    cx,
                    self.tr(
                        "请先在下方填写并保存串口套件配置 (Rig)，再连接机械臂进行标定 (WAIT_DEVICE)",
                        "Save a serial rig profile below first, then connect the arm to calibrate (WAIT_DEVICE)",
                    ),
                );
            } else if let Some(st) = backend.status().filter(|s| !s.is_empty()) {
                self.root.label(cx, ids!(rm_hw_calib_status)).set_text(cx, st);
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_hw_calib_restart), a) {
            self.hw_calib_joint_deg = [0.0; 6];
            for sid in [
                ids!(rm_hw_joint_slider_0) as &[LiveId],
                ids!(rm_hw_joint_slider_1),
                ids!(rm_hw_joint_slider_2),
                ids!(rm_hw_joint_slider_3),
                ids!(rm_hw_joint_slider_4),
                ids!(rm_hw_joint_slider_5),
            ] {
                self.root.slider(cx, sid).set_value(cx, 0.0);
            }
            if self.hw_urdf_ready && backend.hardware().live_angles.is_empty() {
                let vp = self.root.robot_view(cx, ids!(rm_hw_viewport));
                if let Some(mut v) = vp.borrow_mut() {
                    v.set_joint_angles(cx, &[0.0; 6]);
                }
                vp.redraw(cx);
            }
            backend.dispatch(Intent::WizardRestartStep);
            return true;
        }
        let hw_live_urdf = backend.hardware().robot_urdf.is_some()
            && !backend.hardware().live_angles.is_empty();
        if !hw_live_urdf {
            let slider_ids = [
                ids!(rm_hw_joint_slider_0) as &[LiveId],
                ids!(rm_hw_joint_slider_1),
                ids!(rm_hw_joint_slider_2),
                ids!(rm_hw_joint_slider_3),
                ids!(rm_hw_joint_slider_4),
                ids!(rm_hw_joint_slider_5),
            ];
            let joint_lbl_ids = [
                ids!(rm_hw_joint_0) as &[LiveId],
                ids!(rm_hw_joint_1),
                ids!(rm_hw_joint_2),
                ids!(rm_hw_joint_3),
                ids!(rm_hw_joint_4),
                ids!(rm_hw_joint_5),
            ];
            let mut moved = false;
            for (i, sid) in slider_ids.iter().enumerate() {
                if let Some(deg) = self.root.slider(cx, sid).slided(a) {
                    self.hw_calib_joint_deg[i] = deg.clamp(-90.0, 90.0) as f32;
                    let txt = if self.language == Language::Chinese {
                        format!("joint_{i} · 预览角 {:.0}°（拖动滑块实时预览）", self.hw_calib_joint_deg[i])
                    } else {
                        format!("joint_{i} · Preview {:.0}°", self.hw_calib_joint_deg[i])
                    };
                    self.root.label(cx, joint_lbl_ids[i]).set_text(cx, &txt);
                    moved = true;
                }
            }
            if moved {
                if self.hw_urdf_ready {
                    let vp = self.root.robot_view(cx, ids!(rm_hw_viewport));
                    if let Some(mut v) = vp.borrow_mut() {
                        let rads: Vec<f32> = self
                            .hw_calib_joint_deg
                            .iter()
                            .map(|d| d.to_radians())
                            .collect();
                        v.set_joint_angles(cx, &rads);
                    }
                    vp.redraw(cx);
                }
                return true;
            }
        }
        if self.clicked(cx, ids!(rm_rig_save_btn), a) {
            let robot_type = self.root.text_input(cx, ids!(rm_rig_robot_type)).text();
            let follower = self.root.text_input(cx, ids!(rm_rig_follower)).text();
            let leader = self.root.text_input(cx, ids!(rm_rig_leader)).text();
            let cameras = self.root.text_input(cx, ids!(rm_rig_cameras)).text();
            let task = self.root.text_input(cx, ids!(rm_rig_task)).text();
            let destination = self.root.text_input(cx, ids!(rm_rig_dest)).text();
            let zh = self.language == Language::Chinese;
            let norm_type = match normalize_and_validate_rig_inputs(
                &robot_type,
                &follower,
                &leader,
                &cameras,
                &task,
                &destination,
                zh,
            ) {
                Ok(t) => t,
                Err(msg) => {
                    self.root.label(cx, ids!(rm_hw_calib_status)).set_text(cx, &msg);
                    return true;
                }
            };
            if self.hw_nano_active {
                backend.dispatch(Intent::SelectNanoBase(false));
            }
            backend.dispatch(Intent::CreateRig {
                robot_type: norm_type,
                follower,
                leader,
                cameras,
                task,
                destination,
            });
            let status_msg = backend.status().filter(|s| {
                !s.is_empty()
                    && [
                        "must",
                        "Enter",
                        "Describe",
                        "Use camera",
                        "Each camera",
                        "Add at least",
                        "Stop simulation",
                        "Finish the current session",
                        "current session",
                        "Cannot",
                        "Error",
                        "Failed",
                        "失败",
                        "错误",
                        "拒绝",
                    ]
                    .iter()
                    .any(|kw| s.contains(kw))
            });
            self.root.label(cx, ids!(rm_hw_calib_status)).set_text(
                cx,
                status_msg.unwrap_or_else(|| {
                    self.tr("已保存并应用串口套件配置 (Rig)", "Rig profile saved and applied")
                }),
            );
            return true;
        }
        if self.clicked(cx, ids!(rm_rig_load_btn), a) {
            let raw = self.root.text_input(cx, ids!(rm_rig_load_path)).text();
            let path = PathBuf::from(raw.trim());
            if raw.trim().is_empty() || !path.is_file() {
                self.root.label(cx, ids!(rm_hw_calib_status)).set_text(
                    cx,
                    self.tr(
                        "请输入有效的已有 Rig JSON 文件路径。",
                        "Enter an existing Rig JSON file path.",
                    ),
                );
            } else {
                if self.hw_nano_active {
                    backend.dispatch(Intent::SelectNanoBase(false));
                }
                backend.dispatch(Intent::ConfigureRig(path));
                backend.dispatch(Intent::NewRecordingSession);
                self.root.label(cx, ids!(rm_hw_calib_status)).set_text(
                    cx,
                    self.tr(
                        "已加载 Rig JSON 并准备采集会话。",
                        "Loaded Rig JSON and prepared recording session.",
                    ),
                );
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_nano_scan_btn), a) {
            let ports = crate::physical_tab::scan_serial_ports_readonly();
            if !ports.is_empty() {
                let current = self.root.text_input(cx, ids!(rm_nano_port_input)).text();
                let next_idx = ports
                    .iter()
                    .position(|p| p == current.trim())
                    .map_or(0, |i| (i + 1) % ports.len());
                let picked = &ports[next_idx];
                self.root
                    .text_input(cx, ids!(rm_nano_port_input))
                    .set_text(cx, picked);
                let prefix = self.tr("发现串口：", "Found ports: ");
                self.root.label(cx, ids!(rm_nano_status_lbl)).set_text(
                    cx,
                    &format!("{prefix}{} ({}/{})", ports.join(", "), next_idx + 1, ports.len()),
                );
            } else {
                self.root.label(cx, ids!(rm_nano_status_lbl)).set_text(
                    cx,
                    self.tr(
                        "未发现 USB 串口设备 (WAIT_DEVICE)",
                        "No USB serial ports detected (WAIT_DEVICE)",
                    ),
                );
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_nano_connect_btn), a) {
            let port = self
                .root
                .text_input(cx, ids!(rm_nano_port_input))
                .text()
                .trim()
                .to_string();
            backend.dispatch(Intent::SelectNanoBase(true));
            backend.dispatch(Intent::ConnectNanoBase { mock: false, port });
            return true;
        }
        if self.clicked(cx, ids!(rm_nano_bus_test_btn), a) {
            backend.dispatch(Intent::SelectNanoBase(true));
            backend.dispatch(Intent::ConnectNanoBase {
                mock: true,
                port: String::new(),
            });
            return true;
        }
        if self.clicked(cx, ids!(rm_nano_disconnect_btn), a) {
            backend.dispatch(Intent::DisconnectNanoBase);
            return true;
        }
        if self.clicked(cx, ids!(rm_mirror_next_src), a) {
            if let Some(state) = backend.telemetry() {
                if !state.sources.is_empty() {
                    let cur = state
                        .sources
                        .iter()
                        .position(|src| Some(&src.source) == state.selected.as_ref());
                    let next = cur.map_or(0, |i| (i + 1) % state.sources.len());
                    if let Some(src) = state.sources.get(next) {
                        backend.dispatch(Intent::SelectTelemetrySource(src.source.clone()));
                    }
                }
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_op_sim_start), a) {
            backend.dispatch(Intent::StartSimulation);
            return true;
        }
        if self.clicked(cx, ids!(rm_op_sim_stop), a) {
            backend.dispatch(Intent::StopSimulation);
            return true;
        }
        for (btn_id, action) in [
            (ids!(rm_op_sim_record) as &[LiveId], "record"),
            (ids!(rm_op_sim_stop_rec), "stop"),
            (ids!(rm_op_sim_save), "save"),
            (ids!(rm_op_sim_discard), "discard"),
        ] {
            if self.clicked(cx, btn_id, a) {
                let wf = backend.workflow();
                backend.dispatch(Intent::SimulationCapture {
                    action: action.into(),
                    task: wf.task,
                    destination: wf.destination,
                });
                return true;
            }
        }
        {
            use dorobot_studio_core::ui::flex_layout::FlexPanelsWidgetRefExt;
            use dorobot_studio_core::ui::play::PlayScreenWidgetRefExt;
            let op_root = self.root.widget(cx, ids!(rm_operate_play));
            let op_play = self.root.play_screen(cx, ids!(rm_operate_play));
            let op_grid = op_root.flex_panels(cx, ids!(upper.grid));
            if op_root.button(cx, ids!(view_mode_btn)).clicked(a) {
                op_play.toggle_room_view(cx, backend.playback());
                self.root.redraw(cx);
                return true;
            }
            if op_root.button(cx, ids!(panels_btn)).clicked(a) {
                let tools = op_root.widget(cx, ids!(panel_tools));
                tools.set_visible(cx, !tools.visible());
                self.root.redraw(cx);
                return true;
            }
            for (id, panel_idx) in [
                (ids!(robot_toggle) as &[LiveId], 0),
                (ids!(camera_a_toggle), 1),
                (ids!(camera_b_toggle), 2),
                (ids!(error_toggle), 3),
                (ids!(camera_c_toggle), 4),
            ] {
                if op_root.button(cx, id).clicked(a) {
                    op_grid.toggle_panel(cx, panel_idx);
                    return true;
                }
            }
            if op_root.button(cx, ids!(layout_reset)).clicked(a) {
                op_grid.reset(cx);
                return true;
            }
            if op_root.button(cx, ids!(layout_cycle)).clicked(a) {
                op_grid.cycle_layout(cx);
                return true;
            }
            if op_root.button(cx, ids!(speed_btn)).clicked(a) {
                let speed = backend.playback().speed;
                let next = if speed < 0.5 {
                    0.5
                } else if speed < 1.0 {
                    1.0
                } else if speed < 2.0 {
                    2.0
                } else {
                    0.25
                };
                backend.dispatch(Intent::SetSpeed(next));
                return true;
            }
            for (id, step) in [(ids!(signal_prev) as &[LiveId], -1), (ids!(signal_next), 1)] {
                if op_root.button(cx, id).clicked(a) {
                    op_play.shift_signals(cx, step);
                    return true;
                }
            }
            for (id, pane) in [
                (ids!(episodes_btn) as &[LiveId], "episodes"),
                (ids!(details_btn), "details"),
                (ids!(signals_btn), "signals"),
            ] {
                if op_root.button(cx, id).clicked(a) {
                    op_play.toggle_pane(cx, pane);
                    return true;
                }
            }
        }
        if self.clicked(cx, ids!(rm_op_live_connect), a) {
            let src = self
                .root
                .text_input(cx, ids!(rm_op_live_src))
                .text()
                .trim()
                .to_string();
            if !src.is_empty() {
                backend.dispatch(Intent::SetLiveSource(src.clone()));
                backend.dispatch(Intent::ConnectLive(PathBuf::from(src)));
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_op_live_disconnect), a) {
            backend.dispatch(Intent::DisconnectLive);
            return true;
        }
        if self.clicked(cx, ids!(rm_op_live_open_rec), a) {
            dorobot_studio_core::real_teleop::request_open_data_workspace();
            backend.dispatch(Intent::OpenLiveRecording);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_start_btn), a) {
            if dorobot_studio_core::whole_body::is_host_estop_latched()
                || self.teleop.state().estop_latched
            {
                let msg = self.tr(
                    "已急停锁存：请先点击顶栏「恢复待命」解除急停后再启动遥操测试。",
                    "E-STOP is latched: click Resume/Standby in the header before starting teleop test.",
                );
                self.root
                    .label(cx, ids!(rm_teleop_status_card))
                    .set_text(cx, msg);
                self.sync_teleop_tab(cx);
                self.sync_header_estop(cx, backend);
                return true;
            }
            self.rearm_feedback = None;
            self.start_teleop_test(cx, true, 0);
            self.sync_header_estop(cx, backend);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_stop_btn), a) {
            self.rearm_feedback = None;
            self.teleop.stop();
            self.teleop_sim_grip_held = false;
            self.teleop_sim_gripper_closed = false;
            self.sync_teleop_tab(cx);
            self.sync_header_estop(cx, backend);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_rotate_pin_btn), a) {
            let _ = self.teleop.rotate_pin();
            self.sync_teleop_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_calibrate_btn), a) {
            if let Err(err) = self.teleop.calibrate() {
                self.root
                    .label(cx, ids!(rm_teleop_status_card))
                    .set_text(cx, &err);
                return true;
            }
            self.sync_teleop_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_grip_btn), a) {
            self.teleop_sim_grip_held = !self.teleop_sim_grip_held;
            let mut p = self.teleop.state().pose.clone();
            p.left_grip_held = self.teleop_sim_grip_held;
            p.right_grip_held = self.teleop_sim_grip_held;
            let _ = self.teleop.apply_pose(p);
            self.sync_teleop_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_nudge_safe_btn), a) {
            let mut p = self.teleop.state().pose.clone();
            p.left_grip_held = self.teleop_sim_grip_held;
            p.left_xyz[0] = (p.left_xyz[0] + 0.04).min(0.55);
            p.left_gripper = if self.teleop_sim_gripper_closed { 0.85 } else { 0.0 };
            let _ = self.teleop.apply_pose(p);
            self.sync_teleop_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_nudge_jump_btn), a) {
            let mut p = self.teleop.state().pose.clone();
            p.left_grip_held = true;
            p.left_xyz[0] = (p.left_xyz[0] + 0.18).min(1.5);
            let _ = self.teleop.apply_pose(p);
            self.sync_teleop_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_gripper_btn), a) {
            self.teleop_sim_gripper_closed = !self.teleop_sim_gripper_closed;
            let mut p = self.teleop.state().pose.clone();
            p.left_grip_held = self.teleop_sim_grip_held;
            p.left_gripper = if self.teleop_sim_gripper_closed { 0.85 } else { 0.0 };
            let _ = self.teleop.apply_pose(p);
            self.sync_teleop_tab(cx);
            return true;
        }
        if let Some(checked) = self
            .root
            .check_box(cx, ids!(rm_onboard_mac_confirm_chk))
            .changed(a)
        {
            self.physical.mac_confirmed = checked;
            self.sync_physical_tab(cx);
            return true;
        }
        if self.root.drop_down(cx, ids!(rm_onboard_transport_pick)).selected(a).is_some()
            || self.root.text_input(cx, ids!(rm_onboard_endpoint_a)).changed(a).is_some()
            || self.root.text_input(cx, ids!(rm_onboard_endpoint_b)).changed(a).is_some()
            || self.root.text_input(cx, ids!(rm_phys_follower_port)).changed(a).is_some()
            || self.root.text_input(cx, ids!(rm_phys_leader_port)).changed(a).is_some()
        {
            self.sync_onboarding_hints(cx);
            return true;
        }
        if let Some(profile_txt) = self.root.text_input(cx, ids!(rm_onboard_profile)).changed(a) {
            if self.physical.editing_robot_id.is_none() {
                let p = profile_txt.to_ascii_lowercase();
                if p.contains("so101") || p.contains("so100") {
                    self.root
                        .drop_down(cx, ids!(rm_onboard_transport_pick))
                        .set_selected_item(cx, 3);
                }
            }
            self.sync_onboarding_hints(cx);
            return true;
        }
        if self.root.drop_down(cx, ids!(rm_teleop_source_pick)).selected(a).is_some() {
            let s_idx = self
                .root
                .drop_down(cx, ids!(rm_teleop_source_pick))
                .selected_item();
            self.root
                .widget(cx, ids!(rm_teleop_serial_row))
                .set_visible(cx, s_idx == 2);
            self.root
                .widget(cx, ids!(rm_teleop_synthetic_hint))
                .set_visible(cx, s_idx == 3);
            return true;
        }
        if self.clicked(cx, ids!(rm_teleop_serial_check_btn), a) {
            let cfg = dorobot_robotics_ui::unified_orchestration::SerialLeaderConfig {
                leader_port: self
                    .root
                    .text_input(cx, ids!(rm_teleop_serial_leader_port))
                    .text(),
                calibration_dir: self
                    .root
                    .text_input(cx, ids!(rm_teleop_serial_calib))
                    .text(),
                baud_rate: dorobot_robotics_ui::unified_orchestration::default_leader_baud_rate(),
            };
            let zh = self.language == Language::Chinese;
            let msg = match dorobot_robotics_ui::unified_orchestration::validate_serial_leader_config(&cfg) {
                Ok(()) if zh => format!("READY · 主臂串口 {} 就绪（{} bps）", cfg.leader_port.trim(), cfg.baud_rate),
                Ok(()) => format!("READY · Leader serial port {} ready ({} bps)", cfg.leader_port.trim(), cfg.baud_rate),
                Err(err) => err,
            };
            self.root
                .label(cx, ids!(rm_teleop_status_card))
                .set_text(cx, &msg);
            return true;
        }
        if self.clicked(cx, ids!(rm_onboard_cancel_edit_btn), a) {
            self.physical.cancel_edit();
            self.clear_onboarding_form(cx);
            self.close_wizard_modal(cx);
            self.sync_physical_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_onboard_save_btn), a) {
            let name = self.root.text_input(cx, ids!(rm_onboard_name)).text();
            let profile = self.root.text_input(cx, ids!(rm_onboard_profile)).text();
            let transport_idx = self
                .root
                .drop_down(cx, ids!(rm_onboard_transport_pick))
                .selected_item();
            let ep_a = self.root.text_input(cx, ids!(rm_onboard_endpoint_a)).text();
            let ep_b = self.root.text_input(cx, ids!(rm_onboard_endpoint_b)).text();
            let mac = self.root.text_input(cx, ids!(rm_onboard_mac_input)).text();
            let fp = self.root.text_input(cx, ids!(rm_phys_follower_port)).text();
            let lp = self.root.text_input(cx, ids!(rm_phys_leader_port)).text();
            let calib = self.root.text_input(cx, ids!(rm_phys_calib_dir)).text();
            let baud = self.root.text_input(cx, ids!(rm_phys_baud_rate)).text();
            let serial_opt = (transport_idx == 3).then_some((
                fp.as_str(),
                lp.as_str(),
                calib.as_str(),
                baud.as_str(),
            ));
            match self.physical.save_onboarding_with_serial(
                &name,
                &profile,
                transport_idx,
                &ep_a,
                &ep_b,
                &mac,
                self.physical.mac_confirmed,
                serial_opt,
            ) {
                Ok(()) => {
                    self.clear_onboarding_form(cx);
                    self.close_wizard_modal(cx);
                    self.root.label(cx, ids!(rm_wizard_error_lbl)).set_text(cx, "");
                    self.unified_list_sig.clear();
                    self.phys_insp_sig.clear();
                }
                Err(err) => {
                    self.root.label(cx, ids!(rm_wizard_error_lbl)).set_text(cx, &err);
                    self.physical.status_text = err;
                }
            }
            self.sync_physical_tab(cx);
            return true;
        }
        if let Some(robot_id) = self
            .fleet_edit_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            if let Some(rec) = self
                .physical
                .registry
                .robots
                .iter()
                .find(|r| r.robot_id == robot_id)
                .cloned()
            {
                self.load_record_into_form(cx, &rec);
                self.wizard_open = true;
                self.sync_physical_tab(cx);
            }
            return true;
        }
        if let Some(robot_id) = self
            .fleet_probe_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            self.physical.start_probe_robot(robot_id);
            self.sync_physical_tab(cx);
            return true;
        }
        if let Some(robot_id) = self
            .fleet_default_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            if let Err(err) = self.physical.set_default_robot(&robot_id) {
                self.physical.status_text = err;
            }
            self.sync_physical_tab(cx);
            return true;
        }
        if let Some(robot_id) = self
            .fleet_delete_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, id)| id.clone())
        {
            let zh = self.language == Language::Chinese;
            let blockers = collect_robot_downstream_refs(&s, None, Some(&robot_id), zh);
            if !blockers.is_empty() {
                self.open_ref_blocked_modal(cx, &robot_id, blockers);
                return true;
            }
            self.open_physical_delete_confirm(cx, robot_id);
            return true;
        }
        if self.clicked(cx, ids!(rm_btn_telemetry_toggle), a) {
            if self.physical.telemetry_worker.is_some() {
                self.physical.stop_live_telemetry();
                self.physical.status_text = "已断开实时遥测".into();
            } else if let Err(err) = self.physical.start_live_telemetry_for_active() {
                self.physical.status_text = err;
            }
            self.sync_physical_tab(cx);
            return true;
        }
        if let Some(disc_idx) = self
            .discovered_import_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(a))
            .map(|(_, idx)| *idx)
        {
            if let Err(err) = self.physical.import_discovered_robot(disc_idx) {
                self.physical.status_text = err;
            }
            self.sync_physical_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_btn_scout_zenoh), a) {
            let ep = self.root.text_input(cx, ids!(rm_onboard_endpoint_b)).text();
            self.physical.start_zenoh_scout(ep);
            self.sync_physical_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_btn_doctor_tier0), a) {
            let profile = self.root.text_input(cx, ids!(rm_onboard_profile)).text();
            self.physical.start_doctor_tier0(profile);
            self.sync_physical_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_btn_doctor_tier1), a) {
            self.physical.start_tier1_bringup_check();
            self.sync_physical_tab(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_import_options), a) {
            self.remember();
            self.import_options_expanded = !self.import_options_expanded;
            self.build(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_new), a)
            || self.clicked(cx, ids!(rm_manual_import), a)
            || self.clicked(cx, ids!(rm_hero_manual), a)
        {
            self.physical.tab = crate::physical_tab::RobotManagerTab::Models;
            self.import_id = unique("robot");
            self.revision_import = false;
            self.switch(cx, &s, Mode::Import);
            self.sync_physical_tab(cx);
            self.notice(
                cx,
                self.tr(
                    "新导入草稿：可直接点上方内置机型一键填入，或手动选择本地 URDF 目录。",
                    "New import draft: click a built-in preset above or choose a local URDF folder.",
                ),
            );
            return true;
        }
        for preset in BUILTIN_IMPORT_PRESETS {
            let builtin_clicked = self
                .builtin_rows
                .iter()
                .any(|(w, id)| *id == preset.button_id && w.as_button().clicked(a));
            if builtin_clicked {
                if let Some(existing) = s.resources.robot_assets.values().find(|asset| {
                    !s.resources
                        .archived_robot_assets
                        .contains(&asset.meta.reference.key())
                        && (asset.meta.name.eq_ignore_ascii_case(preset.name)
                            || asset.robot_name.to_lowercase().contains(preset.data_subdir))
                }) {
                    let r = existing.meta.reference.clone();
                    self.select_asset(cx, &s, r);
                    return true;
                }
            }
            if builtin_clicked
                || self.clicked(cx, &[LiveId::from_str(preset.button_id)], a)
                || self.clicked(cx, &[LiveId::from_str(preset.hero_button_id)], a)
            {
                self.import_id = unique("robot");
                self.revision_import = false;
                self.drafts.insert("name", preset.name.to_string());
                self.drafts.insert("source", preset.source.to_string());
                self.drafts.insert("license", preset.license.to_string());
                self.drafts.remove("srdf");
                self.category = preset.category_index;
                if let Some(dir) = locate_builtin_robot_dir(&s.data_root, preset.data_subdir, preset.urdf_rel) {
                    let urdf = dir.join(preset.urdf_rel);
                    self.drafts.insert("package", dir.display().to_string());
                    self.drafts.insert("urdf", urdf.display().to_string());
                    self.mode = Mode::Import;
                    self.build(cx, &s);
                    self.preview_key.clear();
                    self.refresh_preview(cx, &s);
                    let msg = format!(
                        "{} {}",
                        preset.name,
                        self.tr(
                            "路径与分类已自动填好，直接点下方「校验并导入」即可预览 3D 模型。",
                            "fields auto-filled. Click 'Validate and import' below to preview.",
                        )
                    );
                    self.notice(cx, &msg);
                } else {
                    self.mode = Mode::Import;
                    self.build(cx, &s);
                    self.preview_key.clear();
                    self.refresh_preview(cx, &s);
                    let msg = format!(
                        "{} {}",
                        preset.name,
                        self.tr(
                            "未自动找到本地模型目录，请点「选择」手动指定目录和 URDF 文件。",
                            "local model folder was not found automatically; click Choose to pick it.",
                        )
                    );
                    self.notice_error(cx, &msg);
                }
                return true;
            }
        }
        if self.clicked(cx, ids!(rm_browse), a) || self.clicked(cx, ids!(rm_back_to_browse), a) {
            self.switch(cx, &s, Mode::Browse);
            return true;
        }
        if self.clicked(cx, ids!(rm_configure_mode), a) {
            self.switch(cx, &s, Mode::Configure);
            return true;
        }
        if let Some(idx) = self.root.drop_down(cx, ids!(rm_base_pick)).selected(a) {
            self.base = idx;
            self.sync_scene_pickers(cx, &s);
            return true;
        }
        if self.root.drop_down(cx, ids!(rm_scenes)).selected(a).is_some() {
            self.update_active_scene_hint(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_cfg_toggle), a) {
            self.config_section_expanded = !self.config_section_expanded;
            return true;
        }
        if self.clicked(cx, ids!(rm_detail_section_toggle), a) {
            self.remember();
            self.detail_section_expanded = !self.detail_section_expanded;
            self.build(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_run_sim), a) {
            if let Some(asset) = self
                .selected
                .as_ref()
                .and_then(|r| s.resources.robot_assets.get(&r.key()))
                .cloned()
            {
                if !asset.preview.available {
                    let msg = self
                        .tr(
                            "请先确保 URDF 与网格资产完整可预览后再运行物理仿真。",
                            "Ensure URDF and mesh assets are valid before running physics simulation.",
                        )
                        .to_string();
                    self.notice_error(cx, &msg);
                } else {
                    match self.sim_runner.start(s.data_root.clone(), asset) {
                        Ok(()) => {
                            self.sim_playing = false;
                            self.build(cx, &s);
                            let msg = self
                                .tr(
                                    "正在启动 Nexus 3D 物理仿真、控制规划与传感器验证 (F-06.1)…",
                                    "Running Nexus 3D physics, control & sensor verification (F-06.1)…",
                                )
                                .to_string();
                            self.notice(cx, &msg);
                        }
                        Err(e) => self.notice_error(cx, &diagnostic(&e, self.language)),
                    }
                }
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_replay_sim), a) {
            if self.sim_outcome.is_some() && self.preview_loaded {
                self.sim_playing = true;
                self.sim_play_started = Some(Instant::now());
                self.sim_frame_idx = 0;
                self.apply_sim_frame(cx, 0);
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_new_version), a) {
            if let Some(asset) = self
                .selected
                .as_ref()
                .and_then(|r| s.resources.robot_assets.get(&r.key()))
            {
                self.remember();
                self.import_id = asset.meta.reference.id.clone();
                self.revision_import = true;
                self.drafts.insert("name", asset.meta.name.clone());
                self.drafts.insert("source", asset.source.clone());
                self.drafts.insert("license", asset.license.clone());
                self.category = robot_assets::CATEGORIES
                    .iter()
                    .position(|c| *c == asset.category)
                    .unwrap_or(7);
                self.mode = Mode::Import;
                self.build(cx, &s);
                self.preview_key.clear();
                self.refresh_preview(cx, &s);
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_archive), a) {
            if let Some(asset) = &self.selected {
                self.confirm(
                    cx,
                    RoboticsIntent::SetRobotArchived {
                        asset: asset.clone(),
                        archived: !s.resources.archived_robot_assets.contains(&asset.key()),
                    },
                );
            }
            return true;
        }
        for (idx, path) in [
            ids!(rm_chip_all) as &[LiveId],
            ids!(rm_chip_humanoid),
            ids!(rm_chip_mobile),
            ids!(rm_chip_arm),
        ]
        .iter()
        .enumerate()
        {
            if self.clicked(cx, path, a) {
                self.filter_chip = idx;
                self.list_signature.clear();
                self.lists(cx, &s);
                return true;
            }
        }
        if self.clicked(cx, ids!(rm_delete_asset), a) {
            if let Some(asset) = self.selected.clone() {
                let zh = self.language == Language::Chinese;
                let blockers = collect_robot_downstream_refs(&s, Some(&asset), None, zh);
                if !blockers.is_empty() {
                    self.open_ref_blocked_modal(cx, &asset.key(), blockers);
                    return true;
                }
                self.confirm(
                    cx,
                    RoboticsIntent::DeleteRobotAsset { asset },
                );
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_save_meta), a) {
            if let Some(asset) = self.selected.clone() {
                self.remember();
                let name = self.input("meta_name");
                let profile = self.input("meta_profile");
                if name.is_empty() {
                    self.notice_error(
                        cx,
                        self.tr("请填写本体显示名称。", "Enter a robot display name."),
                    );
                } else {
                    backend.dispatch(Intent::Robotics(RoboticsIntent::UpdateRobotAssetMeta {
                        asset,
                        name,
                        profile_id: (!profile.is_empty()).then_some(profile),
                    }));
                    self.notice(
                        cx,
                        self.tr("已提交本体名称与 Profile 映射更新。", "Submitted robot metadata update."),
                    );
                }
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_show_archived), a) {
            self.show_archived = !self.show_archived;
            self.localize(cx);
            self.lists(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_import), a) {
            match self.import_request(&s) {
                Ok(i) => self.confirm(cx, i),
                Err(e) => self.notice_error(cx, &e),
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_configure), a) {
            match self.config_request() {
                Ok(i) => self.confirm(cx, i),
                Err(e) => self.notice_error(cx, &e),
            }
            return true;
        }
        for (button, target, folder, extension) in [
            (ids!(rm_browse_package) as &[LiveId], "package", true, ""),
            (ids!(rm_browse_urdf), "urdf", false, "urdf"),
            (ids!(rm_browse_srdf), "srdf", false, "srdf"),
        ] {
            if self.clicked(cx, button, a) {
                self.browse(cx, target, folder, extension);
                return true;
            }
        }
        for (row, r) in &self.rows {
            if row.as_button().clicked(a) {
                let r = r.clone();
                self.select_asset(cx, &s, r);
                return true;
            }
        }
        for (row, dev_ref) in &self.fallback_device_rows {
            if row.as_button().clicked(a) {
                let dev_ref = dev_ref.clone();
                self.remember();
                self.selected_device = Some(dev_ref.clone());
                self.selected = None;
                self.mode = Mode::Browse;
                self.loader.clear();
                self.preview_key.clear();
                let dd_idx = self
                    .device_refs
                    .iter()
                    .position(|d| d == &dev_ref)
                    .map(|i| i + 1)
                    .unwrap_or(0);
                self.root
                    .drop_down(cx, ids!(rm_devices))
                    .set_selected_item(cx, dd_idx);
                self.refresh_preview(cx, &s);
                self.list_signature.clear();
                self.lists(cx, &s);
                self.build(cx, &s);
                return true;
            }
        }
        if let Some(index) = self.root.drop_down(cx, ids!(rm_devices)).selected(a) {
            self.remember();
            self.selected_device = index
                .checked_sub(1)
                .and_then(|i| self.device_refs.get(i))
                .cloned();
            self.selected = None;
            self.mode = Mode::Browse;
            self.loader.clear();
            self.preview_key.clear();
            self.hide_preview(
                cx,
                self.tr("选择描述资产以预览。", "Select a description to preview.")
                    .into(),
            );
            self.root.label(cx, ids!(rm_capabilities)).set_text(cx, "");
            if let Some(r) = self
                .selected_device
                .as_ref()
                .and_then(|r| s.resources.devices.get(&r.key()))
                .and_then(|d| d.configuration.get("robot_asset"))
                .and_then(|v| serde_json::from_value(v.clone()).ok())
            {
                self.drafts.remove("meta_name");
        self.drafts.remove("meta_profile");
        self.selected = Some(r);
                self.refresh_preview(cx, &s);
            } else {
                self.refresh_preview(cx, &s);
            }
            self.list_signature.clear();
            self.lists(cx, &s);
            self.build(cx, &s);
            return true;
        }
        for (button, lab, target) in [
            (
                ids!(rm_training) as &[LiveId],
                dorobot_robotics_ui::Lab::Training,
                "robotics_training_lab",
            ),
            (
                ids!(rm_assembly),
                dorobot_robotics_ui::Lab::Assembly,
                "robotics_assembly_lab",
            ),
        ] {
            if self.clicked(cx, button, a) {
                let index = self.root.drop_down(cx, ids!(rm_scenes)).selected_item();
                if let Some(scene) = index
                    .checked_sub(1)
                    .and_then(|i| self.scene_refs.get(i))
                    .and_then(|r| s.resources.scenes.get(&r.key()))
                {
                    let nav = RmPendingLeave::Navigate(
                        target,
                        Some((
                            lab,
                            scene.meta.reference.clone(),
                            scene.principal_device.clone(),
                        )),
                    );
                    if self.request_leave(cx, backend, nav) {
                        return true;
                    }
                    dorobot_robotics_ui::select_robot_scene(
                        lab,
                        scene.meta.reference.clone(),
                        scene.principal_device.clone(),
                    );
                    self.navigation = Some(target.into());
                } else {
                    let text = self
                        .tr(
                            "请选择已保存的单机器人场景。",
                            "Choose a saved single-robot scene.",
                        )
                        .to_string();
                    self.notice_error(cx, &text);
                }
                return true;
            }
        }
        if self.clicked(cx, ids!(rm_details), a) || self.clicked(cx, ids!(rm_advanced), a) {
            self.remember();
            if self.clicked(cx, ids!(rm_details), a) {
                self.details_expanded = !self.details_expanded;
            } else {
                self.metadata_expanded = !self.metadata_expanded;
            }
            self.build(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_fit), a) {
            self.root.robot_view(cx, ids!(rm_viewport)).reset_view(cx);
            return true;
        }
        if self.clicked(cx, ids!(rm_enter_sim_capture), a) {
            if self.request_leave(cx, backend, RmPendingLeave::EnterSimCapture) {
                return true;
            }
            dorobot_robotics_ui::open_training_capture();
            self.navigation = Some("robotics_training_lab".into());
            return true;
        }
        if self.clicked(cx, ids!(rm_refresh), a) {
            self.refresh_spin_started = Some(Instant::now());
            backend.dispatch(Intent::Robotics(RoboticsIntent::Refresh));
            self.list_signature.clear();
            self.preview_key.clear();
            self.refresh_preview(cx, &s);
            self.root.widget(cx, ids!(rm_refresh)).redraw(cx);
            return true;
        }
        false
    }
    fn take_navigation(&mut self) -> Option<String> {
        self.navigation.take()
    }
    fn on_navigation_error(&mut self, cx: &mut Cx, message: &str) {
        self.notice_error(cx, message);
    }
    fn on_disable(&mut self, cx: &mut Cx) {
        self.pending = None;
        self.pending_leave = None;
        self.pending_physical_delete = None;
        self.root.modal(cx, ids!(rm_confirm)).close(cx);
        self.root.tooltip(cx, ids!(rm_toast)).hide(cx);
    }
    fn active_control_guard(&self, context: &PanelContext<'_>) -> Option<String> {
        self.active_control_reason(context.backend)
    }
    fn stop_active_control(&mut self, cx: &mut Cx, backend: &mut dyn Backend) {
        self.stop_active_control_ordered(cx, backend);
        self.sync_header_estop(cx, backend);
    }
    fn emergency_stop_active_control(
        &mut self,
        cx: &mut Cx,
        backend: &mut dyn Backend,
        _reason: &str,
    ) {
        self.teleop.trigger_estop();
        self.teleop_sim_grip_held = false;
        self.rearm_feedback = None;
        self.last_host_estop_epoch = dorobot_studio_core::whole_body::host_estop_epoch();
        if backend.hardware().nano.as_ref().is_some_and(|n| n.active) {
            backend.dispatch(Intent::DisconnectNanoBase);
        }
        if backend.workflow().simulation && backend.workflow().ready {
            backend.dispatch(Intent::StopSimulation);
        }
        if backend.playback().live.is_some() {
            backend.dispatch(Intent::DisconnectLive);
        }
        self.sync_teleop_tab(cx);
        self.sync_header_estop(cx, backend);
    }
    fn has_open_modal(&self, cx: &Cx) -> bool {
        self.root.modal(cx, ids!(rm_confirm)).is_open()
            || self.root.modal(cx, ids!(rm_wizard_modal)).is_open()
    }
}
#[cfg(test)]
mod tests {
    include!("panel/tests.rs");

    static RM_ESTOP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct RmEstopTestGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl RmEstopTestGuard {
        fn acquire() -> Self {
            let guard = RM_ESTOP_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            dorobot_studio_core::whole_body::clear_host_estop();
            Self(guard)
        }
    }

    impl Drop for RmEstopTestGuard {
        fn drop(&mut self) {
            dorobot_studio_core::whole_body::clear_host_estop();
        }
    }

    #[test]
    fn common_components_register_without_other_plugins_and_keep_empty_actual_text() {
        let (mut cx, mut panel, backend) = setup();
        cx.with_vm(|vm| {
            crate::RobotManagerPlugin.register(vm);
            for kind in [
                DynamicWidget::Input,
                DynamicWidget::Body,
                DynamicWidget::Primary,
                DynamicWidget::ResourceRow,
            ] {
                let isolated = vm.new_object();
                let value = vm.eval_in_scope(dynamic_script(kind), isolated);
                let widget = WidgetRef::script_from_value(vm, value);
                assert!(
                    widget.text().is_empty(),
                    "Unowned default text entered the UI"
                );
            }
            assert!(vm.take_errors().is_empty());
        });
        panel.switch(&mut cx, &backend.state, Mode::Import);
        assert!(panel.input("name").is_empty());
        assert!(!panel.root.button(&cx, ids!(rm_import)).is_empty());
        assert!(panel.root.button(&cx, ids!(rm_browse_srdf)).is_empty());
        panel
            .root
            .text_input(&mut cx, ids!(rm_search))
            .set_text(&mut cx, "Keep query / 保留搜索");
        panel.language = Language::Chinese;
        panel.localize(&mut cx);
        assert_eq!(
            panel.root.text_input(&mut cx, ids!(rm_search)).text(),
            "Keep query / 保留搜索"
        );
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn optional_sections_preserve_hidden_values_and_never_dispatch_on_navigation() {
        let (mut cx, mut panel, mut backend) = setup();
        click(&mut cx, &mut panel, &mut backend, ids!(rm_new));
        panel.fields["name"].set_text(&mut cx, "My robot / 用户本体");
        click(&mut cx, &mut panel, &mut backend, ids!(rm_import_options));
        panel.fields["srdf"].set_text(&mut cx, "C:/fixture/robot.srdf");
        panel.fields["custom_category"].set_text(&mut cx, "Custom body");
        click(&mut cx, &mut panel, &mut backend, ids!(rm_import_options));
        assert!(!panel.fields.contains_key("srdf"));
        assert_eq!(panel.input("srdf"), "C:/fixture/robot.srdf");
        assert_eq!(panel.input("name"), "My robot / 用户本体");
        let RoboticsIntent::ImportRobot(request) = panel.import_request(&backend.state).unwrap()
        else {
            panic!()
        };
        assert_eq!(request.srdf, Some(PathBuf::from("C:/fixture/robot.srdf")));
        assert_eq!(request.category, "Custom body");
        assert!(backend.intents.is_empty());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn new_import_draft_hides_previous_mesh_and_ignores_its_completed_import_receipt() {
        let (mut cx, mut panel, mut backend) = setup();
        let asset = description("old.asset", "humanoid");
        backend
            .state
            .resources
            .robot_assets
            .insert(asset.meta.reference.key(), asset.clone());
        panel.selected = Some(asset.meta.reference.clone());
        let robot = robot_assets::robot::load_robot_from_string(
            "<robot name='old'><link name='base'/></robot>",
            "",
        )
        .unwrap();
        panel.adopt_preview(&mut cx, robot);
        click(&mut cx, &mut panel, &mut backend, ids!(rm_new));
        assert!(!panel.preview_loaded);
        assert!(!panel.root.widget(&cx, ids!(rm_viewport)).visible());
        assert!(panel
            .root
            .label(&mut cx, ids!(rm_preview_state))
            .text()
            .contains("draft"));
        backend.state.robot_import = Some(RobotImportState {
            generation: 1,
            reference: asset.meta.reference.clone(),
            phase: "completed".into(),
            message: "Old import completed".into(),
        });
        backend.state.revision = 2;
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
        assert!(panel.mode == Mode::Import);
        assert!(!panel.preview_loaded);
        assert!(!panel.root.widget(&cx, ids!(rm_configure_mode)).visible());
        assert!(!panel
            .root
            .label(&mut cx, ids!(rm_status))
            .text()
            .contains("Old import completed"));
        assert!(backend.intents.is_empty());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn detail_expansion_is_reversible_and_keeps_exact_saved_asset_selection() {
        let (mut cx, mut panel, mut backend) = setup();
        let asset = description("fixture.asset", "humanoid");
        backend
            .state
            .resources
            .robot_assets
            .insert(asset.meta.reference.key(), asset.clone());
        panel.select_asset(&mut cx, &backend.state, asset.meta.reference.clone());
        panel.switch(&mut cx, &backend.state, Mode::Configure);
        let parent = panel.root.widget(&cx, ids!(rm_context));
        let initial = parent.borrow::<View>().unwrap().children.len();
        for _ in 0..2 {
            click(&mut cx, &mut panel, &mut backend, ids!(rm_details));
        }
        assert_eq!(parent.borrow::<View>().unwrap().children.len(), initial);
        for _ in 0..2 {
            click(&mut cx, &mut panel, &mut backend, ids!(rm_advanced));
        }
        assert_eq!(parent.borrow::<View>().unwrap().children.len(), initial);
        assert_eq!(panel.selected, Some(asset.meta.reference.clone()));
        assert!(backend.intents.is_empty());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn robot_manager_switches_between_models_and_physical_tabs() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        assert!(panel.root.widget(&cx, ids!(rm_list_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_models_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_physical_page)).visible());

        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_models));
        assert!(!panel.root.widget(&cx, ids!(rm_list_page)).visible());
        assert!(panel.root.widget(&cx, ids!(rm_models_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_physical_page)).visible());

        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_physical));
        assert!(!panel.root.widget(&cx, ids!(rm_models_page)).visible());
        assert!(panel.root.widget(&cx, ids!(rm_physical_page)).visible());
        assert!(panel
            .root
            .label(&cx, ids!(rm_telemetry_lowstate_card))
            .text()
            .contains("未上报")
            || panel
                .root
                .label(&cx, ids!(rm_telemetry_lowstate_card))
                .text()
                .contains("Not reported"));

        // Tier-1 bringup blocked until R1 MAC confirmation checked
        assert!(panel.physical.verify_tier1_bringup_gate().is_err());
        let chk_uid = panel
            .root
            .widget(&cx, ids!(rm_onboard_mac_confirm_chk))
            .widget_uid();
        let chk_act = cx.capture_actions(|cx| {
            cx.widget_action(chk_uid, CheckBoxAction::Change(true));
        });
        assert!(panel.handle_actions(&mut cx, &chk_act, &mut backend));
        assert!(panel.physical.verify_tier1_bringup_gate().is_ok());

        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_models));
        assert!(panel.root.widget(&cx, ids!(rm_models_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_physical_page)).visible());
    }

    #[test]
    fn g05_g06_endpoint_normalization_hints_and_fleet_card_crud() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_physical));

        // G05: Dynamic hints and live effective Zenoh endpoint preview
        panel
            .root
            .drop_down(&mut cx, ids!(rm_onboard_transport_pick))
            .set_selected_item(&mut cx, 2);
        panel.last_transport_idx = usize::MAX;
        panel.sync_onboarding_hints(&mut cx);
        let hint_b = panel
            .root
            .text_input(&cx, ids!(rm_onboard_endpoint_b))
            .empty_text();
        assert!(hint_b.contains("tcp/<host>:7447"), "got hint: {hint_b}");

        panel
            .root
            .text_input(&mut cx, ids!(rm_onboard_name))
            .set_text(&mut cx, "G1 Alpha");
        panel
            .root
            .text_input(&mut cx, ids!(rm_onboard_endpoint_a))
            .set_text(&mut cx, "ws://192.168.123.164:8765");
        panel
            .root
            .text_input(&mut cx, ids!(rm_onboard_endpoint_b))
            .set_text(&mut cx, "192.168.123.164");
        panel.sync_onboarding_hints(&mut cx);
        let preview = panel
            .root
            .label(&cx, ids!(rm_onboard_effective_endpoint))
            .text();
        assert!(
            preview.contains("tcp/192.168.123.164:7447"),
            "unexpected preview: {preview}"
        );

        // Save -> card created with normalized Zenoh endpoint
        click(&mut cx, &mut panel, &mut backend, ids!(rm_onboard_save_btn));
        assert_eq!(panel.physical.registry.robots.len(), 1);
        assert_eq!(panel.fleet_edit_btns.len(), 1);
        let rid = panel.physical.registry.robots[0].robot_id.clone();
        match &panel.physical.registry.robots[0].transport {
            dorobot_studio_core::fleet_registry::PhysicalRobotTransport::ExistingArpZenoh {
                zenoh_endpoint,
                ..
            } => assert_eq!(zenoh_endpoint, "tcp/192.168.123.164:7447"),
            other => panic!("unexpected transport: {other:?}"),
        }

        // G06: Set default, Edit -> update, Delete
        panel.physical.set_default_robot(&rid).unwrap();
        panel.sync_physical_tab(&mut cx);
        assert_eq!(
            panel.physical.registry.default_robot_id.as_deref(),
            Some(rid.as_str())
        );
        assert_eq!(
            panel.fleet_default_btns[0].0.as_button().text(),
            "当前默认"
        );

        let rec = panel.physical.registry.robots[0].clone();
        panel.load_record_into_form(&mut cx, &rec);
        panel.sync_physical_tab(&mut cx);
        assert!(panel
            .root
            .widget(&cx, ids!(rm_onboard_cancel_edit_btn))
            .visible());
        panel
            .root
            .text_input(&mut cx, ids!(rm_onboard_name))
            .set_text(&mut cx, "G1 Alpha Renamed");
        click(&mut cx, &mut panel, &mut backend, ids!(rm_onboard_save_btn));
        assert_eq!(panel.physical.registry.robots.len(), 1);
        assert_eq!(
            panel.physical.registry.robots[0].display_name,
            "G1 Alpha Renamed"
        );
        assert!(panel.physical.editing_robot_id.is_none());

        panel.physical.delete_robot(&rid).unwrap();
        panel.sync_physical_tab(&mut cx);
        assert!(panel.physical.registry.robots.is_empty());
        assert!(panel.physical.registry.default_robot_id.is_none());
        assert!(panel.fleet_edit_btns.is_empty());
        assert!(panel.root.widget(&cx, ids!(rm_fleet_empty)).visible());
    }

    #[test]
    fn g07_discovered_robot_one_click_import_and_tier1_honest_wait_device() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        panel.physical.discovered.push(
            dorobot_studio_core::zenoh_discovery::DiscoveredRobotPresence {
                robot_id: "g1-disc-01".into(),
                model: "unitree_g1_23dof_dex1_real".into(),
                boot_id: "boot-1".into(),
                arp_ws_url: "ws://127.0.0.1:8765".into(),
                zenoh_endpoint: "127.0.0.1".into(),
                mac_address: Some("AA:BB:CC:DD:EE:11".into()),
            },
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_physical));
        assert!(panel.root.widget(&cx, ids!(rm_discovered_section)).visible());
        assert_eq!(panel.discovered_import_btns.len(), 1);

        panel.physical.import_discovered_robot(0).unwrap();
        panel.sync_physical_tab(&mut cx);
        assert_eq!(panel.physical.registry.robots.len(), 1);
        let rec = &panel.physical.registry.robots[0];
        assert_eq!(rec.robot_id, "g1-disc-01");
        // R1 fail-closed: discovery never auto-confirms MAC.
        assert!(rec.confirmed_mac.is_none());
        match &rec.transport {
            dorobot_studio_core::fleet_registry::PhysicalRobotTransport::ExistingArpZenoh {
                zenoh_endpoint,
                ..
            } => assert_eq!(zenoh_endpoint, "tcp/127.0.0.1:7447"),
            other => panic!("unexpected transport: {other:?}"),
        }
        assert!(panel.physical.verify_tier1_bringup_gate().is_err());
        panel.physical.mac_confirmed = true;
        let gate_msg = panel.physical.verify_tier1_bringup_gate().unwrap();
        assert!(gate_msg.contains("WAIT_DEVICE"), "unexpected: {gate_msg}");
    }

    #[test]
    fn g08_robot_manager_embedded_teleop_test_tab_flow() {
        let _estop_guard = RmEstopTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_teleop));
        assert!(panel.root.widget(&cx, ids!(rm_teleop_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_models_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_physical_page)).visible());

        // Start Sim teleop test without spawning TLS certs in user_data.
        panel.start_teleop_test(&mut cx, false, 0);
        assert!(panel.teleop.state().running);

        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_calibrate_btn));
        assert!(panel.teleop.state().calibrated);

        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_grip_btn));
        assert!(panel.teleop_sim_grip_held);

        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_nudge_safe_btn));
        // Frame 1 engaged grip (delta 0cm); frame 2 applied the +4cm safe move.
        assert_eq!(panel.teleop.state().frames_applied, 2);
        assert!((panel.teleop.state().pose.left_xyz[0] - 0.34).abs() < 1e-4);

        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_nudge_jump_btn));
        assert!(panel.teleop.state().anti_jump_blocked);
        assert_eq!(panel.teleop.state().frames_rejected_anti_jump, 1);

        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_estop_btn));
        assert!(panel.teleop.state().estop_latched);
        assert!(!panel.teleop_sim_grip_held);

        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        assert!(!panel.teleop.state().estop_latched);
        assert!(!panel.teleop.state().calibrated);

        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_stop_btn));
        assert!(!panel.teleop.state().running);
        assert_eq!(panel.teleop.state().dataset_writes, 0);
        assert_eq!(panel.teleop.state().tasks_created, 0);
        assert!(backend.intents.is_empty());
    }

    #[test]
    fn red_green_g32_fleet_cards_fit_buttons_and_do_not_reset_theme() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        let _ = panel.physical.registry.upsert(
            dorobot_studio_core::fleet_registry::PhysicalRobotRecord {
                robot_id: "g1-card-test".into(),
                display_name: "G1 Lab".into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                transport: dorobot_studio_core::fleet_registry::PhysicalRobotTransport::DirectEthernet {
                    interface_name: "eth0".into(),
                    robot_ip: "192.168.123.164".into(),
                    arp_port: 8765,
                    zenoh_port: 7447,
                },
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: false,
            },
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_physical));
        panel.theme = Some((true, 7));
        panel.rebuild_fleet_cards(&mut cx);
        assert_eq!(panel.theme, Some((true, 7)), "rebuild_fleet_cards must not clear self.theme");
        assert_eq!(panel.fleet_edit_btns.len(), 1);
        let edit_w = panel.fleet_edit_btns[0]
            .0
            .borrow_mut::<Button>()
            .unwrap()
            .walk(&mut cx)
            .width;
        assert_eq!(edit_w, Size::fit(), "fleet card buttons must be width:Fit");
    }

    #[test]
    fn red_green_g51_robot_manager_defaults_to_unified_list_with_sim_and_physical_samples() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        let mut phys = crate::physical_tab::PhysicalTabState::default();
        phys.registry.ensure_builtin_samples();
        panel.physical = phys;
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(
            &mut backend.state.resources,
        );
        panel.rebuild_unified_robot_cards(&mut cx, &backend.state);

        assert!(panel.root.widget(&cx, ids!(rm_list_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_models_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_back_to_list)).visible());
        assert!(
            !panel.unified_sim_open_btns.is_empty(),
            "unified list must show simulation robots"
        );
        assert!(
            panel.unified_phys_open_btns.len() >= 2,
            "unified list must show seeded physical sample placeholders"
        );

        // Filtering to PhysicalOnly shows only physical robots.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_list_filter_physical));
        assert!(panel.unified_sim_open_btns.is_empty());
        assert!(panel.unified_phys_open_btns.len() >= 2);

        // Clicking a physical robot card enters Physical detail view; Tier-1 rm_tab_list replaces redundant rm_back_to_list.
        let open_uid = panel.unified_phys_open_btns[0].0.widget_uid();
        let act = cx.capture_actions(|cx| {
            cx.widget_action(open_uid, ButtonAction::Clicked(KeyModifiers::default()));
        });
        assert!(panel.handle_actions(&mut cx, &act, &mut backend));
        assert!(panel.root.widget(&cx, ids!(rm_physical_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_back_to_list)).visible());
        assert!(panel.root.widget(&cx, ids!(rm_tab_list)).visible());
        assert!(panel.physical.selected_robot_id.is_some());

        // Clicking Tier-1 rm_tab_list returns to UnifiedList.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_list));
        assert!(panel.root.widget(&cx, ids!(rm_list_page)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_back_to_list)).visible());

        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "Makepad VM errors: {errs:?}");
        });
    }

    #[test]
    fn red_green_g60_builtin_device_fallback_requests_preview_and_loads_robot() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut backend.state.resources,
            std::path::Path::new("relative-no-fs"),
        );
        panel.rebuild_unified_robot_cards(&mut cx, &backend.state);
        let adora_btn = panel
            .unified_sim_open_btns
            .iter()
            .find(|(_, r, is_dev)| *is_dev && r.id == "adora-nano-sim-device")
            .expect("adora-nano fallback device button")
            .0
            .clone();
        let act = cx.capture_actions(|cx| {
            cx.widget_action(
                adora_btn.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            );
        });
        assert!(panel.handle_actions(&mut cx, &act, &mut backend));
        assert!(panel.selected.is_none());
        assert_eq!(
            panel.selected_device.as_ref().map(|r| r.id.as_str()),
            Some("adora-nano-sim-device")
        );
        assert!(panel.preview_key.starts_with("device:adora-nano-sim-device@1:"));

        // Background PreviewLoader resolves a valid Robot (real URDF or proxy fallback).
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready = None;
        while Instant::now() < deadline {
            if let Some(res) = panel.loader.take_ready() {
                ready = Some(res);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let robot = ready
            .expect("preview loader produced result")
            .expect("builtin device preview load succeeded");
        assert!(!robot.links.is_empty());
    }

    #[test]
    fn red_green_r04_host_estop_and_teleop_estop_sync_bidirectionally() {
        use dorobot_studio_core::whole_body;

        let _estop_guard = RmEstopTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        assert!(
            !panel.root.button(&cx, ids!(rm_header_estop_btn)).visible(),
            "E-STOP must stay hidden when idle"
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_teleop));
        panel.start_teleop_test(&mut cx, false, 0);
        panel.sync_header_estop(&mut cx, &backend);
        assert!(panel.teleop.state().running);
        assert!(
            panel.root.button(&cx, ids!(rm_header_estop_btn)).visible(),
            "E-STOP must appear when teleop is running"
        );
        assert!(
            !panel.root.button(&cx, ids!(rm_header_rearm_btn)).visible(),
            "Rearm must stay hidden before E-STOP latches"
        );
        panel.last_host_estop_epoch = whole_body::host_estop_epoch();
        panel.last_host_estop_clear_epoch = whole_body::host_estop_clear_epoch();

        // Direction A (Sim): Teleop E-STOP latches locally without polluting unrelated host lock.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_estop_btn));
        assert!(panel.teleop.state().estop_latched);
        assert!(!whole_body::is_host_estop_latched());
        assert!(panel.root.button(&cx, ids!(rm_header_rearm_btn)).visible());
        assert_eq!(
            panel.root.button(&cx, ids!(rm_header_estop_btn)).text(),
            "■ 急停"
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        assert!(!panel.teleop.state().estop_latched);

        // Direction B: Host E-STOP latches teleop; stale epoch must NOT clear host latch,
        // and once panel observes the new epoch rearm clears cleanly.
        panel.teleop_sim_grip_held = true;
        let e1 = whole_body::trigger_host_estop("host_toolbar_test");
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        assert!(
            whole_body::is_host_estop_latched(),
            "RobotManager must not clear a host E-STOP whose epoch it has not observed"
        );
        {
            let ctx = PanelContext {
                backend: &backend,
                language: Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            };
            panel.sync(&mut cx, &ctx);
        }
        assert!(panel.teleop.state().estop_latched);
        assert!(!panel.teleop_sim_grip_held);
        assert_eq!(panel.last_host_estop_epoch, e1);
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        assert!(
            !whole_body::is_host_estop_latched(),
            "RobotManager observing the current epoch with confirmed stop should clear host latch"
        );
        {
            let ctx = PanelContext {
                backend: &backend,
                language: Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            };
            panel.sync(&mut cx, &ctx);
        }
        assert!(!panel.teleop.state().estop_latched);

        // Direction C: Leave-page guard requires explicit Stop & Leave.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_list));
        assert!(panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        assert_eq!(
            panel.root.button(&cx, ids!(rm_cancel)).text(),
            "取消离页"
        );
        assert_eq!(
            panel.root.button(&cx, ids!(rm_accept)).text(),
            "停机并离开"
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_cancel));
        assert!(!panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        assert!(panel.teleop.state().running);
        assert_eq!(
            panel.physical.tab,
            crate::physical_tab::RobotManagerTab::TeleopTest
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_list));
        click(&mut cx, &mut panel, &mut backend, ids!(rm_accept));
        assert!(!panel.teleop.state().running);
        assert_eq!(
            panel.physical.tab,
            crate::physical_tab::RobotManagerTab::UnifiedList
        );
        assert!(!panel.root.button(&cx, ids!(rm_header_estop_btn)).visible());

        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "Makepad VM errors: {errs:?}");
        });
        whole_body::clear_host_estop();
    }

    #[test]
    fn red_green_r20_start_probe_sets_in_flight_card_state_immediately() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        let _ = panel.physical.registry.upsert(
            dorobot_studio_core::fleet_registry::PhysicalRobotRecord {
                robot_id: "g1-probe-r20".into(),
                display_name: "G1 Probe".into(),
                profile_id: "unitree_g1_23dof_dex1_real".into(),
                transport: dorobot_studio_core::fleet_registry::PhysicalRobotTransport::DirectEthernet {
                    interface_name: "eth0".into(),
                    robot_ip: "192.0.2.55".into(),
                    arp_port: 8765,
                    zenoh_port: 7447,
                },
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: true,
            },
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_physical));
        panel.physical.start_probe_robot("g1-probe-r20".into());
        assert_eq!(panel.physical.probing_robot_id.as_deref(), Some("g1-probe-r20"));
        panel.rebuild_fleet_cards(&mut cx);
        let probe_btn = panel
            .fleet_probe_btns
            .iter()
            .find(|(_, id)| id == "g1-probe-r20")
            .expect("probe button for g1-probe-r20")
            .0
            .clone();
        assert!(
            probe_btn.text().contains("探测中"),
            "expected in-flight label, got: {}",
            probe_btn.text()
        );
        assert!(!probe_btn.borrow::<Button>().unwrap().enabled());
    }

    #[test]
    fn red_green_r17_real_fallback_device_not_labeled_as_sim() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut backend.state.resources,
            std::path::Path::new("relative-no-fs"),
        );
        panel.rebuild_unified_robot_cards(&mut cx, &backend.state);
        let mut texts = Vec::new();
        fn collect(w: &WidgetRef, out: &mut Vec<String>) {
            let t = w.text();
            if !t.is_empty() {
                out.push(t);
            }
            w.try_children(&mut |_, c| collect(&c, out));
        }
        collect(&panel.root.widget(&cx, ids!(rm_unified_cards)), &mut texts);
        assert!(
            texts.iter().any(|t| t == "实机模板" || t.contains("实体设备定义")),
            "expected 实机模板 badge on real fallback device, got: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("Unitree G1 23-DoF + Dex1 (Real)") && t.contains("仿真")),
            "real device must not be labeled as sim: {texts:?}"
        );
    }

    #[test]
    fn s4_rm_devices_dropdown_truncation_bound() {
        let label = dorobot_robotics_ui::truncate_display_units("Adora Nano 移动双臂 (Sim)", 24);
        assert!(
            label.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>() <= 25,
            "expected rm_devices label <= 25 display units, got: {label}"
        );
    }

    #[test]
    fn u7_hw_tools_calibration_nano_live_mirror_and_serial_card_contracts() {
        use dorobot_studio_core::api::mock::MockBackend;

        struct AllIntentRecorder {
            inner: MockBackend,
            state: RoboticsSnapshot,
            all: Vec<Intent>,
        }
        impl Backend for AllIntentRecorder {
            fn robotics(&self) -> Option<&RoboticsSnapshot> { Some(&self.state) }
            fn screen(&self) -> dorobot_studio_core::api::Screen { self.inner.screen() }
            fn library(&self) -> &dorobot_studio_core::api::LibraryState { self.inner.library() }
            fn hardware(&self) -> &dorobot_studio_core::api::HardwareState { self.inner.hardware() }
            fn record(&self) -> &dorobot_studio_core::api::RecordState { self.inner.record() }
            fn playback(&self) -> &dorobot_studio_core::api::PlaybackState { self.inner.playback() }
            fn eval(&self) -> &dorobot_studio_core::api::EvalState { self.inner.eval() }
            fn dispatch(&mut self, intent: Intent) { self.all.push(intent); }
            fn poll(&mut self) {}
        }

        let (mut cx, mut panel, mut base_backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut base_backend.state.resources,
            std::path::Path::new("relative-no-fs"),
        );

        // 1. Unified SerialUsb card must never print "Zenoh: invalid:".
        panel.physical.registry.ensure_builtin_samples();
        panel.unified_list_sig.clear();
        panel.rebuild_unified_robot_cards(&mut cx, &base_backend.state);
        let mut card_texts = Vec::new();
        fn gather(w: &WidgetRef, out: &mut Vec<String>) {
            let t = w.text();
            if !t.is_empty() { out.push(t); }
            w.try_children(&mut |_, c| gather(&c, out));
        }
        gather(&panel.root.widget(&cx, ids!(rm_unified_cards)), &mut card_texts);
        assert!(
            card_texts.iter().any(|t| t.contains("USB 串口")),
            "expected USB serial info on SO-101 sample card, got: {card_texts:?}"
        );
        assert!(
            !card_texts.iter().any(|t| t.contains("Zenoh: invalid:")),
            "SerialUsb card must not show Zenoh: invalid: error, got: {card_texts:?}"
        );

        // 2. Cross-panel calibration tab jump lands cleanly on HwTools / Calibration.
        let mut rec = AllIntentRecorder {
            inner: MockBackend::new(),
            state: base_backend.state.clone(),
            all: Vec::new(),
        };
        dorobot_studio_core::real_teleop::open_robot_hw_calibration_tab();
        let ctx = PanelContext {
            backend: &rec,
            language: Language::Chinese,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        };
        panel.sync(&mut cx, &ctx);
        assert_eq!(panel.physical.tab, crate::physical_tab::RobotManagerTab::HwTools);
        assert_eq!(panel.physical.hw_group, crate::physical_tab::HwToolsGroup::Calibration);
        assert!(panel.root.widget(&cx, ids!(rm_hw_page)).visible());
        assert!(panel.root.widget(&cx, ids!(rm_hw_calib_box)).visible());

        // 3. Calibration wizard, Rig setup, Nano base, Live Mirror & Operate intents dispatch cleanly.
        let fire = |cx: &mut Cx, p: &mut RobotManagerPanel, b: &mut AllIntentRecorder, path: &[LiveId]| {
            let uid = p.root.widget(cx, path).widget_uid();
            let a = cx.capture_actions(|cx| cx.widget_action(uid, ButtonAction::Clicked(KeyModifiers::default())));
            assert!(p.handle_actions(cx, &a, b), "expected action handled for {path:?}");
        };
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_hw_calib_advance));
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_hw_calib_restart));
        // Invalid incomplete rig must NOT dispatch CreateRig or falsely report submitted.
        panel.root.text_input(&mut cx, ids!(rm_rig_robot_type)).set_text(&mut cx, "so101_follower");
        panel.root.text_input(&mut cx, ids!(rm_rig_follower)).set_text(&mut cx, "/dev/ttyACM0");
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_rig_save_btn));
        assert!(
            !rec.all.iter().any(|i| matches!(i, Intent::CreateRig { .. })),
            "invalid rig must not dispatch CreateRig"
        );
        let invalid_status = panel.root.label(&cx, ids!(rm_hw_calib_status)).text();
        assert!(
            !invalid_status.contains("已提交") && !invalid_status.contains("已保存"),
            "invalid rig must not print success status, got: {invalid_status}"
        );
        // Valid complete rig with so101_follower alias normalizes to "so101".
        let valid_dest = std::env::temp_dir().join("rig-ds-u9");
        panel.root.text_input(&mut cx, ids!(rm_rig_leader)).set_text(&mut cx, "/dev/ttyACM1");
        panel.root.text_input(&mut cx, ids!(rm_rig_cameras)).set_text(&mut cx, "0");
        panel.root.text_input(&mut cx, ids!(rm_rig_task)).set_text(&mut cx, "pick cube");
        panel.root.text_input(&mut cx, ids!(rm_rig_dest)).set_text(&mut cx, &valid_dest.to_string_lossy());
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_rig_save_btn));

        fire(&mut cx, &mut panel, &mut rec, ids!(rm_hw_grp_nano));
        assert!(panel.root.widget(&cx, ids!(rm_hw_nano_box)).visible());
        panel.root.text_input(&mut cx, ids!(rm_nano_port_input)).set_text(&mut cx, "/dev/ttyACM9");
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_nano_connect_btn));
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_nano_bus_test_btn));
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_nano_disconnect_btn));

        fire(&mut cx, &mut panel, &mut rec, ids!(rm_hw_grp_mirror));
        assert!(panel.root.widget(&cx, ids!(rm_hw_mirror_box)).visible());
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_mirror_mode_operate));
        assert!(panel.root.widget(&cx, ids!(rm_operate_box)).visible());
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_op_sim_start));
        fire(&mut cx, &mut panel, &mut rec, ids!(rm_op_sim_stop));

        assert!(rec.all.iter().any(|i| matches!(i, Intent::WizardAdvance)));
        assert!(rec.all.iter().any(|i| matches!(i, Intent::WizardRestartStep)));
        assert!(rec.all.iter().any(|i| matches!(i, Intent::CreateRig { robot_type, .. } if robot_type == "so101")));
        assert!(rec.all.iter().any(|i| matches!(i, Intent::ConnectNanoBase { mock: false, port } if port == "/dev/ttyACM9")));
        assert!(rec.all.iter().any(|i| matches!(i, Intent::ConnectNanoBase { mock: true, .. })));
        assert!(rec.all.iter().any(|i| matches!(i, Intent::DisconnectNanoBase)));
        assert!(rec.all.iter().any(|i| matches!(i, Intent::StartSimulation)));
        assert!(rec.all.iter().any(|i| matches!(i, Intent::StopSimulation)));

        // Sync under LiveMirror + OperatePlay ensures PlayScreen & RobotView have zero VM errors.
        let ctx2 = PanelContext { backend: &rec, language: Language::Chinese, rig_editing: false, show_help: false, show_details: false, live_controls: false };
        panel.sync(&mut cx, &ctx2);
        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "Makepad VM errors in U7 HwTools: {errs:?}");
        });
    }

    #[test]
    fn u9_d01_d03_d06_d07_hw_tools_regressions() {
        // D03: rig validation & normalization
        assert_eq!(
            normalize_and_validate_rig_inputs(
                "so101_follower",
                "/dev/ttyACM0",
                "/dev/ttyACM1",
                "0,/dev/video1",
                "pick block",
                &std::env::temp_dir().join("ds").to_string_lossy(),
                true
            ),
            Ok("so101".to_string())
        );
        assert!(normalize_and_validate_rig_inputs("so100_follower", "COM3", "COM4", "0", "task", "relative/path", true).is_err());
        assert!(normalize_and_validate_rig_inputs("so101", "/dev/ttyACM0", "/dev/ttyACM0", "0", "task", &std::env::temp_dir().to_string_lossy(), false).is_err());
        assert!(normalize_and_validate_rig_inputs("so101", "/dev/ttyACM0", "/dev/ttyACM1", "head:/dev/video0", "task", &std::env::temp_dir().to_string_lossy(), true).is_err());
        assert!(normalize_and_validate_rig_inputs("so101", "/dev/ttyACM0", "/dev/ttyACM1", "0", "   ", &std::env::temp_dir().to_string_lossy(), true).is_err());

        // D07: localization helpers
        assert_eq!(localize_hw_step_title("Find port", true), "识别串口");
        assert_eq!(localize_hw_step_title("Motors", true), "舵机检查");
        assert_eq!(localize_hw_step_title("Calibrate", true), "关节标定");
        assert_eq!(localize_hw_step_title("Save profile", true), "保存配置");
        assert!(localize_hw_instruction("No serial ports found", true).contains("WAIT_DEVICE"));
        assert_eq!(localize_nano_phase("disconnected", true), "未连接");
        assert_eq!(localize_nano_phase("starting", true), "启动中");
        assert!(localize_nano_detail("Cannot start the Nano runtime: missing binary. Check the runtime installation.", true).contains("无法启动 Nano 运行时"));
        assert_eq!(localize_wf_phase("idle", true), "待机");

        // D01: SO-101 fallback URDF & wants_frame while loading + D06 PlayScreen localization
        let (mut cx, mut panel, backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        panel.physical.tab = crate::physical_tab::RobotManagerTab::HwTools;
        panel.physical.hw_group = crate::physical_tab::HwToolsGroup::Calibration;
        let ctx = PanelContext {
            backend: &backend,
            language: Language::Chinese,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        };
        panel.sync(&mut cx, &ctx);
        // Unconfigured rig clicking Start/Continue calibration shows actionable rig guidance.
        struct EmptyRigBackend {
            state: RoboticsSnapshot,
            hw: dorobot_studio_core::api::HardwareState,
            rec: dorobot_studio_core::api::RecordState,
            inner: dorobot_studio_core::api::mock::MockBackend,
        }
        impl Backend for EmptyRigBackend {
            fn robotics(&self) -> Option<&RoboticsSnapshot> { Some(&self.state) }
            fn screen(&self) -> dorobot_studio_core::api::Screen { self.inner.screen() }
            fn library(&self) -> &dorobot_studio_core::api::LibraryState { self.inner.library() }
            fn hardware(&self) -> &dorobot_studio_core::api::HardwareState { &self.hw }
            fn record(&self) -> &dorobot_studio_core::api::RecordState { &self.rec }
            fn playback(&self) -> &dorobot_studio_core::api::PlaybackState { self.inner.playback() }
            fn eval(&self) -> &dorobot_studio_core::api::EvalState { self.inner.eval() }
            fn dispatch(&mut self, _: Intent) {}
            fn poll(&mut self) {}
        }
        let mut empty_rig = EmptyRigBackend {
            state: backend.state.clone(),
            hw: dorobot_studio_core::api::HardwareState::default(),
            rec: dorobot_studio_core::api::RecordState::default(),
            inner: dorobot_studio_core::api::mock::MockBackend::new(),
        };
        let adv_uid = panel.root.widget(&cx, ids!(rm_hw_calib_advance)).widget_uid();
        let adv_a = cx.capture_actions(|cx| cx.widget_action(adv_uid, ButtonAction::Clicked(KeyModifiers::default())));
        assert!(panel.handle_actions(&mut cx, &adv_a, &mut empty_rig));
        let advance_status = panel.root.label(&cx, ids!(rm_hw_calib_status)).text();
        assert!(
            advance_status.contains("串口套件") && advance_status.contains("WAIT_DEVICE"),
            "expected actionable rig guidance when unconfigured, got: {advance_status}"
        );
        let hint = panel.root.label(&cx, ids!(rm_hw_viewport_hint)).text();
        assert!(
            hint.contains("SO-101") || panel.hw_urdf_loaded.is_some(),
            "expected SO-101 reference model fallback when hw.robot_urdf is None, hint={hint}"
        );
        if panel.hw_loader.loading() {
            assert!(panel.wants_frame(), "wants_frame must be true while hw_loader is loading");
        }
        panel.physical.hw_group = crate::physical_tab::HwToolsGroup::LiveMirror;
        panel.physical.mirror_mode = crate::physical_tab::LiveMirrorViewMode::OperatePlay;
        panel.sync(&mut cx, &ctx);
        let del_zh = panel.root.button(&cx, ids!(rm_operate_play.upper.side.side_body.btn_del)).text();
        assert_ne!(del_zh, "Exclude episode", "PlayScreen must be localized in Chinese mode");
        panel.language = Language::English;
        panel.localize(&mut cx);
        let del_en = panel.root.button(&cx, ids!(rm_operate_play.upper.side.side_body.btn_del)).text();
        assert_eq!(del_en, "Exclude episode", "PlayScreen must restore English labels");
        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "Makepad VM errors in u9 regression test: {errs:?}");
        });
    }

    #[test]
    fn u9b_d01_d06_d07_nano_isolation_passive_viewport_and_operate_localization() {
        struct NanoLeakBackend {
            state: RoboticsSnapshot,
            hw: dorobot_studio_core::api::HardwareState,
            inner: dorobot_studio_core::api::mock::MockBackend,
        }
        impl Backend for NanoLeakBackend {
            fn robotics(&self) -> Option<&RoboticsSnapshot> { Some(&self.state) }
            fn screen(&self) -> dorobot_studio_core::api::Screen { self.inner.screen() }
            fn library(&self) -> &dorobot_studio_core::api::LibraryState { self.inner.library() }
            fn hardware(&self) -> &dorobot_studio_core::api::HardwareState { &self.hw }
            fn record(&self) -> &dorobot_studio_core::api::RecordState { self.inner.record() }
            fn playback(&self) -> &dorobot_studio_core::api::PlaybackState { self.inner.playback() }
            fn eval(&self) -> &dorobot_studio_core::api::EvalState { self.inner.eval() }
            fn dispatch(&mut self, _: Intent) {}
            fn poll(&mut self) {}
        }

        let (mut cx, mut panel, base_backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        panel.physical.tab = crate::physical_tab::RobotManagerTab::HwTools;
        panel.physical.hw_group = crate::physical_tab::HwToolsGroup::Calibration;
        let nano_backend = NanoLeakBackend {
            state: base_backend.state.clone(),
            hw: dorobot_studio_core::api::HardwareState {
                nano: Some(dorobot_studio_core::api::supported::NanoState::default()),
                robot_urdf: Some((
                    PathBuf::from("data/adora_nano/adora_nano.urdf"),
                    PathBuf::from("data/adora_nano"),
                )),
                instruction: "Mobile base: forward, strafe and turn.\nArms, head and cameras are not included in this driver.".into(),
                ..Default::default()
            },
            inner: dorobot_studio_core::api::mock::MockBackend::new(),
        };
        let ctx_zh = PanelContext {
            backend: &nano_backend,
            language: Language::Chinese,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        };
        panel.sync(&mut cx, &ctx_zh);
        let inst_zh = panel.root.label(&cx, ids!(rm_hw_calib_inst)).text();
        assert!(!inst_zh.contains("Mobile base"), "Nano instruction leaked into Group 1 (ZH): {inst_zh}");
        assert!(inst_zh.contains("WAIT_DEVICE"), "Expected WAIT_DEVICE prompt in Group 1 (ZH): {inst_zh}");
        let hint_zh = panel.root.label(&cx, ids!(rm_hw_viewport_hint)).text();
        assert!(hint_zh.contains("SO-101") && !hint_zh.contains("实时镜像"), "Expected SO-101 reference hint, got: {hint_zh}");
        if let Some((urdf, assets)) = &panel.hw_urdf_loaded {
            assert!(!urdf.to_string_lossy().to_ascii_lowercase().contains("adora_nano"));
            assert!(!assets.to_string_lossy().to_ascii_lowercase().contains("adora_nano"));
        }

        // Passive viewports must ignore keyboard_controls (e.g. pressing 'A' while typing /dev/ttyACM0).
        let key_a = Event::KeyDown(KeyEvent {
            key_code: KeyCode::KeyA,
            is_repeat: false,
            modifiers: KeyModifiers::default(),
            time: 0.0,
        });
        for vp_path in [ids!(rm_hw_viewport) as &[LiveId], ids!(rm_mirror_viewport)] {
            let vp = panel.root.robot_view(&cx, vp_path);
            vp.handle_event(&mut cx, &key_a, &mut Scope::empty());
            assert!(
                !vp.borrow().unwrap().is_animating(),
                "Passive viewport {vp_path:?} must not animate on KeyCode::KeyA"
            );
        }

        // D06: OperatePlay status localization helper produces clean Chinese without English leak.
        let op_zh = localize_operate_status("Simulation setup · Start a scene, then open controls.", true);
        assert!(op_zh.contains("仿真已就绪") && !op_zh.contains("Simulation setup"), "Unexpected operate status: {op_zh}");

        // D07: EN Group 1 fit, placeholder localization & SerialUsb card wording.
        let ctx_en = PanelContext {
            backend: &nano_backend,
            language: Language::English,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        };
        panel.sync(&mut cx, &ctx_en);
        let inst_en = panel.root.label(&cx, ids!(rm_hw_calib_inst)).text();
        assert!(!inst_en.contains("Mobile base") && inst_en.contains("WAIT_DEVICE"), "Unexpected Group 1 EN instruction: {inst_en}");
        assert_eq!(panel.root.label(&cx, ids!(rm_hw_calib_title)).text(), "6-Joint Zero & Travel Calibration");
        assert_eq!(panel.root.button(&cx, ids!(rm_hw_calib_advance)).text(), "Start / Continue");
        assert!(
            panel.root.text_input(&cx, ids!(rm_list_search)).empty_text().contains("Search"),
            "Expected localized rm_list_search placeholder, got: {}",
            panel.root.text_input(&cx, ids!(rm_list_search)).empty_text()
        );
        panel.physical.registry.ensure_builtin_samples();
        panel.unified_list_sig.clear();
        panel.rebuild_unified_robot_cards(&mut cx, &base_backend.state);
        let mut texts = Vec::new();
        fn collect_all(w: &WidgetRef, out: &mut Vec<String>) {
            let t = w.text();
            if !t.is_empty() { out.push(t); }
            w.try_children(&mut |_, c| collect_all(&c, out));
        }
        collect_all(&panel.root.widget(&cx, ids!(rm_unified_cards)), &mut texts);
        assert!(texts.iter().any(|t| t.contains("USB Serial") && t.contains("Follower")), "Expected EN SerialUsb text, got: {texts:?}");
        assert!(!texts.iter().any(|t| t.contains("USB 串口") || t.contains("从臂")), "Unexpected CN leak in EN SerialUsb card: {texts:?}");

        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "Makepad VM errors in u9b regression test: {errs:?}");
        });
    }

    #[test]
    fn red_green_v181_p1_2_3_tab_underline_no_back_btn_and_f12_rearm() {
        use dorobot_studio_core::whole_body;

        let _estop_guard = RmEstopTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        {
            let ctx = PanelContext {
                backend: &backend,
                language: Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            };
            panel.sync(&mut cx, &ctx);
        }
        assert!(!panel.root.widget(&cx, ids!(rm_back_to_list)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_header_estop_divider)).visible());
        assert_eq!(
            panel
                .root
                .widget(&cx, ids!(rm_title))
                .borrow::<Label>()
                .unwrap()
                .walk
                .width,
            Size::fit()
        );

        panel.physical.tab = crate::physical_tab::RobotManagerTab::HwTools;
        {
            let ctx = PanelContext {
                backend: &backend,
                language: Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            };
            panel.sync(&mut cx, &ctx);
        }
        assert!(
            !panel.root.widget(&cx, ids!(rm_back_to_list)).visible(),
            "rm_back_to_list must stay hidden on HwTools"
        );

        // Simulate F12 global hotkey stop: stops active teleop (running=false) and latches host_hotkey_estop.
        panel.physical.tab = crate::physical_tab::RobotManagerTab::TeleopTest;
        panel.start_teleop_test(&mut cx, false, 0);
        whole_body::trigger_host_estop("host_hotkey_estop");
        panel.stop_active_control(&mut cx, &mut backend);
        {
            let ctx = PanelContext {
                backend: &backend,
                language: Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            };
            panel.sync(&mut cx, &ctx);
        }
        assert!(!panel.teleop.state().running);
        assert!(
            !panel.root.button(&cx, ids!(rm_header_estop_btn)).visible(),
            "E-STOP button must hide once stopped"
        );
        assert!(
            panel.root.button(&cx, ids!(rm_header_rearm_btn)).visible(),
            "Rearm button must remain visible after F12 hotkey latch"
        );
        assert!(
            panel.root.widget(&cx, ids!(rm_header_estop_divider)).visible(),
            "Divider must show when Rearm is visible"
        );

        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        assert!(!whole_body::is_host_estop_latched());
        assert!(!panel.teleop.state().estop_latched);
        assert!(!panel.root.button(&cx, ids!(rm_header_rearm_btn)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_header_estop_divider)).visible());

        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "Makepad VM errors in v181 test: {errs:?}");
        });
    }

    #[test]
    fn red_green_v182_p1_5_inactive_nano_never_locks_estop_or_leave_guard() {
        use dorobot_studio_core::api::{
            mock::MockBackend, supported::NanoState, EvalState, HardwareState, LibraryState,
            PlaybackState, RecordState, Screen,
        };
        struct NanoBackend {
            inner: MockBackend,
            hw: HardwareState,
            robotics: RoboticsSnapshot,
            intents: Vec<Intent>,
        }
        impl Backend for NanoBackend {
            fn screen(&self) -> Screen { self.inner.screen() }
            fn library(&self) -> &LibraryState { self.inner.library() }
            fn hardware(&self) -> &HardwareState { &self.hw }
            fn record(&self) -> &RecordState { self.inner.record() }
            fn playback(&self) -> &PlaybackState { self.inner.playback() }
            fn eval(&self) -> &EvalState { self.inner.eval() }
            fn robotics(&self) -> Option<&RoboticsSnapshot> { Some(&self.robotics) }
            fn dispatch(&mut self, intent: Intent) {
                self.intents.push(intent);
            }
        }
        let _estop_guard = RmEstopTestGuard::acquire();
        dorobot_studio_core::whole_body::clear_host_estop();
        let (mut cx, mut panel, _rec) = setup();
        panel.language = Language::Chinese;
        panel.physical.tab = crate::physical_tab::RobotManagerTab::HwTools;
        let mut backend = NanoBackend {
            inner: MockBackend::new(),
            hw: HardwareState {
                nano: Some(NanoState {
                    active: false,
                    mock: true,
                    phase: "failed".into(),
                    detail: "os error 2".into(),
                    command_ticks: [0; 3],
                    acks: 0,
                }),
                ..HardwareState::default()
            },
            robotics: RoboticsSnapshot::default(),
            intents: Vec::new(),
        };
        let click_id = |cx: &mut Cx, panel: &mut RobotManagerPanel, b: &mut NanoBackend, id: &[LiveId]| {
            let uid = panel.root.widget(cx, id).widget_uid();
            let act = cx.capture_actions(|cx| {
                cx.widget_action(uid, ButtonAction::Clicked(KeyModifiers::default()));
            });
            panel.handle_actions(cx, &act, b);
        };
        panel.sync_header_estop(&mut cx, &backend);
        assert!(
            panel.active_control_reason(&backend).is_none(),
            "inactive Nano state must not lock active_control_reason"
        );
        assert!(
            !panel.root.button(&cx, ids!(rm_header_estop_btn)).visible(),
            "inactive Nano state must not show E-STOP button"
        );
        click_id(&mut cx, &mut panel, &mut backend, ids!(rm_tab_list));
        assert!(
            !panel.root.modal(&cx, ids!(rm_confirm)).is_open(),
            "inactive Nano state must not open leave-page guard"
        );
        assert_eq!(panel.physical.tab, crate::physical_tab::RobotManagerTab::UnifiedList);

        // Now mark Nano active: E-STOP & leave-page guard must engage and Stop & Leave dispatches DisconnectNanoBase.
        panel.physical.tab = crate::physical_tab::RobotManagerTab::HwTools;
        backend.hw.nano.as_mut().unwrap().active = true;
        backend.intents.clear();
        panel.sync_header_estop(&mut cx, &backend);
        assert!(panel.active_control_reason(&backend).is_some());
        assert!(panel.root.button(&cx, ids!(rm_header_estop_btn)).visible());
        click_id(&mut cx, &mut panel, &mut backend, ids!(rm_tab_list));
        assert!(panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        click_id(&mut cx, &mut panel, &mut backend, ids!(rm_accept));
        assert!(
            backend
                .intents
                .iter()
                .any(|i| matches!(i, Intent::DisconnectNanoBase)),
            "Stop & Leave on active Nano must dispatch DisconnectNanoBase"
        );
    }

    #[test]
    fn red_green_v19_estop_minimal_unwind_preserves_state_hides_red_btn_and_allows_direct_leave() {
        let _estop_guard = RmEstopTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();

        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_teleop));
        panel.start_teleop_test(&mut cx, false, 0);
        let prev_status = panel.teleop.state().status.clone();
        panel.sync_header_estop(&mut cx, &backend);
        assert!(panel.root.button(&cx, ids!(rm_header_estop_btn)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_header_estop_badge)).visible());

        // Minimal-unwind E-STOP: hides red button immediately, keeps teleop status/pose observable,
        // shows amber badge + Resume, and allows direct tab leave with zero modal.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_estop_btn));
        assert!(panel.teleop.state().estop_latched);
        assert!(!panel.teleop.state().grip_active);
        assert!(!panel.teleop.state().pose.left_grip_held);
        assert!(!panel.teleop.state().pose.right_grip_held);
        assert!(panel.teleop.state().status.contains("已急停"));
        assert!(!prev_status.is_empty());
        assert!(
            !panel.root.button(&cx, ids!(rm_header_estop_btn)).visible(),
            "Red E-STOP button must hide once halted (not act as toggle)"
        );
        assert!(
            panel.root.widget(&cx, ids!(rm_header_estop_badge)).visible(),
            "Read-only amber E-STOP badge must appear after halt"
        );
        assert!(panel.root.button(&cx, ids!(rm_header_rearm_btn)).visible());
        assert_eq!(
            panel.root.button(&cx, ids!(rm_header_rearm_btn)).text(),
            "恢复待命"
        );
        assert!(
            panel.active_control_reason(&backend).is_none(),
            "Halted teleop must not block leaving the page"
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_list));
        assert!(
            !panel.root.modal(&cx, ids!(rm_confirm)).is_open(),
            "Leaving after E-STOP must succeed directly without modal"
        );
        assert_eq!(
            panel.physical.tab,
            crate::physical_tab::RobotManagerTab::UnifiedList
        );

        // Manual Stop also clears halt latch and allows direct leave without modal.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_teleop));
        panel.start_teleop_test(&mut cx, false, 0);
        panel.sync_header_estop(&mut cx, &backend);
        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_stop_btn));
        panel.sync_header_estop(&mut cx, &backend);
        assert!(!panel.teleop.state().estop_latched);
        assert!(!panel.root.button(&cx, ids!(rm_header_estop_btn)).visible());
        assert!(panel.active_control_reason(&backend).is_none());
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_list));
        assert!(!panel.root.modal(&cx, ids!(rm_confirm)).is_open());
    }

    #[test]
    fn red_green_v19_robot_wizard_model_list_tailors_fields_without_cross_talk() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical = crate::physical_tab::PhysicalTabState::default();

        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_physical));
        click(&mut cx, &mut panel, &mut backend, ids!(rm_phys_btn_register));
        assert!(panel.wizard_open);
        assert_eq!(panel.wizard_step, 1);
        assert!(panel.root.widget(&cx, ids!(rm_wizard_step1_box)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_wizard_step2_box)).visible());
        for preset_btn in [
            ids!(rm_wiz_preset_g1) as &[LiveId],
            ids!(rm_wiz_preset_so101),
            ids!(rm_wiz_preset_so100),
            ids!(rm_wiz_preset_nano),
            ids!(rm_wiz_preset_custom),
        ] {
            assert!(!panel.root.button(&cx, preset_btn).text().is_empty());
        }

        // G1 shows network + MAC + dynamic single-meaning labels, hides serial controls.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_wiz_preset_g1));
        assert_eq!(panel.wizard_step, 2);
        assert!(panel.root.widget(&cx, ids!(rm_onboard_transport_row)).visible());
        assert!(panel.root.widget(&cx, ids!(rm_onboard_net_group)).visible());
        assert!(panel.root.widget(&cx, ids!(rm_onboard_mac_group)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_phys_serial_group)).visible());
        assert!(!panel.root.widget(&cx, ids!(rm_onboard_profile_row)).visible());
        assert!(!panel.root.label(&cx, ids!(rm_onboard_label_a)).text().is_empty());
        assert!(!panel.root.label(&cx, ids!(rm_onboard_label_b)).text().is_empty());
        assert!(panel.root.label(&cx, ids!(rm_onboard_source_help)).text().contains("从哪找"));

        // Serial robots hide network/MAC/Zenoh/transport picker and show ONLY USB serial fields.
        for preset_btn in [
            ids!(rm_wiz_preset_so101) as &[LiveId],
            ids!(rm_wiz_preset_so100),
            ids!(rm_wiz_preset_nano),
        ] {
            click(&mut cx, &mut panel, &mut backend, ids!(rm_wizard_back_step1));
            click(&mut cx, &mut panel, &mut backend, preset_btn);
            assert!(!panel.root.widget(&cx, ids!(rm_onboard_transport_row)).visible());
            assert!(!panel.root.widget(&cx, ids!(rm_onboard_net_group)).visible());
            assert!(!panel.root.widget(&cx, ids!(rm_onboard_mac_group)).visible());
            assert!(!panel.root.widget(&cx, ids!(rm_onboard_effective_endpoint)).visible());
            assert!(panel.root.widget(&cx, ids!(rm_phys_serial_group)).visible());
        }

        // Custom reveals manual profile ID input.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_wizard_back_step1));
        click(&mut cx, &mut panel, &mut backend, ids!(rm_wiz_preset_custom));
        assert!(panel.root.widget(&cx, ids!(rm_onboard_profile_row)).visible());
    }

    #[test]
    fn red_green_v191_wizard_opaque_shader_en_i18n_and_phys_inspector_pointer_click() {
        let _estop_guard = RmEstopTestGuard::acquire();
        use makepad_draw::cx_draw::CxDraw;
        use event::{MouseButton, MouseDownEvent, MouseUpEvent};
        struct Target {
            pass: DrawPass,
            draw_list: DrawList2d,
            overlay: Overlay,
        }
        impl Target {
            fn new(cx: &mut Cx) -> Self {
                Self {
                    pass: DrawPass::new(cx),
                    draw_list: DrawList2d::new(cx),
                    overlay: cx.with_vm(Overlay::script_new),
                }
            }
            fn draw(&mut self, cx: &mut Cx, root: &WidgetRef) {
                let size = dvec2(1920.0, 1080.0);
                self.pass.set_size(cx, size);
                let event = DrawEvent::default();
                let mut draw = CxDraw::new(cx, &event);
                let mut cx2d = Cx2d::new(&mut draw);
                cx2d.begin_pass(&self.pass, None);
                self.draw_list.begin_always(&mut cx2d);
                self.overlay.begin(&mut cx2d);
                cx2d.begin_root_turtle(size, Layout::flow_down());
                root.draw_all(&mut cx2d, &mut Scope::empty());
                cx2d.end_pass_sized_turtle();
                self.overlay.end(&mut cx2d);
                self.draw_list.end(&mut cx2d);
                cx2d.end_pass(&self.pass);
            }
        }
        fn pointer_click(
            cx: &mut Cx,
            panel: &mut RobotManagerPanel,
            backend: &mut Recorder,
            abs: DVec2,
            t: f64,
        ) {
            use makepad_platform::studio::{
                RemoteKeyModifiers, RemoteMouseUp, StudioToApp,
            };
            let win = CxWindowPool::id_zero();
            cx.fingers.first_mouse_button = Some((MouseButton::PRIMARY, win));
            let down = Event::MouseDown(MouseDownEvent {
                abs,
                button: MouseButton::PRIMARY,
                window_id: win,
                modifiers: KeyModifiers::default(),
                handled: Default::default(),
                time: t,
            });
            let up = Event::MouseUp(MouseUpEvent {
                abs,
                button: MouseButton::PRIMARY,
                window_id: win,
                modifiers: KeyModifiers::default(),
                time: t + 0.1,
            });
            let _down_actions = cx.capture_actions(|cx| {
                panel.root.handle_event(cx, &down, &mut Scope::empty());
            });
            let up_actions = cx.capture_actions(|cx| {
                panel.root.handle_event(cx, &up, &mut Scope::empty());
            });
            let release = StudioToApp::MouseUp(RemoteMouseUp {
                time: t + 0.1,
                button_raw_bits: MouseButton::PRIMARY.bits(),
                x: abs.x,
                y: abs.y,
                modifiers: RemoteKeyModifiers::default(),
            });
            cx.dispatch_studio_msg(release, win, dvec2(0.0, 0.0));
            assert!(
                panel.handle_actions(cx, &up_actions, backend),
                "pointer click at {abs:?} was not handled"
            );
        }
        fn has_cjk(s: &str) -> bool {
            s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
        }
        fn collect_texts(w: &WidgetRef, out: &mut Vec<String>) {
            let t = w.text();
            if !t.is_empty() {
                out.push(t);
            }
            w.try_children(&mut |_, c| collect_texts(&c, out));
        }

        // 1. Opaque rounded card shaders on both rm_confirm and rm_wizard_modal.
        let src = include_str!("panel.rs");
        for marker in ["rm_confirm:=Modal{", "rm_wizard_modal:=Modal{"] {
            let start = src.find(marker).expect(marker);
            let slice = &src[start..start + 420];
            assert!(slice.contains("color:uniform("), "{marker} missing color:uniform");
            assert!(slice.contains("border_color:uniform("), "{marker} missing border_color:uniform");
            assert!(slice.contains("sdf.fill_keep("), "{marker} missing sdf.fill_keep pixel shader");
        }

        let (mut cx, mut panel, mut backend) = setup();
        let mut target = Target::new(&mut cx);
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        let _ = panel.physical.registry.upsert(
            dorobot_studio_core::fleet_registry::PhysicalRobotRecord {
                robot_id: "g1-v191-ptr".into(),
                display_name: "G1 Lab 1".into(),
                profile_id: "unitree_g1_23dof_dex1_real".into(),
                transport: dorobot_studio_core::fleet_registry::PhysicalRobotTransport::DirectEthernet {
                    interface_name: "eth0".into(),
                    robot_ip: "192.168.123.164".into(),
                    arp_port: 8765,
                    zenoh_port: 7447,
                },
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: false,
            },
        );
        panel.language = Language::Chinese;
        panel.localize(&mut cx);
        style::theme(&mut cx, &panel.root, &mut panel.theme);
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));

        // 2. Wizard Step 1 & Step 2 geometry fits cleanly inside 820x780 modal on 1920x1080.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_physical));
        click(&mut cx, &mut panel, &mut backend, ids!(rm_phys_btn_register));
        target.draw(&mut cx, &panel.root);
        let modal_rect = panel.root.widget(&cx, ids!(rm_wizard_modal.content)).area().clipped_rect(&cx);
        assert!(modal_rect.size.x >= 780.0 && modal_rect.size.x <= 840.0, "modal width unexpected: {modal_rect:?}");
        assert!(modal_rect.size.y > 100.0 && modal_rect.size.y <= 785.0, "modal height unexpected: {modal_rect:?}");

        for preset_btn in [ids!(rm_wiz_preset_g1) as &[LiveId], ids!(rm_wiz_preset_so101)] {
            click(&mut cx, &mut panel, &mut backend, preset_btn);
            target.draw(&mut cx, &panel.root);
            let mrect = panel.root.widget(&cx, ids!(rm_wizard_modal.content)).area().clipped_rect(&cx);
            let srect = panel.root.widget(&cx, ids!(rm_onboard_save_btn)).area().clipped_rect(&cx);
            assert!(srect.size.y >= 24.0, "save btn rect invalid for {preset_btn:?}: {srect:?}");
            assert!(
                srect.pos.y + srect.size.y <= mrect.pos.y + mrect.size.y + 1.0,
                "save btn clipped below modal for {preset_btn:?}: save={srect:?} modal={mrect:?}"
            );
            click(&mut cx, &mut panel, &mut backend, ids!(rm_wizard_back_step1));
        }

        // 3. EN localization: zero CJK in Physical header/buttons, Wizard Step 1 & Step 2, and Teleop Test.
        panel.language = Language::English;
        panel.localize(&mut cx);
        panel.sync_physical_tab(&mut cx);
        for wid in [
            ids!(rm_phys_header_title) as &[LiveId],
            ids!(rm_discovered_caption),
            ids!(rm_phys_btn_register),
            ids!(rm_btn_telemetry_toggle),
            ids!(rm_btn_scout_zenoh),
            ids!(rm_btn_doctor_tier0),
            ids!(rm_btn_doctor_tier1),
            ids!(rm_wizard_title),
            ids!(rm_wiz_step1_hint),
            ids!(rm_wiz_preset_g1),
            ids!(rm_wiz_preset_so101),
            ids!(rm_wiz_preset_so100),
            ids!(rm_wiz_preset_nano),
            ids!(rm_wiz_preset_custom),
        ] {
            let txt = panel.root.widget(&cx, wid).text();
            assert!(!has_cjk(&txt), "CJK leaked in EN widget {wid:?}: {txt}");
        }
        click(&mut cx, &mut panel, &mut backend, ids!(rm_wiz_preset_g1));
        panel.sync_physical_tab(&mut cx);
        for wid in [
            ids!(rm_wizard_back_step1) as &[LiveId],
            ids!(rm_wizard_preset_summary),
            ids!(rm_wiz_name_lbl),
            ids!(rm_wiz_transport_lbl),
            ids!(rm_onboard_source_help),
            ids!(rm_wizard_scout_btn),
            ids!(rm_onboard_label_a),
            ids!(rm_onboard_label_b),
            ids!(rm_onboard_effective_endpoint),
            ids!(rm_wiz_mac_lbl),
            ids!(rm_onboard_mac_confirm_chk),
            ids!(rm_onboard_save_btn),
        ] {
            let txt = panel.root.widget(&cx, wid).text();
            assert!(!has_cjk(&txt), "CJK leaked in EN G1 wizard {wid:?}: {txt}");
        }
        click(&mut cx, &mut panel, &mut backend, ids!(rm_wizard_back_step1));
        click(&mut cx, &mut panel, &mut backend, ids!(rm_wiz_preset_so101));
        panel.sync_physical_tab(&mut cx);
        for wid in [
            ids!(rm_phys_scan_ports_btn) as &[LiveId],
            ids!(rm_wiz_follower_lbl),
            ids!(rm_wiz_leader_lbl),
            ids!(rm_wiz_calib_lbl),
            ids!(rm_wiz_baud_lbl),
            ids!(rm_wiz_serial_caption),
        ] {
            let txt = panel.root.widget(&cx, wid).text();
            assert!(!has_cjk(&txt), "CJK leaked in EN SO-101 wizard {wid:?}: {txt}");
        }
        click(&mut cx, &mut panel, &mut backend, ids!(rm_wizard_close));

        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_teleop));
        panel.start_teleop_test(&mut cx, false, 0);
        panel.sync_teleop_tab(&mut cx);
        let mut teleop_texts = Vec::new();
        collect_texts(&panel.root.widget(&cx, ids!(rm_teleop_page)), &mut teleop_texts);
        for t in &teleop_texts {
            assert!(!has_cjk(t), "CJK leaked in EN Teleop (active): {t}");
        }
        panel.trigger_estop_one_shot(&mut cx, &mut backend);
        panel.sync_teleop_tab(&mut cx);
        let mut halted_texts = Vec::new();
        collect_texts(&panel.root.widget(&cx, ids!(rm_teleop_page)), &mut halted_texts);
        for t in &halted_texts {
            assert!(!has_cjk(t), "CJK leaked in EN Teleop (halted): {t}");
        }
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_stop_btn));

        // 4. Real OS-style pointer click opens & closes rm_phys_inspector on Physical Fleet card.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_tab_physical));
        panel.physical.selected_robot_id = None;
        panel.fleet_cards_sig.clear();
        panel.rebuild_fleet_cards(&mut cx);
        panel.rebuild_phys_inspector(&mut cx);
        target.draw(&mut cx, &panel.root);
        assert!(!panel.root.widget(&cx, ids!(rm_phys_inspector)).visible());
        let sel_rect = panel.fleet_select_btns[0].0.area().clipped_rect(&cx);
        assert!(sel_rect.size.x > 40.0 && sel_rect.size.y >= 24.0, "fleet inspect btn rect: {sel_rect:?}");
        pointer_click(&mut cx, &mut panel, &mut backend, sel_rect.pos + sel_rect.size * 0.5, 1.0);
        assert!(panel.root.widget(&cx, ids!(rm_phys_inspector)).visible(), "rm_phys_inspector must open on pointer click");
        target.draw(&mut cx, &panel.root);
        let close_btn = panel.phys_insp_close_btn.clone().expect("phys insp close btn");
        let close_rect = close_btn.area().clipped_rect(&cx);
        assert!(close_rect.size.x >= 20.0 && close_rect.size.y >= 20.0, "phys close rect: {close_rect:?}");
        pointer_click(&mut cx, &mut panel, &mut backend, close_rect.pos + close_rect.size * 0.5, 2.0);
        assert!(!panel.root.widget(&cx, ids!(rm_phys_inspector)).visible(), "rm_phys_inspector must close on X pointer click");
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn v20_web_grid_kpi_joint_sliders_ref_blocked_and_qc3_localization() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.localize(&mut cx);
        panel.physical = crate::physical_tab::PhysicalTabState::default();
        panel.physical.registry.ensure_builtin_samples();
        let snap = backend.state.clone();

        // 1. KPI strip has 1 row with 4 equal columns; unified cards grid uses balanced 2-col rows.
        panel.rm_kpi_strip_sig.clear();
        panel.unified_list_sig.clear();
        panel.rebuild_unified_robot_cards(&mut cx, &snap);
        let mut kpi_rows = 0usize;
        let mut kpi_cols = 0usize;
        panel.root.widget(&cx, ids!(rm_kpi_strip)).try_children(&mut |_, r| {
            kpi_rows += 1;
            r.try_children(&mut |_, _| kpi_cols += 1);
        });
        assert_eq!((kpi_rows, kpi_cols), (1, 4), "rm_kpi_strip must be a 4-column single row");
        let mut card_rows = 0usize;
        let mut card_row_cols = Vec::new();
        panel.root.widget(&cx, ids!(rm_unified_cards)).try_children(&mut |_, r| {
            card_rows += 1;
            let mut c = 0usize;
            r.try_children(&mut |_, _| c += 1);
            card_row_cols.push(c);
        });
        assert!(card_rows >= 1);
        assert!(card_row_cols.iter().all(|&c| c == 2), "all unified rows must have 2 cols: {card_row_cols:?}");

        // 2. QC-3: Chinese localization for Tier-0 doctor & missing Nano binary os error 2.
        assert_eq!(localize_physical_status("Tier-0 read-only doctor completed", true), "Tier-0 只读健康体检已完成");
        assert_eq!(localize_physical_status("Tier-0 doctor reported issues", true), "Tier-0 只读体检发现待处理项");
        let nano_err = localize_nano_detail(
            "Cannot start the Nano runtime: No such file or directory (os error 2). Check the runtime installation.",
            true,
        );
        assert!(nano_err.contains("无法启动 Nano 运行时") && nano_err.contains("未检测到本机可执行文件"));
        assert!(!nano_err.contains("os error 2"));

        // 3. Interactive J1 slider updates hw_calib_joint_deg[0] and preview label.
        panel.physical.tab = crate::physical_tab::RobotManagerTab::HwTools;
        panel.physical.hw_group = crate::physical_tab::HwToolsGroup::Calibration;
        let s0_uid = panel.root.widget(&cx, ids!(rm_hw_joint_slider_0)).widget_uid();
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(s0_uid, SliderAction::Slide(35.0));
        });
        assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
        assert!((panel.hw_calib_joint_deg[0] - 35.0).abs() < 0.01);
        assert!(panel.root.label(&cx, ids!(rm_hw_joint_0)).text().contains("35°"));

        // 4. Reference-blocked deletion modal lists downstream blockers and disables rm_accept.
        panel.open_ref_blocked_modal(
            &mut cx,
            "g1-dex1-sim-device@1",
            vec![(
                "[场景] G1 Demo Scene (g1-scene@1)".into(),
                RmBlockerJump::Plugin("robotics_scene_lab"),
            )],
        );
        assert!(panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        assert!(panel.root.widget(&cx, ids!(rm_ref_blocked_list)).visible());
        assert!(!panel.root.button(&cx, ids!(rm_accept)).visible());
        assert_eq!(panel.rm_ref_blocked_btns.len(), 1);
        click(&mut cx, &mut panel, &mut backend, ids!(rm_cancel));
        assert!(!panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn red_green_v202_carbon_ref_blocked_device_jump_task_blocker_and_calib_restart() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.localize(&mut cx);
        let mut snap = backend.state.clone();
        snap.resources = dorobot_studio_core::api::robotics::ResourceStore::default();
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(&mut snap.resources);
        let dev_ref = snap
            .resources
            .devices
            .values()
            .next()
            .unwrap()
            .meta
            .reference
            .clone();
        // Sonnet P1-1: Physical robot referenced via DeviceDefinition.configuration["physical_device_id"]
        // must cascade to [设备配置], [场景], and [任务] blockers!
        if let Some(dev) = snap.resources.devices.get_mut(&dev_ref.key()) {
            dev.configuration["physical_device_id"] = serde_json::json!("phys-robot-42");
        }
        let phys_blockers = collect_robot_downstream_refs(&snap, None, Some("phys-robot-42"), true);
        assert!(
            phys_blockers.iter().any(|(d, _)| d.starts_with("[设备配置]")),
            "physical robot bound via physical_device_id must flag [设备配置]: {phys_blockers:?}"
        );
        backend.state = snap;

        // P1-6: Clicking [设备配置] jump switches to Models, selects device, and resets rm_cancel text.
        panel.open_ref_blocked_modal(
            &mut cx,
            "test-asset@1",
            vec![(
                format!("[设备配置] Device ({})", dev_ref.key()),
                RmBlockerJump::Device(dev_ref.clone()),
            )],
        );
        assert_eq!(panel.root.button(&cx, ids!(rm_cancel)).text(), "我知道了");
        let jump_uid = panel.rm_ref_blocked_btns[0].0.widget_uid();
        let jump_actions = cx.capture_actions(|cx| {
            cx.widget_action(jump_uid, ButtonAction::Clicked(KeyModifiers::default()));
        });
        assert!(panel.handle_actions(&mut cx, &jump_actions, &mut backend));
        assert!(!panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        assert_eq!(panel.physical.tab, crate::physical_tab::RobotManagerTab::Models);
        assert_eq!(panel.selected_device, Some(dev_ref));
        assert_eq!(panel.root.button(&cx, ids!(rm_cancel)).text(), "取消");

        // P2-1: Restarting calibration resets hw_calib_joint_deg to 0.
        panel.hw_calib_joint_deg[0] = 35.0;
        click(&mut cx, &mut panel, &mut backend, ids!(rm_hw_calib_restart));
        assert_eq!(panel.hw_calib_joint_deg, [0.0; 6]);
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn red_green_v201_subnav_isolation_rig_i18n_and_models_fallback_devices() {
        let (mut cx, mut panel, mut backend) = setup();
        // 1. Sub-nav command queue isolation + active_sub_idx alignment.
        for pid in ["robot_manager", "robotics_scene_lab", "robotics_training_lab", "robotics_assembly_lab"] {
            let _ = dorobot_robotics_ui::take_sidebar_sub_nav_commands_for(pid);
        }
        dorobot_robotics_ui::push_sidebar_sub_nav_command(
            dorobot_robotics_ui::SidebarSubNavCommand::TrainingTab(1),
        );
        dorobot_robotics_ui::push_sidebar_sub_nav_command(
            dorobot_robotics_ui::SidebarSubNavCommand::RobotTab(4),
        );
        {
            let ctx = PanelContext {
                backend: &backend,
                language: Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            };
            panel.sync(&mut cx, &ctx);
        }
        assert_eq!(panel.physical.tab, crate::physical_tab::RobotManagerTab::HwTools);
        assert_eq!(
            dorobot_robotics_ui::current_host_sub_nav_for("robot_manager").active_sub_idx,
            2,
            "HwTools must map to sidebar subnav idx 2"
        );
        let leftover = dorobot_robotics_ui::take_sidebar_sub_nav_commands_for("robotics_training_lab");
        assert_eq!(
            leftover,
            vec![dorobot_robotics_ui::SidebarSubNavCommand::TrainingTab(1)],
            "robot_manager sync() must not steal TrainingTab(1)"
        );
        dorobot_robotics_ui::push_sidebar_sub_nav_command(
            dorobot_robotics_ui::SidebarSubNavCommand::RobotTab(3),
        );
        {
            let ctx = PanelContext {
                backend: &backend,
                language: Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            };
            panel.sync(&mut cx, &ctx);
        }
        assert_eq!(panel.physical.tab, crate::physical_tab::RobotManagerTab::TeleopTest);
        assert_eq!(
            dorobot_robotics_ui::current_host_sub_nav_for("robot_manager").active_sub_idx,
            3,
            "TeleopTest must map to sidebar subnav idx 3"
        );

        // 2. Rig JSON load button & placeholder localize cleanly in English.
        panel.language = Language::English;
        panel.localize(&mut cx);
        assert_eq!(
            panel.root.button(&cx, ids!(rm_rig_load_btn)).text(),
            "Load Existing Rig JSON…"
        );
        assert_eq!(
            panel.root.text_input(&cx, ids!(rm_rig_load_path)).empty_text(),
            "Rig JSON path"
        );

        // 3. Models tab renders fallback seeded device rows when robot_assets is empty.
        let mut snap = backend.state.clone();
        snap.resources = dorobot_studio_core::api::robotics::ResourceStore::default();
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(&mut snap.resources);
        snap.resources.robot_assets.clear();
        assert!(snap.resources.devices.len() >= 2);
        panel.list_signature.clear();
        panel.lists(&mut cx, &snap);
        assert_eq!(
            panel.fallback_device_rows.len(),
            snap.resources.devices.len(),
            "rm_assets must show fallback rows for seeded devices without robot_assets"
        );
        backend.state = snap;
        let _ = &backend;
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn red_green_v203_teleop_start_blocked_and_modal_reported_on_host_estop() {
        use dorobot_studio_core::whole_body;
        let _estop_guard = RmEstopTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup();
        panel.physical.tab = crate::physical_tab::RobotManagerTab::TeleopTest;
        whole_body::trigger_host_estop("host_hotkey_estop");
        {
            let ctx = PanelContext {
                backend: &backend,
                language: Language::Chinese,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            };
            panel.sync(&mut cx, &ctx);
        }
        assert!(
            !panel
                .root
                .widget(&cx, ids!(rm_teleop_start_btn))
                .borrow::<Button>()
                .unwrap()
                .enabled(),
            "rm_teleop_start_btn must be disabled while host E-STOP is latched"
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_start_btn));
        assert!(
            !panel.teleop.state().running,
            "clicking rm_teleop_start_btn must NOT start teleop while host E-STOP is latched"
        );
        whole_body::clear_host_estop();
        assert!(!panel.has_open_modal(&cx));
        panel.root.modal(&cx, ids!(rm_confirm)).open(&mut cx);
        assert!(panel.has_open_modal(&cx));
        panel.root.modal(&cx, ids!(rm_confirm)).close(&mut cx);
        assert!(!panel.has_open_modal(&cx));
    }

    #[test]
    fn red_green_pr142_robot_manager_rearm_respects_workspace_unconfirmed_stop_and_leave_never_clears_host_estop() {
        use dorobot_studio_core::whole_body;
        struct ResetSharedRealCaptureGuard;
        impl Drop for ResetSharedRealCaptureGuard {
            fn drop(&mut self) {
                let shared = dorobot_robotics_ui::plugin_runtime::shared();
                let mut rt = shared.lock().unwrap_or_else(|e| e.into_inner());
                rt.real_capture = Default::default();
                whole_body::clear_host_estop();
            }
        }
        let _estop_guard = RmEstopTestGuard::acquire();
        let _rt_guard = ResetSharedRealCaptureGuard;
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical.tab = crate::physical_tab::RobotManagerTab::TeleopTest;
        panel.start_teleop_test(&mut cx, false, 0);

        // 1. Trigger robot_manager_teleop host E-STOP: normal Stop and tab Leave MUST NOT clear it.
        let _ = whole_body::trigger_host_estop("robot_manager_teleop");
        panel.teleop.trigger_estop();
        click(&mut cx, &mut panel, &mut backend, ids!(rm_teleop_stop_btn));
        assert!(
            whole_body::is_host_estop_latched(),
            "normal Stop button must never clear latched host E-STOP"
        );
        panel.apply_pending_leave(
            &mut cx,
            backend.robotics(),
            RmPendingLeave::Tab(crate::physical_tab::RobotManagerTab::UnifiedList),
        );
        assert!(
            whole_body::is_host_estop_latched(),
            "leaving TeleopTest tab must never clear latched host E-STOP"
        );

        // 2. Host hotkey E-STOP while workspace real_capture stop is pending/unconfirmed:
        //    clicking rm_header_rearm_btn MUST keep host E-STOP latched!
        let e_unconf = whole_body::trigger_host_estop("host_hotkey_estop");
        panel.last_host_estop_epoch = e_unconf;
        {
            let shared = dorobot_robotics_ui::plugin_runtime::shared();
            let mut rt = shared.lock().unwrap_or_else(|e| e.into_inner());
            let _ = rt.real_capture.emergency_stop(std::time::Instant::now());
        }
        panel.sync_header_estop(&mut cx, &backend);
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        assert!(
            whole_body::is_host_estop_latched(),
            "robot-manager rearm must not bypass unconfirmed real-capture stop"
        );
        assert!(
            panel
                .root
                .label(&cx, ids!(rm_teleop_status_card))
                .text()
                .contains("E_STOP_UNCONFIRMED"),
            "sync_teleop_tab must preserve rearm rejection feedback, got: {}",
            panel.root.label(&cx, ids!(rm_teleop_status_card)).text()
        );
    }

    #[test]
    fn red_green_pr142_fu_panel_rearm_uses_observed_epoch_and_no_reason_bypass() {
        use dorobot_studio_core::whole_body;
        let _estop_guard = RmEstopTestGuard::acquire();
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical.tab = crate::physical_tab::RobotManagerTab::TeleopTest;

        // Reason "workspace_estop" (not robot_manager_teleop/host_hotkey_estop) still displays
        // Resume and routes through request_authorized_host_rearm using panel's observed epoch.
        let prev_phys_status = "physical_robots.json 读取失败，已锁定写入以保护原文件".to_string();
        panel.physical.status_text = prev_phys_status.clone();
        let e1 = whole_body::trigger_host_estop("workspace_estop");
        panel.last_host_estop_epoch = e1;
        panel.sync_header_estop(&mut cx, &backend);
        assert!(
            panel.root.button(&cx, ids!(rm_header_rearm_btn)).visible(),
            "rm_header_rearm_btn must be visible regardless of host E-STOP reason string"
        );

        // Concurrent newer E-STOP arrives without panel observing it -> stale epoch rejected.
        let e2 = whole_body::trigger_host_estop("workspace_estop_newer");
        assert!(e2 > e1);
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        assert!(
            whole_body::is_host_estop_latched(),
            "stale observed epoch must fail closed and keep host latch"
        );
        assert!(
            panel
                .root
                .label(&cx, ids!(rm_teleop_status_card))
                .text()
                .contains("E_ESTOP_LATCHED"),
            "rm_teleop_status_card must retain E_ESTOP_LATCHED after sync_teleop_tab"
        );
        // Rearm rejection must NOT overwrite physical.status_text (e.g., corrupt fleet warning).
        assert_eq!(panel.physical.status_text, prev_phys_status);

        // Once panel observes e2, rearm succeeds cleanly.
        panel.last_host_estop_epoch = e2;
        click(&mut cx, &mut panel, &mut backend, ids!(rm_header_rearm_btn));
        assert!(!whole_body::is_host_estop_latched());
    }

    #[test]
    fn red_green_pr142_fu_physical_robot_delete_requires_rm_confirm_modal() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.physical.persist_enabled = false;
        panel
            .physical
            .registry
            .upsert(dorobot_studio_core::fleet_registry::PhysicalRobotRecord {
                robot_id: "del-test-01".into(),
                display_name: "Delete Test".into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                transport: dorobot_studio_core::fleet_registry::PhysicalRobotTransport::DirectEthernet {
                    interface_name: "eth0".into(),
                    robot_ip: "192.0.2.88".into(),
                    arp_port: 8090,
                    zenoh_port: 7447,
                },
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: false,
            })
            .unwrap();
        panel.physical.tab = crate::physical_tab::RobotManagerTab::Physical;
        panel.sync_physical_tab(&mut cx);
        let del_btn = panel
            .fleet_delete_btns
            .iter()
            .find(|(_, id)| id == "del-test-01")
            .unwrap()
            .0
            .clone();
        let del_acts = cx.capture_actions(|cx| {
            cx.widget_action(del_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_actions(&mut cx, &del_acts, &mut backend));
        assert!(panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        assert_eq!(panel.pending_physical_delete.as_deref(), Some("del-test-01"));
        assert_eq!(panel.physical.registry.robots.len(), 1);

        // Cancel preserves the robot record.
        click(&mut cx, &mut panel, &mut backend, ids!(rm_cancel));
        assert!(!panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        assert!(panel.pending_physical_delete.is_none());
        assert_eq!(panel.physical.registry.robots.len(), 1);

        // Trigger again and Accept deletes the record.
        let del_acts2 = cx.capture_actions(|cx| {
            cx.widget_action(del_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_actions(&mut cx, &del_acts2, &mut backend));
        assert!(panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        click(&mut cx, &mut panel, &mut backend, ids!(rm_accept));
        assert!(panel.pending_physical_delete.is_none());
        assert!(panel.physical.registry.robots.is_empty());
    }

    #[test]
    fn red_green_pr156_rearm_feedback_clears_on_backend_error_timeout_and_new_epoch() {
        use dorobot_studio_core::whole_body;
        let _estop_guard = RmEstopTestGuard::acquire();
        let (mut cx, mut panel, backend) = setup();
        panel.language = Language::Chinese;
        panel.physical.tab = crate::physical_tab::RobotManagerTab::TeleopTest;
        let corrupt_msg = "physical_robots.json 读取失败，已锁定写入以保护原文件".to_string();
        panel.physical.status_text = corrupt_msg.clone();

        let e1 = whole_body::trigger_host_estop("test_rearm_fb");
        panel.last_host_estop_epoch = e1;

        // 1. Timeout followed by a retry keeps the old ticket isolated, and late failure after
        //    timeout updates the generic timeout text when epoch and latch still match.
        let (tx_a, rx_a) = mpsc::channel();
        panel.rearm_feedback = Some(RearmFeedback::Waiting {
            epoch: e1,
            source: RearmWaitSource::TestRx(rx_a),
            since: Instant::now() - REARM_WAIT_TIMEOUT - Duration::from_secs(1),
            timed_out: false,
        });
        let ctx = PanelContext {
            language: Language::Chinese,
            backend: &backend,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        };
        panel.sync(&mut cx, &ctx);
        assert_eq!(panel.physical.status_text, corrupt_msg);
        let timed_out = panel.root.label(&cx, ids!(rm_teleop_status_card)).text();
        assert!(timed_out.contains("尚未收到后端复位确认"), "got: {timed_out}");
        assert!(matches!(
            panel.rearm_feedback,
            Some(RearmFeedback::Waiting { timed_out: true, .. })
        ));

        // Retry replaces ticket A with ticket B; completing A must NOT affect B.
        let (tx_b, rx_b) = mpsc::channel();
        panel.rearm_feedback = Some(RearmFeedback::Waiting {
            epoch: e1,
            source: RearmWaitSource::TestRx(rx_b),
            since: Instant::now(),
            timed_out: false,
        });
        assert!(
            tx_a.send(Err("[E_STOP_UNCONFIRMED] stale A failure".into())).is_err(),
            "replacing ticket A with ticket B must drop ticket A's receiver"
        );
        panel.sync(&mut cx, &ctx);
        assert!(matches!(
            panel.rearm_feedback,
            Some(RearmFeedback::Waiting { timed_out: false, .. })
        ));
        let still_waiting = panel.root.label(&cx, ids!(rm_teleop_status_card)).text();
        assert!(still_waiting.contains("等待确认"), "got: {still_waiting}");

        // Late failure on ticket B after timeout upgrades generic timeout to exact backend error.
        let (tx_c, rx_c) = mpsc::channel();
        panel.rearm_feedback = Some(RearmFeedback::Waiting {
            epoch: e1,
            source: RearmWaitSource::TestRx(rx_c),
            since: Instant::now() - REARM_WAIT_TIMEOUT - Duration::from_secs(1),
            timed_out: false,
        });
        panel.sync(&mut cx, &ctx);
        assert!(matches!(
            panel.rearm_feedback,
            Some(RearmFeedback::Waiting { timed_out: true, .. })
        ));
        tx_c.send(Err("[E_STOP_UNCONFIRMED] late real fail".into())).unwrap();
        panel.sync(&mut cx, &ctx);
        assert_eq!(panel.physical.status_text, corrupt_msg);
        let card = panel.root.label(&cx, ids!(rm_teleop_status_card)).text();
        assert!(card.contains("E_STOP_UNCONFIRMED") && card.contains("late real fail"), "got: {card}");
        assert!(matches!(panel.rearm_feedback, Some(RearmFeedback::Message { .. })));
        drop(tx_b);

        // 2. Real plugin_runtime::shared() query path works while ONLY RobotManagerPanel syncs
        //    (no RoboticsPanel::sync / no override): stale epoch triggers immediate rejection
        //    via request_tracked_host_rearm, and host_rearm_outcome reads worker's shared_snap.
        let before = dorobot_robotics_ui::host_rearm_outcome().0;
        let stale_err = dorobot_robotics_ui::request_tracked_host_rearm(e1.saturating_sub(1))
            .err()
            .expect("stale epoch must be rejected");
        assert!(stale_err.contains("E_ESTOP_LATCHED"), "got: {stale_err}");
        {
            let rt = dorobot_robotics_ui::plugin_runtime::shared();
            let mut g = rt.lock().unwrap();
            g.unified_orch
                .dispatch(dorobot_robotics_ui::unified_orchestration::UnifiedOrchIntent::RearmWithHostEpoch {
                    expected_epoch: e1.saturating_sub(1),
                });
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut live_outcome = dorobot_robotics_ui::host_rearm_outcome();
        while live_outcome.0 == before && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            live_outcome = dorobot_robotics_ui::host_rearm_outcome();
        }
        assert!(
            live_outcome.0 > before,
            "host_rearm_outcome must update from worker shared_snap without calling RoboticsPanel::sync"
        );
        assert!(
            live_outcome.1.as_deref().is_some_and(|s| s.contains("E_ESTOP_LATCHED")),
            "expected E_ESTOP_LATCHED from worker, got: {live_outcome:?}"
        );
        assert_eq!(panel.physical.status_text, corrupt_msg);

        // 3. Newer host E-STOP epoch clears stale rearm_feedback completely.
        let e2 = whole_body::trigger_host_estop("test_rearm_fb_new");
        assert!(e2 > e1);
        panel.sync(&mut cx, &ctx);
        assert!(panel.rearm_feedback.is_none());
        assert_eq!(panel.physical.status_text, corrupt_msg);
    }

    #[test]
    fn red_green_pr156_physical_delete_confirm_rechecks_refs_and_fails_closed_without_snapshot() {
        let (mut cx, mut panel, mut backend) = setup();
        panel.language = Language::Chinese;
        panel.physical.persist_enabled = false;
        panel
            .physical
            .registry
            .upsert(dorobot_studio_core::fleet_registry::PhysicalRobotRecord {
                robot_id: "race-del-01".into(),
                display_name: "Race Robot".into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                transport: dorobot_studio_core::fleet_registry::PhysicalRobotTransport::DirectEthernet {
                    interface_name: "eth0".into(),
                    robot_ip: "192.0.2.89".into(),
                    arp_port: 8090,
                    zenoh_port: 7447,
                },
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: false,
            })
            .unwrap();
        panel.physical.tab = crate::physical_tab::RobotManagerTab::Physical;
        panel.sync_physical_tab(&mut cx);
        let del_btn = panel
            .fleet_delete_btns
            .iter()
            .find(|(_, id)| id == "race-del-01")
            .unwrap()
            .0
            .clone();
        // Initial click succeeds because no refs exist yet.
        let del_acts = cx.capture_actions(|cx| {
            cx.widget_action(del_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_actions(&mut cx, &del_acts, &mut backend));
        assert!(panel.root.modal(&cx, ids!(rm_confirm)).is_open());

        // Inject a referencing AssemblyProject BEFORE user clicks Confirm Delete.
        let pref = ResourceRef {
            id: "asm-race-ref".into(),
            version: 1,
        };
        backend.state.resources.assembly_projects.insert(
            pref.key(),
            AssemblyProject {
                meta: ResourceMeta {
                    reference: pref,
                    name: "Race Assembly".into(),
                    description: String::new(),
                },
                scene: ResourceRef {
                    id: "scene-1".into(),
                    version: 1,
                },
                robot: AssemblyRobotBinding::PhysicalFleet {
                    robot_id: "race-del-01".into(),
                    fallback_device: ResourceRef {
                        id: "dev-1".into(),
                        version: 1,
                    },
                },
                skill_slots: vec![],
                extra_skills: vec![],
                llm: AssemblyLlmConfig {
                    provider: "local".into(),
                    base_url: "http://127.0.0.1:11434/v1".into(),
                    model: "qwen2.5:3b-instruct".into(),
                    api_key_env: None,
                    maximum_tool_rounds: 4,
                    timeout_seconds: 30,
                    allowed_safety_tier: "tier0".into(),
                    system_prompt: String::new(),
                },
                sensor_bus: AssemblySensorBusConfig::default(),
                backing_agent: None,
                default_prompt: String::new(),
                builtin_sample: false,
            },
        );
        click(&mut cx, &mut panel, &mut backend, ids!(rm_accept));
        assert_eq!(panel.physical.registry.robots.len(), 1, "must NOT delete newly referenced robot");
        assert!(panel.root.modal(&cx, ids!(rm_confirm)).is_open());
        assert!(panel.root.widget(&cx, ids!(rm_ref_blocked_list)).visible());
        assert!(!panel.rm_ref_blocked_btns.is_empty());

        // Also test snapshot unavailable on confirm fails closed.
        panel.reset_confirm_modal(&mut cx);
        panel.root.modal(&mut cx, ids!(rm_confirm)).close(&mut cx);
        panel.open_physical_delete_confirm(&mut cx, "race-del-01".into());
        struct NoSnapBackend(MockBackend);
        impl Backend for NoSnapBackend {
            fn robotics(&self) -> Option<&RoboticsSnapshot> { None }
            fn screen(&self) -> Screen { self.0.screen() }
            fn library(&self) -> &LibraryState { self.0.library() }
            fn hardware(&self) -> &HardwareState { self.0.hardware() }
            fn record(&self) -> &RecordState { self.0.record() }
            fn playback(&self) -> &PlaybackState { self.0.playback() }
            fn eval(&self) -> &EvalState { self.0.eval() }
            fn dispatch(&mut self, intent: Intent) { self.0.dispatch(intent); }
        }
        let mut no_snap = NoSnapBackend(MockBackend::new());
        let accept_uid = panel.root.button(&mut cx, ids!(rm_accept)).widget_uid();
        let acc_acts = cx.capture_actions(|cx| {
            cx.widget_action(accept_uid, ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_actions(&mut cx, &acc_acts, &mut no_snap));
        assert_eq!(panel.physical.registry.robots.len(), 1, "must fail closed when robotics snapshot is None");
        assert!(panel.toast_is_error);
    }

    #[test]
    fn red_green_pr159_unified_orch_snapshot_external_struct_literal_compat() {
        let snap = dorobot_robotics_ui::unified_orchestration::UnifiedOrchSnapshot {
            stop_confirmed: false,
            ..Default::default()
        };
        assert!(!snap.stop_confirmed);
    }
}
