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
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Browse,
    Import,
    Configure,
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
            mod.widgets.robotmanager.Page{padding:8 spacing:8
                rm_title:=mod.widgets.robotmanager.Title{text:"Robot Library" width:0 height:0 visible:false}
                rm_columns:=View{width:Fill height:Fill flow:Right spacing:0 show_bg:true draw_bg.color:#x00000000
                    rm_left_col:=View{width:268 height:Fill flow:Down
                        mod.widgets.robotics.Page{width:Fill height:Fill padding:12 spacing:8
                            View{width:Fill height:30 flow:Right spacing:6 align:Align{y:0.5}
                                rm_library:=mod.widgets.robotmanager.Title{width:Fill text:"Robot list"}
                                rm_refresh:=mod.widgets.robotmanager.Action{width:30 height:28 text:"↻"}
                                rm_new:=mod.widgets.robotmanager.Primary{height:28 text:"+ Import"}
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
                    rm_split_left:=View{width:10 height:Fill cursor:MouseCursor.ColResize align:Align{x:0.5 y:0.5} show_bg:true draw_bg.color:#x00000000
                        View{width:3 height:56 show_bg:true draw_bg.color:#x7A8496}
                    }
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
                                View{width:500 height:Fit flow:Down spacing:14 align:Align{x:0.5}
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
                                }
                            }
                        }
                        rm_capabilities:=mod.widgets.robotmanager.Caption{text:"" max_lines:3}
                    }
                    rm_split_right:=View{width:10 height:Fill cursor:MouseCursor.ColResize align:Align{x:0.5 y:0.5} show_bg:true draw_bg.color:#x00000000
                        View{width:3 height:56 show_bg:true draw_bg.color:#x7A8496}
                    }
                    rm_right_col:=View{width:328 height:Fill flow:Down
                        rm_inspector:=mod.widgets.robotics.Page{width:Fill height:Fill padding:10 spacing:8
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
                                            padding:Inset{left:10. right:10. top:0. bottom:0.} spacing:3.
                                            rm_cfg_ghost:=Label{
                                                width:Fit height:Fit padding:0. text:"▸ 基座与场景配置"
                                                draw_text+:{
                                                    color:#x00000000
                                                    text_style:mod.widgets.robotmanager.Text{font_size:12.0}
                                                }
                                            }
                                            View{
                                                width:15 height:22 align:Align{x:0.5 y:0.0}
                                                rm_cfg_help:=View{
                                                    width:14 height:14 align:Align{x:0.5 y:0.5}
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
                View{width:0 height:0 flow:Overlay
                    rm_toast:=Tooltip{content+:{padding:12 tooltip_label+:{width:320 max_lines:5 draw_text+:{text_style:mod.widgets.robotmanager.Text{font_size:12.}}}}}
                    rm_help_tip:=Tooltip{content+:{padding:Inset{left:10. right:10. top:6. bottom:6.} tooltip_label+:{width:Fit max_lines:1 text:"设置机器人能不能移动，并配好仿真场地。" draw_text+:{color:#x20242A text_style:mod.widgets.robotmanager.Text{font_size:10.5}}}}}
                    rm_confirm:=Modal{fade_ms:100 content+:{width:440 height:Fit flow:Down padding:20 spacing:14 show_bg:true draw_bg+:{color:#xE1E3E6}
                        rm_confirm_title:=mod.widgets.robotmanager.Title{text:"Confirm"}
                        rm_confirmation:=mod.widgets.robotmanager.Body{max_lines:14}
                        View{width:Fill height:30 flow:Right spacing:8
                            rm_cancel:=mod.widgets.robotmanager.Action{width:Fill text:"Cancel"}
                            rm_accept:=mod.widgets.robotmanager.Primary{width:Fill text:"Confirm"}
                        }
                    }}
                }
            }
        })
    }
    pub fn create(vm: &mut ScriptVm) -> Self {
        let value = Self::template(vm);
        Self {
            root: WidgetRef::script_from_value(vm, value),
            mode: Mode::Browse,
            language: Language::English,
            selected: None,
            selected_device: None,
            builtin_rows: vec![],
            rows: vec![],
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
    fn notice(&mut self, cx: &mut Cx, text: &str) {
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
        if let Some(mut v) = parent.borrow_mut::<View>() {
            v.children
                .push((LiveId::from_str(&format!("rm_item_{}", self.serial)), w));
        }
        cx.widget_tree_mark_dirty(parent.widget_uid());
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
            let row=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:30 flow:Right spacing:4}});WidgetRef::script_from_value(vm,value)});
            self.append(cx, &row, w.clone());
            self.action(cx, &row, id, "选择", "Choose");
            let mut button = row.widget(cx, &[LiveId::from_str(id)]);
            script_apply_eval!(cx,button,{width:72});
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
        if let Some(mut v) = parent.borrow_mut::<View>() {
            v.children.push((LiveId::from_str(id), w));
        }
        cx.widget_tree_mark_dirty(parent.widget_uid());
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
                let note=self.tr("仅目录包，最多4096文件/512MiB。不解压ZIP、不执行xacro、不下载资源、不运行硬件插件。","Directory packages, at most4096 files/512MiB. No ZIP extraction, xacro execution, downloads or hardware plugins.").to_string();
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
            (ids!(rm_new), "+ 导入", "+ Import"),
            (ids!(rm_fit), "⌖ 重置视角", "⌖ Reset view"),
            (ids!(rm_refresh), "↻", "↻"),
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
        ] {
            self.root.widget(cx, path).set_text(cx, self.tr(zh, en));
        }
        let tip_text = self.tr(
            "设置机器人能不能移动，并配好仿真场地。",
            "Choose whether the robot can move or stays fixed, and create its sim scene.",
        );
        self.root.tooltip(cx, ids!(rm_help_tip)).set_text(cx, tip_text);
        if self.selected.is_none() && self.mode == Mode::Browse {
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
    fn confirm(&mut self, cx: &mut Cx, intent: RoboticsIntent) {
        let text=match &intent{RoboticsIntent::ImportRobot(r)=>format!("{} · v{}\n{}",r.meta.name,r.meta.reference.version,self.tr("将原始URDF、可选SRDF及资产复制到项目内按哈希归档，不覆盖旧版本。导入与预览不代表仿真或训练已就绪。","Copy original URDF, optional SRDF and assets into immutable project storage. Existing versions are retained. Import and preview do not qualify simulation or training.")),RoboticsIntent::SetRobotArchived{archived,..}=>if *archived{self.tr("从默认列表归档此版本，文件、配置、数据及历史任务引用全部保留，可以恢复。","Hide this version from the default library. Files, configurations, data and historical task references are retained; it can be restored.")}else{self.tr("恢复此版本到资产列表。","Restore this version to the library.")}.into(),_=>self.tr("保存新本体配置与仅含一个主机器人的场景。未知本体仍需仿真、采集和训练适配，不能直接运行G1策略。","Save a configuration and scene with one principal robot. Unknown robots require simulation, capture and training adapters; G1 policies are incompatible.").into()};
        self.root
            .label(cx, ids!(rm_confirmation))
            .set_text(cx, &text);
        self.pending = Some(intent);
        self.root.modal(cx, ids!(rm_confirm)).open(cx);
    }
    fn select_asset(&mut self, cx: &mut Cx, s: &RoboticsSnapshot, r: ResourceRef) {
        self.remember();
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
                        .map(|d| format!("{} · v{}", d.meta.name, d.meta.reference.version)),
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
            } else {
                d.add_filter(extension, &[extension]).pick_file()
            };
            let _ = tx.send((target, file));
            SignalToUI::set_ui_signal();
        });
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
    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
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
                    let phase = match import.phase.as_str() {
                        "validating" => self.tr("正在校验", "Validating"),
                        "completed" => self.tr("导入完成", "Import complete"),
                        _ => self.tr("导入失败", "Import failed"),
                    };
                    let text = format!("{phase}: {}", diagnostic(&import.message, self.language));
                    self.notice(cx, &text);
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
                    self.notice(cx, &diagnostic(&e, self.language));
                }
            }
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
        let previous_theme = self.theme;
        style::theme(cx, &self.root, &mut self.theme);
        if self.theme != previous_theme {
            let mut viewport = self.root.widget(cx, ids!(rm_viewport));
            if dorobot_studio_core::ui::frame::light_mode() > 0.5 {
                script_apply_eval!(cx,viewport,{sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B});
            } else {
                script_apply_eval!(cx,viewport,{sky_horizon:#x252A32 sky_zenith:#x1D2229 ground_color:#x343B45 ground2_color:#x2D333D grid_color:#x596574});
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
        if self.toast.is_some_and(|t| t > Instant::now()) {
            if !self.toast_shown {
                let mut rect = self
                    .root
                    .widget(cx, ids!(rm_viewport))
                    .area()
                    .clipped_rect(cx);
                if rect.size.x <= 1.0 || rect.size.y <= 1.0 {
                    rect = self.root.area().clipped_rect(cx);
                }
                if rect.size.x > 0. && rect.size.y > 0. {
                    self.root.tooltip(cx, ids!(rm_toast)).show_anchored(
                        cx,
                        tooltip::TooltipAnchor {
                            rect: Rect {
                                pos: dvec2(
                                    rect.pos.x + rect.size.x * 0.5,
                                    rect.pos.y + rect.size.y * 0.5,
                                ),
                                size: dvec2(1., 1.),
                            },
                            side: tooltip::TooltipPosition::Top,
                            gap: 0.,
                            natural_width: Some(320.),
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
        if self.root.modal(cx, ids!(rm_confirm)).is_open() {
            if self.clicked(cx, ids!(rm_cancel), a) {
                self.pending = None;
                self.root.modal(cx, ids!(rm_confirm)).close(cx);
            }
            if self.clicked(cx, ids!(rm_accept), a) {
                self.root.modal(cx, ids!(rm_confirm)).close(cx);
                if let Some(intent) = self.pending.take() {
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
            self.import_id = unique("robot");
            self.revision_import = false;
            self.switch(cx, &s, Mode::Import);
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
                    self.notice(cx, &msg);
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
                    self.notice(cx, &msg);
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
                        Err(e) => self.notice(cx, &diagnostic(&e, self.language)),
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
        if self.clicked(cx, ids!(rm_show_archived), a) {
            self.show_archived = !self.show_archived;
            self.localize(cx);
            self.lists(cx, &s);
            return true;
        }
        if self.clicked(cx, ids!(rm_import), a) {
            match self.import_request(&s) {
                Ok(i) => self.confirm(cx, i),
                Err(e) => self.notice(cx, &e),
            }
            return true;
        }
        if self.clicked(cx, ids!(rm_configure), a) {
            match self.config_request() {
                Ok(i) => self.confirm(cx, i),
                Err(e) => self.notice(cx, &e),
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
                self.selected = Some(r);
                self.refresh_preview(cx, &s);
            } else {
                self.root.label(cx,ids!(rm_preview_state)).set_text(cx,self.tr("既有配置保留原runtime与验证，此处尚未绑定导入预览资产。","Existing configuration retains its runtime and validation; no imported preview asset is bound here."));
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
                    self.notice(cx, &text);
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
        if self.clicked(cx, ids!(rm_refresh), a) {
            backend.dispatch(Intent::Robotics(RoboticsIntent::Refresh));
            self.preview_key.clear();
            self.refresh_preview(cx, &s);
            return true;
        }
        false
    }
    fn take_navigation(&mut self) -> Option<String> {
        self.navigation.take()
    }
    fn on_navigation_error(&mut self, cx: &mut Cx, message: &str) {
        self.notice(cx, message);
    }
    fn on_disable(&mut self, cx: &mut Cx) {
        self.pending = None;
        self.root.modal(cx, ids!(rm_confirm)).close(cx);
        self.root.tooltip(cx, ids!(rm_toast)).hide(cx);
    }
}
#[cfg(test)]
mod tests {
    include!("panel/tests.rs");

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
}
