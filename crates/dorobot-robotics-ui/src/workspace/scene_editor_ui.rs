//! Blender-style 3D Scene Layout Editor UI & Scene List mounted in `Section::Scene`.
//! - G10: Loads principal robot URDF/MJCF in background (with labeled profile proxy fallback)
//! - G11: Edits `robot_initial_pose` numerically and via 3D Gizmo, draws foot triad + heading arrow
//! - G13: Interactive Move/Rotate/Scale 3D Gizmo, World/Local toggle, snap, Shift+D, Redo, F focus,
//!        AABB auto-framing, and fixed inspector refresh on selection change.

use super::*;
use crate::scene_editor::{
    gizmo_chevron_mesh, gizmo_cone_mesh, gizmo_cube_mesh, gizmo_items, gizmo_plane_mesh,
    gizmo_ring_mesh, gizmo_scale_for_camera, gizmo_shaft_mesh, load_external_prop_mesh,
    pick_gizmo_handle, pick_object, robot_foot_marker_items, unit_box_mesh, unit_cylinder_mesh,
    unit_sphere_mesh, AxisConstraint, CameraViewPreset, CoordSpace, GizmoMode, NormalizedPropMesh,
    PrimitiveKind, SceneEditorState, SceneObject3D, TransformOp, GIZMO_MESH_CHEVRON,
    GIZMO_MESH_CONE, GIZMO_MESH_CUBE, GIZMO_MESH_PLANE, GIZMO_MESH_RING, GIZMO_MESH_SHAFT,
};
use std::collections::BTreeMap;
use dorobot_studio_core::api::robotics::robot_assets::{self, robot::Robot};
use dorobot_studio_core::api::robotics::robot_assets::robot_view::{ExternalItem, RobotView};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;

enum RobotPreviewOutcome {
    Ready {
        key: String,
        robot: Result<Robot, String>,
        is_proxy: bool,
    },
}

pub(super) struct SceneEditorUi {
    pub(super) state: SceneEditorState,
    pub(super) list_mode: bool,
    pub(super) inspected_scene: Option<ResourceRef>,
    pub(super) selected_simulator: SimulatorBackend,
    pub(super) simulator_filter: Option<SimulatorBackend>,
    pub(super) loaded_scene_key: Option<String>,
    pub(super) loaded_robot_key: Option<String>,
    pub(super) robot_preview_status: String,
    pub(super) robot_preview_rx: Option<Receiver<RobotPreviewOutcome>>,
    pub(super) pending_auto_frame: bool,
    pub(super) mesh_uploaded: bool,
    pub(super) robot_foot_offset_z: f32,
    last_inspector_sig: String,
    last_outliner_sig: String,
    pub(super) last_scene_list_sig: String,
    last_scene_insp_sig: String,
    show_archived_scenes: bool,
    rename_target_scene: Option<ResourceRef>,
    pub(super) thumb_cache: BTreeMap<String, (std::sync::Arc<Vec<u8>>, bool)>,
    custom_meshes: BTreeMap<String, (u64, NormalizedPropMesh, bool)>,
    next_custom_mesh_key: u64,
    // Widgets
    btn_back_to_list: Option<WidgetRef>,
    scene_simulator_pick: Option<WidgetRef>,
    sim_filter_btns: [Option<WidgetRef>; 4],
    btn_mode_list: Option<WidgetRef>,
    btn_mode_editor: Option<WidgetRef>,
    scene_list_box: Option<WidgetRef>,
    scene_list_search: Option<WidgetRef>,
    btn_scene_show_archived: Option<WidgetRef>,
    btn_scene_new: Option<WidgetRef>,
    scene_list_cards_inner: Option<WidgetRef>,
    scene_list_inspector: Option<WidgetRef>,
    scene_insp_close_btn: Option<WidgetRef>,
    scene_insp_open_btn: Option<WidgetRef>,
    scene_insp_task_btn: Option<WidgetRef>,
    scene_insp_clone_btn: Option<WidgetRef>,
    scene_insp_rename_btn: Option<WidgetRef>,
    scene_insp_arch_btn: Option<WidgetRef>,
    pub(super) scene_insp_del_btn: Option<WidgetRef>,
    scene_rename_row: Option<WidgetRef>,
    scene_rename_input: Option<WidgetRef>,
    btn_scene_rename_save: Option<WidgetRef>,
    btn_scene_rename_cancel: Option<WidgetRef>,
    scene_inspect_btns: Vec<(WidgetRef, ResourceRef)>,
    scene_list_btns: Vec<(WidgetRef, ResourceRef)>,
    scene_create_task_btns: Vec<(WidgetRef, ResourceRef)>,
    scene_copy_btns: Vec<(WidgetRef, String)>,
    scene_clone_btns: Vec<(WidgetRef, ResourceRef)>,
    scene_rename_btns: Vec<(WidgetRef, ResourceRef)>,
    scene_arch_btns: Vec<(WidgetRef, ResourceRef)>,
    scene_del_btns: Vec<(WidgetRef, ResourceRef)>,
    mesh_path_input: Option<WidgetRef>,
    mesh_unit_pick: Option<WidgetRef>,
    btn_import_mesh: Option<WidgetRef>,
    robot_preview_lbl: Option<WidgetRef>,
    btn_gizmo_move: Option<WidgetRef>,
    btn_gizmo_rotate: Option<WidgetRef>,
    btn_gizmo_scale: Option<WidgetRef>,
    btn_coord_space: Option<WidgetRef>,
    btn_snap_toggle: Option<WidgetRef>,
    btn_duplicate: Option<WidgetRef>,
    btn_redo: Option<WidgetRef>,
    btn_focus: Option<WidgetRef>,
    outliner_box: Option<WidgetRef>,
    outliner_robot_btn: Option<WidgetRef>,
    outliner_btns: Vec<(WidgetRef, usize)>,
    prop_btns: Vec<(WidgetRef, PrimitiveKind)>,
    btn_snap_ground: Option<WidgetRef>,
    btn_snap_surface: Option<WidgetRef>,
    btn_undo: Option<WidgetRef>,
    btn_delete_prop: Option<WidgetRef>,
    insp_inputs: [Option<WidgetRef>; 9], // pos x/y/z, rot r/p/y, scale x/y/z
    rot_sliders: [Option<WidgetRef>; 3], // roll/pitch/yaw degrees (-180..180)
    rot_slider_undo_armed: [bool; 3],
    btn_apply_transform: Option<WidgetRef>,
    btn_save_scene: Option<WidgetRef>,
    selected_target_chip: Option<WidgetRef>,
    btn_deselect_prop: Option<WidgetRef>,
    editor_breadcrumb_lbl: Option<WidgetRef>,
    modal_hud_lbl: Option<WidgetRef>,
}

impl Default for SceneEditorUi {
    fn default() -> Self {
        Self {
            state: SceneEditorState::default(),
            list_mode: true,
            inspected_scene: None,
            selected_simulator: SimulatorBackend::Mujoco,
            simulator_filter: None,
            loaded_scene_key: None,
            loaded_robot_key: None,
            robot_preview_status: String::new(),
            robot_preview_rx: None,
            pending_auto_frame: false,
            mesh_uploaded: false,
            robot_foot_offset_z: 0.0,
            last_inspector_sig: String::new(),
            last_outliner_sig: String::new(),
            last_scene_list_sig: String::new(),
            last_scene_insp_sig: String::new(),
            show_archived_scenes: false,
            rename_target_scene: None,
            thumb_cache: BTreeMap::new(),
            custom_meshes: BTreeMap::new(),
            next_custom_mesh_key: 0,
            btn_back_to_list: None,
            scene_simulator_pick: None,
            sim_filter_btns: [None, None, None, None],
            btn_mode_list: None,
            btn_mode_editor: None,
            scene_list_box: None,
            scene_list_search: None,
            btn_scene_show_archived: None,
            btn_scene_new: None,
            scene_list_cards_inner: None,
            scene_list_inspector: None,
            scene_insp_close_btn: None,
            scene_insp_open_btn: None,
            scene_insp_task_btn: None,
            scene_insp_clone_btn: None,
            scene_insp_rename_btn: None,
            scene_insp_arch_btn: None,
            scene_insp_del_btn: None,
            scene_rename_row: None,
            scene_rename_input: None,
            btn_scene_rename_save: None,
            btn_scene_rename_cancel: None,
            scene_inspect_btns: Vec::new(),
            scene_list_btns: Vec::new(),
            scene_create_task_btns: Vec::new(),
            scene_copy_btns: Vec::new(),
            scene_clone_btns: Vec::new(),
            scene_rename_btns: Vec::new(),
            scene_arch_btns: Vec::new(),
            scene_del_btns: Vec::new(),
            mesh_path_input: None,
            mesh_unit_pick: None,
            btn_import_mesh: None,
            robot_preview_lbl: None,
            btn_gizmo_move: None,
            btn_gizmo_rotate: None,
            btn_gizmo_scale: None,
            btn_coord_space: None,
            btn_snap_toggle: None,
            btn_duplicate: None,
            btn_redo: None,
            btn_focus: None,
            outliner_box: None,
            outliner_robot_btn: None,
            outliner_btns: Vec::new(),
            prop_btns: Vec::new(),
            btn_snap_ground: None,
            btn_snap_surface: None,
            btn_undo: None,
            btn_delete_prop: None,
            insp_inputs: [None, None, None, None, None, None, None, None, None],
            rot_sliders: [None, None, None],
            rot_slider_undo_armed: [true; 3],
            btn_apply_transform: None,
            btn_save_scene: None,
            selected_target_chip: None,
            btn_deselect_prop: None,
            editor_breadcrumb_lbl: None,
            modal_hud_lbl: None,
        }
    }
}

impl SceneEditorUi {
    pub(super) fn clear_scene_list_sig(&mut self) {
        self.last_scene_list_sig.clear();
    }

    fn clear_widgets(&mut self) {
        self.btn_back_to_list = None;
        self.scene_simulator_pick = None;
        self.sim_filter_btns = [None, None, None, None];
        self.btn_mode_list = None;
        self.btn_mode_editor = None;
        self.scene_list_box = None;
        self.scene_list_search = None;
        self.btn_scene_show_archived = None;
        self.btn_scene_new = None;
        self.scene_list_cards_inner = None;
        self.scene_list_inspector = None;
        self.scene_insp_close_btn = None;
        self.scene_insp_open_btn = None;
        self.scene_insp_task_btn = None;
        self.scene_insp_clone_btn = None;
        self.scene_insp_rename_btn = None;
        self.scene_insp_arch_btn = None;
        self.scene_insp_del_btn = None;
        self.scene_rename_row = None;
        self.scene_rename_input = None;
        self.btn_scene_rename_save = None;
        self.btn_scene_rename_cancel = None;
        self.scene_inspect_btns.clear();
        self.scene_list_btns.clear();
        self.last_scene_insp_sig.clear();
        self.btn_save_scene = None;
        self.selected_target_chip = None;
        self.btn_deselect_prop = None;
        self.editor_breadcrumb_lbl = None;
        self.scene_create_task_btns.clear();
        self.scene_copy_btns.clear();
        self.scene_clone_btns.clear();
        self.scene_rename_btns.clear();
        self.scene_arch_btns.clear();
        self.scene_del_btns.clear();
        self.mesh_path_input = None;
        self.mesh_unit_pick = None;
        self.btn_import_mesh = None;
        self.last_scene_list_sig.clear();
        self.robot_preview_lbl = None;
        self.btn_gizmo_move = None;
        self.btn_gizmo_rotate = None;
        self.btn_gizmo_scale = None;
        self.btn_coord_space = None;
        self.btn_snap_toggle = None;
        self.btn_duplicate = None;
        self.btn_redo = None;
        self.btn_focus = None;
        self.outliner_box = None;
        self.outliner_robot_btn = None;
        self.outliner_btns.clear();
        self.prop_btns.clear();
        self.btn_snap_ground = None;
        self.btn_snap_surface = None;
        self.btn_undo = None;
        self.btn_delete_prop = None;
        self.insp_inputs = [None, None, None, None, None, None, None, None, None];
        self.rot_sliders = [None, None, None];
        self.btn_apply_transform = None;
        self.modal_hud_lbl = None;
        self.last_inspector_sig.clear();
        self.last_outliner_sig.clear();
    }
}

#[cfg(test)]
fn build_proxy_robot_urdf(profile_id: &str) -> String {
    let p = profile_id.to_ascii_lowercase();
    if p.contains("rebot") || p.contains("ur3") || p.contains("so101") {
        r#"<robot name="proxy_arm">
  <link name="base_link">
    <visual><origin xyz="0 0 0.05"/><geometry><box size="0.20 0.20 0.10"/></geometry><material name="slate"><color rgba="0.28 0.33 0.41 1"/></material></visual>
    <visual><origin xyz="0 0 0.24" rpy="0 0.15 0"/><geometry><box size="0.09 0.09 0.30"/></geometry><material name="blue"><color rgba="0.23 0.51 0.96 1"/></material></visual>
    <visual><origin xyz="0.15 0 0.38" rpy="0 -0.25 0"/><geometry><box size="0.28 0.07 0.07"/></geometry><material name="blue2"><color rgba="0.23 0.51 0.96 1"/></material></visual>
    <visual><origin xyz="0.30 0 0.36"/><geometry><box size="0.08 0.12 0.06"/></geometry><material name="tcp"><color rgba="0.20 0.26 0.34 1"/></material></visual>
  </link>
</robot>"#.into()
    } else {
        let body = if p.contains("real") {
            "0.85 0.47 0.02 1"
        } else {
            "0.15 0.34 0.65 1"
        };
        format!(
            r#"<robot name="proxy_humanoid">
  <link name="base_link">
    <visual><origin xyz="0 0.11 0.35"/><geometry><box size="0.11 0.10 0.68"/></geometry><material name="leg_l"><color rgba="0.28 0.33 0.41 1"/></material></visual>
    <visual><origin xyz="0 -0.11 0.35"/><geometry><box size="0.11 0.10 0.68"/></geometry><material name="leg_r"><color rgba="0.28 0.33 0.41 1"/></material></visual>
    <visual><origin xyz="0 0 0.94"/><geometry><box size="0.22 0.32 0.44"/></geometry><material name="torso"><color rgba="{body}"/></material></visual>
    <visual><origin xyz="0 0 1.30"/><geometry><box size="0.18 0.18 0.20"/></geometry><material name="head"><color rgba="0.20 0.26 0.34 1"/></material></visual>
    <visual><origin xyz="0.14 0.23 0.95" rpy="0 0.3 0"/><geometry><box size="0.34 0.08 0.08"/></geometry><material name="arm_l"><color rgba="0.13 0.55 0.37 1"/></material></visual>
    <visual><origin xyz="0.14 -0.23 0.95" rpy="0 0.3 0"/><geometry><box size="0.34 0.08 0.08"/></geometry><material name="arm_r"><color rgba="0.85 0.47 0.02 1"/></material></visual>
  </link>
</robot>"#
        )
    }
}

fn spawn_robot_preview_load(
    data_root: PathBuf,
    key: String,
    profile_id: String,
    asset: Option<Arc<RobotAsset>>,
) -> Receiver<RobotPreviewOutcome> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let outcome = match robot_assets::load_robot_for_profile_or_asset(
            &data_root,
            &profile_id,
            asset.as_deref(),
        ) {
            Ok((robot, is_proxy)) => RobotPreviewOutcome::Ready {
                key,
                robot: Ok(robot),
                is_proxy,
            },
            Err(err) => RobotPreviewOutcome::Ready {
                key,
                robot: Err(err),
                is_proxy: true,
            },
        };
        let _ = tx.send(outcome);
        SignalToUI::set_ui_signal();
    });
    rx
}

fn se_axis_lbl(cx: &mut Cx, text: &str) -> WidgetRef {
    let lbl = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Caption{width:12 height:Fit max_lines:1 text:""}
        });
        WidgetRef::script_from_value(vm, v)
    });
    lbl.set_text(cx, text);
    lbl
}

fn se_rpy_lbl(cx: &mut Cx, text: &str) -> WidgetRef {
    let lbl = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.FieldLabel{width:52 height:Fit max_lines:1 text:""}
        });
        WidgetRef::script_from_value(vm, v)
    });
    lbl.set_text(cx, text);
    lbl
}

fn se_btn(cx: &mut Cx, text: &str) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Action{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}
        });
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

fn se_ghost_btn(cx: &mut Cx, text: &str) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Ghost{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}
        });
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

fn se_soft_danger_btn(cx: &mut Cx, text: &str) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.SoftDanger{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}
        });
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

pub(crate) const MAX_SCENE_THUMBNAIL_BYTES: usize = 4 * 1024 * 1024;

pub(crate) fn resolve_safe_scene_thumbnail_path(data_root: &Path, rel: &str) -> Option<PathBuf> {
    use std::path::Component;
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute()
        || rel_path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    let canon_root = std::fs::canonicalize(data_root).ok()?;
    let canon_path = std::fs::canonicalize(data_root.join(rel_path)).ok()?;
    if canon_path.starts_with(&canon_root) && canon_path.is_file() {
        Some(canon_path)
    } else {
        None
    }
}

/// Safely read a scene thumbnail relative to `data_root` with canonical path confinement
/// and a strict byte limit on the opened file handle so malicious/oversized metadata
/// cannot hang the UI thread or exhaust memory.
pub(crate) fn read_safe_scene_thumbnail(data_root: &Path, rel: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    let path = resolve_safe_scene_thumbnail_path(data_root, rel)?;
    let file = std::fs::File::open(&path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_SCENE_THUMBNAIL_BYTES as u64 {
        return None;
    }
    let mut buf = Vec::new();
    let limit = (MAX_SCENE_THUMBNAIL_BYTES as u64).saturating_add(1);
    file.take(limit).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.len() > MAX_SCENE_THUMBNAIL_BYTES {
        return None;
    }
    Some(buf)
}

fn build_cloned_scene_with_id_gen<F: FnMut() -> String>(
    orig: &SceneDefinition,
    existing: &BTreeMap<String, SceneDefinition>,
    en: bool,
    mut gen_id: F,
) -> SceneDefinition {
    let mut cloned = orig.clone();
    let id_taken = |candidate: &str| {
        existing
            .values()
            .any(|s| s.meta.reference.id == candidate)
    };
    let mut new_id = gen_id();
    let mut attempts = 0usize;
    while id_taken(&new_id) && attempts < 32 {
        new_id = gen_id();
        attempts += 1;
    }
    if id_taken(&new_id) {
        let stem = new_id
            .rsplit_once('-')
            .map(|(prefix, _)| prefix.to_string())
            .unwrap_or_else(|| "scene-copy".to_string());
        for seq in 0u16..=u16::MAX {
            let candidate = format!("{stem}-{seq:04x}");
            if !id_taken(&candidate) {
                new_id = candidate;
                break;
            }
        }
    }
    cloned.meta.reference = ResourceRef {
        id: new_id,
        version: 1,
    };
    cloned.meta.name = if en {
        format!("{} (Copy)", orig.meta.name)
    } else {
        format!("{} (副本)", orig.meta.name)
    };
    cloned.builtin_sample = false;
    for prefix in ["[内置示例] ", "[Sample] "] {
        if let Some(stripped) = cloned.meta.description.strip_prefix(prefix) {
            cloned.meta.description = stripped.to_string();
        }
    }
    if let Some(obj) = cloned.layout.as_object_mut() {
        if obj.get("source").and_then(Value::as_str) == Some("builtin_sample") {
            obj.remove("source");
        }
        obj.remove("thumbnail_rel_path");
    }
    cloned
}

fn build_cloned_scene(
    orig: &SceneDefinition,
    existing: &BTreeMap<String, SceneDefinition>,
    en: bool,
) -> SceneDefinition {
    build_cloned_scene_with_id_gen(orig, existing, en, || {
        crate::stable_id::generate_stable_id(
            crate::stable_id::ResourceIdPrefix::Scene,
            &format!("{}-copy", orig.meta.name),
        )
    })
}

impl RoboticsPanel {
    pub(super) fn build_scene_editor_ui(&mut self, cx: &mut Cx, parent: &WidgetRef) {
        self.scene_editor_ui.clear_widgets();
        if self.section != Section::Scene {
            return;
        }
        // Full-width Master List mounted into `robotics_master_list_body` (G51 / G52)
        let master_body = self.root.widget(cx, ids!(robotics_master_list_body));
        let list_mount = if !master_body.is_empty() {
            master_body
        } else {
            parent.clone()
        };
        let light = style::theme_key(cx, &self.root).0;
        let list_outer = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        list_outer.set_visible(cx, self.scene_editor_ui.list_mode);
        let list_box = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill{max:1280.0} height:Fill flow:Down spacing:12 padding:Inset{left:16 right:16 top:8 bottom:8}}
            });
            WidgetRef::script_from_value(vm, v)
        });

        let list_hdr = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right spacing:10 align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let hdr_title = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.web.PageTitle{width:Fill text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        hdr_title.set_text(cx, self.tr("场景管理列表", "Scenes"));
        Self::append(cx, &list_hdr, "scene_list_title", hdr_title);
        let b_new_sc = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Primary{width:Fit height:32 min_height:32 padding:Inset{left:14 right:14 top:0 bottom:0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        b_new_sc.set_text(cx, self.tr("+ 新建场景", "+ New Scene"));
        Self::append(cx, &list_hdr, "scene_list_new_btn", b_new_sc.clone());
        self.scene_editor_ui.btn_scene_new = Some(b_new_sc);
        Self::append(cx, &list_box, "scene_list_hdr_row", list_hdr);

        // G09: Engine filter rail + search bar + archived toggle + 3D editor entry
        let list_ctrl = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right{wrap:true} spacing:8 align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let sim_rail = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.web.SegmentedRail{}
            });
            WidgetRef::script_from_value(vm, v)
        });
        for (idx, lbl) in [
            (0usize, self.tr("全部", "All")),
            (1, "MuJoCo"),
            (2, "DSIM (Isaac Sim)"),
            (3, "DoRobot Nexus"),
        ] {
            let fb = se_btn(cx, lbl);
            Self::append(cx, &sim_rail, &format!("scene_sim_filter_{idx}"), fb.clone());
            self.scene_editor_ui.sim_filter_btns[idx] = Some(fb);
        }
        Self::append(cx, &list_ctrl, "scene_sim_filter_rail", sim_rail);
        let s_inp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:280 height:34 empty_text:"搜索场景名 / 唯一 ID / 机器人"}
            });
            WidgetRef::script_from_value(vm, v)
        });
        s_inp.as_text_input().set_empty_text(
            cx,
            self.tr("搜索场景名 / 唯一 ID / 机器人", "Search scene name / ID / robot")
                .into(),
        );
        let b_arch_toggle = se_btn(cx, self.tr("显示已归档", "Show archived"));
        let b_open_ed = se_btn(cx, self.tr("进入 3D 编辑器", "Open 3D Editor"));
        Self::append(cx, &list_ctrl, "scene_list_search", s_inp.clone());
        Self::append(cx, &list_ctrl, "scene_list_show_archived", b_arch_toggle.clone());
        Self::append(cx, &list_ctrl, "scene_tab_editor", b_open_ed.clone());
        self.scene_editor_ui.scene_list_search = Some(s_inp);
        self.scene_editor_ui.btn_scene_show_archived = Some(b_arch_toggle);
        self.scene_editor_ui.btn_mode_editor = Some(b_open_ed);
        Self::append(cx, &list_box, "scene_list_ctrl_row", list_ctrl);

        let mut ren_row = style::make_web_subcard(cx, light);
        script_apply_eval!(cx, ren_row, {
            flow: mod.turtle.Flow.Right
            spacing: 8.0
            padding: mod.turtle.Inset{left: 10.0 right: 10.0 top: 10.0 bottom: 10.0}
            align: mod.turtle.Align{y: 0.5}
            visible: false
        });
        let ren_inp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:320 height:32 empty_text:"新场景名称"}
            });
            WidgetRef::script_from_value(vm, v)
        });
        ren_inp
            .as_text_input()
            .set_empty_text(cx, self.tr("新场景名称", "New scene name").into());
        let ren_btn = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Primary{width:Fit height:32 min_height:32 padding:Inset{left:12 right:12 top:0 bottom:0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        ren_btn.set_text(cx, self.tr("保存改名", "Save Name"));
        let ren_cancel = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Action{width:Fit height:32 min_height:32 padding:Inset{left:12 right:12 top:0 bottom:0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        ren_cancel.set_text(cx, self.tr("取消", "Cancel"));
        Self::append(cx, &ren_row, "scene_rename_input", ren_inp.clone());
        Self::append(cx, &ren_row, "scene_rename_save", ren_btn.clone());
        Self::append(cx, &ren_row, "scene_rename_cancel", ren_cancel.clone());
        self.scene_editor_ui.scene_rename_row = Some(ren_row.clone());
        self.scene_editor_ui.scene_rename_input = Some(ren_inp);
        self.scene_editor_ui.btn_scene_rename_save = Some(ren_btn);
        self.scene_editor_ui.btn_scene_rename_cancel = Some(ren_cancel);
        Self::append(cx, &list_box, "scene_rename_row", ren_row);

        let list_split = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fill flow:Right spacing:14}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let list_scroll = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                ScrollYView{width:Fill height:Fill flow:Down
                    scene_list_cards_inner:=View{width:Fill height:Fit flow:Down spacing:10 padding:Inset{right:10}}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        let cards_inner = list_scroll.widget(cx, ids!(scene_list_cards_inner));
        Self::append(cx, &list_split, "scene_list_cards_scroll", list_scroll);
        let insp_drawer = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.InspectorDrawer{width:400 visible:false}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &list_split, "scene_list_inspector", insp_drawer.clone());
        Self::append(cx, &list_box, "scene_list_split", list_split);
        self.scene_editor_ui.scene_list_cards_inner = Some(cards_inner);
        self.scene_editor_ui.scene_list_inspector = Some(insp_drawer);
        Self::append(cx, &list_outer, "scene_list_frame", list_box);
        Self::append(cx, &list_mount, "scene_list_view", list_outer.clone());
        self.scene_editor_ui.scene_list_box = Some(list_outer);

        // 3D Editor Inspector Card mounted in `robotics_form`
        let card = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Card{width:Fill height:Fit flow:Down padding:10 spacing:8}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let nav_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.ContextBreadcrumbBar{flow:Right{wrap:true}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let b_back = se_btn(cx, self.tr("← 返回场景列表", "← Back to Scenes"));
        let bc_div = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.GroupDivider{}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let bc_lbl = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Caption{width:Fill max_lines:1 text_overflow:Ellipsis text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let b_save = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Primary{width:Fit height:26 min_height:26 padding:Inset{left:10 right:10 top:0 bottom:0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        b_save.set_text(cx, self.tr("保存场景版本", "Save Version"));
        Self::append(cx, &nav_row, "scene_btn_back_to_list", b_back.clone());
        Self::append(cx, &nav_row, "scene_bc_div", bc_div);
        Self::append(cx, &nav_row, "scene_bc_lbl", bc_lbl.clone());
        Self::append(cx, &nav_row, "scene_btn_save_ver", b_save.clone());
        self.scene_editor_ui.btn_back_to_list = Some(b_back.clone());
        self.scene_editor_ui.btn_mode_list = Some(b_back);
        self.scene_editor_ui.editor_breadcrumb_lbl = Some(bc_lbl);
        self.scene_editor_ui.btn_save_scene = Some(b_save);
        Self::append(cx, &card, "scene_editor_nav_row", nav_row);

        Self::label(
            cx,
            &card,
            "scene_editor_title",
            self.tr("3D 场景与空间手柄编辑器", "3D Scene & Gizmo Editor"),
            false,
        );
        // G52: First-class SimulatorBackend selector bound to SceneDefinition.simulator
        let sim_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let sim_lbl = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Caption{width:Fit height:Fit max_lines:1 text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        sim_lbl.set_text(cx, self.tr("仿真器", "Simulator"));
        let sim_pick = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:Fill height:30 labels:["MuJoCo","DSIM (Isaac Sim)","DoRobot Nexus"]}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let sim_idx = SimulatorBackend::ALL
            .iter()
            .position(|b| *b == self.scene_editor_ui.selected_simulator)
            .unwrap_or(0);
        sim_pick.as_drop_down().set_selected_item(cx, sim_idx);
        Self::append(cx, &sim_row, "scene_simulator_lbl", sim_lbl);
        Self::append(cx, &sim_row, "scene_simulator_pick", sim_pick.clone());
        self.scene_editor_ui.scene_simulator_pick = Some(sim_pick);
        Self::append(cx, &card, "scene_simulator_row", sim_row);

        let edit_box = self.column(cx);
        edit_box.set_visible(cx, !self.scene_editor_ui.list_mode);

        let rp_lbl = Self::label(cx, &edit_box, "scene_robot_preview_lbl", "", true);
        self.scene_editor_ui.robot_preview_lbl = Some(rp_lbl);

        let hud = Self::label(cx, &edit_box, "scene_modal_hud_lbl", "", true);
        self.scene_editor_ui.modal_hud_lbl = Some(hud);

        // Gizmo / Props / External mesh grouped into a SubCard
        let tools_sub = style::make_web_subcard(cx, light);
        let gizmo_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right{wrap:true} spacing:4}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let b_move = se_btn(cx, self.tr("移动", "Move"));
        let b_rot = se_btn(cx, self.tr("旋转", "Rotate"));
        let b_scale = se_btn(cx, self.tr("缩放", "Scale"));
        let b_space = se_btn(cx, "World");
        let b_snap = se_btn(cx, self.tr("吸附: 关", "Snap: Off"));
        let b_dup = se_btn(cx, self.tr("复制 Shift+D", "Dup"));
        let b_undo = se_btn(cx, self.tr("撤销 Ctrl+Z", "Undo"));
        let b_redo = se_btn(cx, self.tr("重做", "Redo"));
        for (id, b) in [
            ("scene_gizmo_move", &b_move),
            ("scene_gizmo_rotate", &b_rot),
            ("scene_gizmo_scale", &b_scale),
            ("scene_gizmo_space", &b_space),
            ("scene_gizmo_snap", &b_snap),
            ("scene_btn_duplicate", &b_dup),
            ("scene_btn_undo", &b_undo),
            ("scene_btn_redo", &b_redo),
        ] {
            Self::append(cx, &gizmo_row, id, b.clone());
        }
        self.scene_editor_ui.btn_gizmo_move = Some(b_move);
        self.scene_editor_ui.btn_gizmo_rotate = Some(b_rot);
        self.scene_editor_ui.btn_gizmo_scale = Some(b_scale);
        self.scene_editor_ui.btn_coord_space = Some(b_space);
        self.scene_editor_ui.btn_snap_toggle = Some(b_snap);
        self.scene_editor_ui.btn_duplicate = Some(b_dup);
        self.scene_editor_ui.btn_undo = Some(b_undo);
        self.scene_editor_ui.btn_redo = Some(b_redo);
        self.scene_editor_ui.btn_focus = None;
        Self::append(cx, &tools_sub, "scene_gizmo_row", gizmo_row);

        let prop_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right{wrap:true} spacing:4}
            });
            WidgetRef::script_from_value(vm, v)
        });
        for (id, label, kind) in [
            ("scene_prop_add_box", "+ Box", PrimitiveKind::Box),
            ("scene_prop_add_cylinder", "+ Cyl", PrimitiveKind::Cylinder),
            ("scene_prop_add_sphere", "+ Sphere", PrimitiveKind::Sphere),
            ("scene_prop_add_table", "+ Table", PrimitiveKind::Table),
            ("scene_prop_add_pad", "+ Pad", PrimitiveKind::TargetPad),
        ] {
            let b = se_btn(cx, label);
            Self::append(cx, &prop_row, id, b.clone());
            self.scene_editor_ui.prop_btns.push((b, kind));
        }
        Self::append(cx, &tools_sub, "scene_prop_row", prop_row);

        // G12 + G27: External STL/OBJ prop import split into two clean rows
        let mesh_path_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let m_inp = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Input{width:Fill height:30 empty_text:"外部模型路径 (.stl / .obj)"}
            });
            WidgetRef::script_from_value(vm, v)
        });
        m_inp.as_text_input().set_empty_text(
            cx,
            self.tr("外部模型路径 (.stl / .obj)", "External mesh path (.stl / .obj)")
                .into(),
        );
        Self::append(cx, &mesh_path_row, "scene_mesh_path_input", m_inp.clone());
        Self::append(cx, &tools_sub, "scene_mesh_path_row", mesh_path_row);

        let mesh_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let unit_lbl = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Caption{width:Fit height:Fit max_lines:1 text:""}
            });
            WidgetRef::script_from_value(vm, v)
        });
        unit_lbl.set_text(cx, self.tr("单位", "Unit"));
        let m_unit = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Pick{width:88 height:28 labels:["m","cm","mm"]}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let m_btn = se_btn(cx, self.tr("+ 导入 STL/OBJ", "+ Import Mesh"));
        Self::append(cx, &mesh_row, "scene_mesh_unit_lbl", unit_lbl);
        Self::append(cx, &mesh_row, "scene_mesh_unit_pick", m_unit.clone());
        Self::append(cx, &mesh_row, "scene_btn_import_mesh", m_btn.clone());
        self.scene_editor_ui.mesh_path_input = Some(m_inp);
        self.scene_editor_ui.mesh_unit_pick = Some(m_unit);
        self.scene_editor_ui.btn_import_mesh = Some(m_btn);
        Self::append(cx, &tools_sub, "scene_mesh_import_row", mesh_row);
        Self::append(cx, &edit_box, "scene_tools_subcard", tools_sub);

        let outliner_sub = style::make_web_subcard(cx, light);
        let outliner = self.column(cx);
        Self::append(cx, &outliner_sub, "scene_outliner_list", outliner.clone());
        Self::append(cx, &edit_box, "scene_outliner_subcard", outliner_sub);
        self.scene_editor_ui.outliner_box = Some(outliner);

        // Contextual selected-target subcard header
        let sel_sub = style::make_web_subcard(cx, light);
        let sel_hdr = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let sel_chip = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.StatusChip{}
            });
            WidgetRef::script_from_value(vm, v)
        });
        style::set_chip_tone(
            cx,
            &sel_chip,
            self.tr("当前选中：主机器人", "Selected: Principal Robot"),
            light,
            0,
        );
        let b_desel = se_btn(cx, self.tr("切回主机器人 ✕", "Back to Robot ✕"));
        b_desel.set_visible(cx, false);
        Self::append(cx, &sel_hdr, "scene_sel_target_chip", sel_chip.clone());
        Self::append(cx, &sel_hdr, "scene_btn_desel_prop", b_desel.clone());
        Self::append(cx, &sel_sub, "scene_sel_hdr", sel_hdr);
        self.scene_editor_ui.selected_target_chip = Some(sel_chip);
        self.scene_editor_ui.btn_deselect_prop = Some(b_desel);
        Self::append(cx, &edit_box, "scene_sel_subcard", sel_sub);

        // Numeric transform inspector grouped inside a SubCard (full Roll°/Pitch°/Yaw° labels)
        let xform_sub = style::make_web_subcard(cx, light);
        let insp_ids = [
            "scene_insp_pos_x", "scene_insp_pos_y", "scene_insp_pos_z",
            "scene_insp_rot_r", "scene_insp_rot_p", "scene_insp_rot_y",
            "scene_insp_scale_x", "scene_insp_scale_y", "scene_insp_scale_z",
        ];
        let insp_lbls = ["X", "Y", "Z", "R", "P", "Y", "X", "Y", "Z"];
        let group_titles = [
            self.tr("位置 Pos (m)", "Position (m)"),
            self.tr("旋转 Rot (rad)", "Rotation (rad)"),
            self.tr("尺寸 Scale (m)", "Scale (m)"),
        ];
        for group in 0..3 {
            Self::label(cx, &xform_sub, &format!("scene_insp_hdr_{group}"), group_titles[group], true);
            let r = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            for k in 0..3 {
                let idx = group * 3 + k;
                let lbl = se_axis_lbl(cx, insp_lbls[idx]);
                Self::append(cx, &r, &format!("{}_lbl", insp_ids[idx]), lbl);
                let inp = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.Input{width:Fill height:30}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                Self::append(cx, &r, insp_ids[idx], inp.clone());
                self.scene_editor_ui.insp_inputs[idx] = Some(inp);
            }
            Self::append(cx, &xform_sub, &format!("scene_insp_row_{group}"), r);
            if group == 1 {
                let sl_names = ["Roll°", "Pitch°", "Yaw°"];
                for k in 0..3 {
                    let sr = cx.with_vm(|vm| {
                        let v = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
                        });
                        WidgetRef::script_from_value(vm, v)
                    });
                    let sl_lbl = se_rpy_lbl(cx, sl_names[k]);
                    let sl = cx.with_vm(|vm| {
                        let v = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            mod.widgets.web.Slider{min:-180.0 max:180.0 step:1.0}
                        });
                        WidgetRef::script_from_value(vm, v)
                    });
                    Self::append(cx, &sr, &format!("scene_rot_sl_lbl_{k}"), sl_lbl);
                    Self::append(cx, &sr, &format!("scene_rot_sl_{k}"), sl.clone());
                    self.scene_editor_ui.rot_sliders[k] = Some(sl);
                    Self::append(cx, &xform_sub, &format!("scene_rot_sl_row_{k}"), sr);
                }
            }
        }

        let act_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let b_apply = se_btn(cx, self.tr("应用变换", "Apply"));
        let b_gnd = se_btn(cx, self.tr("贴地", "Ground"));
        let b_surf = se_btn(cx, self.tr("贴面", "Surface"));
        let b_del = se_soft_danger_btn(cx, self.tr("删除", "Delete"));
        Self::append(cx, &act_row, "scene_btn_apply_transform", b_apply.clone());
        Self::append(cx, &act_row, "scene_btn_snap_ground", b_gnd.clone());
        Self::append(cx, &act_row, "scene_btn_snap_surface", b_surf.clone());
        Self::append(cx, &act_row, "scene_btn_delete_prop", b_del.clone());
        self.scene_editor_ui.btn_apply_transform = Some(b_apply);
        self.scene_editor_ui.btn_snap_ground = Some(b_gnd);
        self.scene_editor_ui.btn_snap_surface = Some(b_surf);
        self.scene_editor_ui.btn_delete_prop = Some(b_del);
        Self::append(cx, &xform_sub, "scene_editor_actions", act_row);
        Self::append(cx, &edit_box, "scene_xform_subcard", xform_sub);

        Self::label(
            cx,
            &edit_box,
            "scene_editor_shortcut_hint",
            self.tr(
                "左键拖拽3D手柄操作 · G/R/S+X/Y/Z · Shift+D复制 · Ctrl+Z/Ctrl+Shift+Z · F聚焦 · 1/3/7/0视角",
                "Drag 3D gizmo · G/R/S+X/Y/Z · Shift+D dup · Ctrl+Z/Ctrl+Shift+Z · F focus · 1/3/7/0",
            ),
            true,
        );
        Self::append(cx, &card, "scene_editor_body", edit_box);
        Self::append(cx, parent, "scene_editor_card", card);
    }

    fn poll_robot_preview(&mut self, cx: &mut Cx) {
        let Some(rx) = self.scene_editor_ui.robot_preview_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(RobotPreviewOutcome::Ready { key, robot, is_proxy }) => {
                self.scene_editor_ui.robot_preview_rx = None;
                if self.scene_editor_ui.loaded_robot_key.as_deref() != Some(&key) {
                    return;
                }
                match robot {
                    Ok(r) => {
                        let vp = self.root.widget(cx, ids!(scene_editor_viewport));
                        let mut foot_offset_z = 0.0f32;
                        if let Some(mut rv) = vp.borrow_mut::<RobotView>() {
                            rv.set_robot(cx, r);
                            let min_z = rv
                                .robot()
                                .map(|robot| robot.bounds_world().0.z)
                                .unwrap_or(0.0);
                            foot_offset_z = if min_z < -0.05 { -min_z } else { 0.0 };
                            rv.set_grid_y(-0.002);
                            let rp = self.scene_editor_ui.state.robot_initial_pose;
                            rv.set_base_pose(
                                cx,
                                [
                                    rp.position[0] as f32,
                                    rp.position[1] as f32,
                                    rp.position[2] as f32 + foot_offset_z,
                                ],
                                rp.quat_xyzw_f32(),
                            );
                        }
                        self.scene_editor_ui.robot_foot_offset_z = foot_offset_z;
                        self.scene_editor_ui.robot_preview_status = if is_proxy {
                            self.tr("主机器人预览：轮廓占位（未找到对应 URDF/MJCF 网格）", "Principal robot: profile proxy silhouette")
                                .into()
                        } else {
                            self.tr("主机器人预览：已加载真实 URDF/MJCF 网格", "Principal robot: real URDF/MJCF loaded")
                                .into()
                        };
                        self.scene_editor_ui.pending_auto_frame = true;
                        vp.redraw(cx);
                        self.root.redraw(cx);
                    }
                    Err(err) => {
                        self.scene_editor_ui.robot_preview_status = format!("Robot preview unavailable: {err}");
                    }
                }
            }
            Err(TryRecvError::Disconnected) => {
                self.scene_editor_ui.robot_preview_rx = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn request_principal_robot_preview(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        scene: &SceneDefinition,
    ) {
        let dev = s.resources.devices.get(&scene.principal_device.key());
        let asset_ref = dev
            .and_then(|d| d.configuration.get("robot_asset"))
            .and_then(|v| serde_json::from_value::<ResourceRef>(v.clone()).ok());
        let asset = asset_ref
            .as_ref()
            .and_then(|r| s.resources.robot_assets.get(&r.key()))
            .cloned();
        let profile_id = dev
            .map(|d| d.contract.robot_profile.clone())
            .unwrap_or_else(|| scene.contract.robot_profile.clone());
        let key = format!(
            "{}|{}|{}",
            scene.principal_device.key(),
            profile_id,
            asset.as_ref().map(|a| a.content_sha256.as_str()).unwrap_or("builtin")
        );
        let vp_has_robot = self
            .root
            .widget(cx, ids!(scene_editor_viewport))
            .borrow::<RobotView>()
            .is_some_and(|rv| rv.robot().is_some());
        if self.scene_editor_ui.loaded_robot_key.as_deref() == Some(&key)
            && (vp_has_robot || self.scene_editor_ui.robot_preview_rx.is_some())
        {
            return;
        }
        self.scene_editor_ui.loaded_robot_key = Some(key.clone());
        self.scene_editor_ui.robot_preview_status = self
            .tr("正在加载主机器人预览…", "Loading principal robot preview…")
            .into();
        self.scene_editor_ui.robot_preview_rx = Some(spawn_robot_preview_load(
            s.data_root.clone(),
            key,
            profile_id,
            asset,
        ));
    }

    pub(super) fn sync_scene_editor_ui(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let show_se = self.section == Section::Scene && !self.scene_editor_ui.list_mode;
        self.apply_master_list_visibility(cx);
        let se_vp = self.root.widget(cx, ids!(scene_editor_viewport));
        if !se_vp.is_empty() {
            se_vp.set_visible(cx, show_se);
        }
        let ov_vp = self.root.widget(cx, ids!(robotics_overview));
        if !ov_vp.is_empty() {
            ov_vp.set_visible(cx, !show_se && self.section != Section::Data);
        }
        if self.section != Section::Scene {
            return;
        }
        if self.scene_editor_ui.list_mode {
            self.rebuild_scene_cards(cx, s);
            return;
        }
        if let Some(sel) = self.selected(Kind::Scene) {
            let key = sel.key();
            if self.scene_editor_ui.loaded_scene_key.as_deref() != Some(&key) {
                self.scene_editor_ui.loaded_scene_key = Some(key.clone());
                self.scene_editor_ui.last_inspector_sig.clear();
                self.scene_editor_ui.last_outliner_sig.clear();
                if let Some(scene) = s.resources.scenes.get(&key) {
                    self.scene_editor_ui.selected_simulator = scene.simulator;
                    if let Some(pk) = &self.scene_editor_ui.scene_simulator_pick {
                        let sim_idx = SimulatorBackend::ALL
                            .iter()
                            .position(|b| *b == scene.simulator)
                            .unwrap_or(0);
                        pk.as_drop_down().set_selected_item(cx, sim_idx);
                    }
                    self.scene_editor_ui
                        .state
                        .load_from_scene(&scene.props, scene.robot_initial_pose);
                    self.request_principal_robot_preview(cx, s, scene);
                    self.scene_editor_ui.pending_auto_frame = true;
                }
            } else if let Some(scene) = s.resources.scenes.get(&key) {
                self.request_principal_robot_preview(cx, s, scene);
            }
        }
        self.poll_robot_preview(cx);

        if let Some(lbl) = &self.scene_editor_ui.robot_preview_lbl {
            lbl.set_visible(cx, !self.scene_editor_ui.robot_preview_status.is_empty());
            lbl.set_text(cx, &self.scene_editor_ui.robot_preview_status);
        }
        if let Some(hud) = &self.scene_editor_ui.modal_hud_lbl {
            let txt = self.scene_editor_ui.state.modal_hud_text(self.en);
            hud.set_visible(cx, !txt.is_empty());
            hud.set_text(cx, &txt);
        }
        // Sync gizmo toolbar labels to active mode/space/snap
        let mode = self.scene_editor_ui.state.gizmo_mode;
        if let Some(b) = &self.scene_editor_ui.btn_gizmo_move {
            b.set_text(
                cx,
                if mode == GizmoMode::Move {
                    self.tr("● 移动", "● Move")
                } else {
                    self.tr("移动", "Move")
                },
            );
        }
        if let Some(b) = &self.scene_editor_ui.btn_gizmo_rotate {
            b.set_text(
                cx,
                if mode == GizmoMode::Rotate {
                    self.tr("● 旋转", "● Rotate")
                } else {
                    self.tr("旋转", "Rotate")
                },
            );
        }
        if let Some(b) = &self.scene_editor_ui.btn_gizmo_scale {
            b.set_text(
                cx,
                if mode == GizmoMode::Scale {
                    self.tr("● 缩放", "● Scale")
                } else {
                    self.tr("缩放", "Scale")
                },
            );
        }
        if let Some(b) = &self.scene_editor_ui.btn_coord_space {
            b.set_text(
                cx,
                match self.scene_editor_ui.state.coord_space {
                    CoordSpace::World => "World",
                    CoordSpace::Local => "Local",
                },
            );
        }
        if let Some(b) = &self.scene_editor_ui.btn_snap_toggle {
            b.set_text(
                cx,
                if self.scene_editor_ui.state.snap.enabled {
                    self.tr("吸附: 开", "Snap: On")
                } else {
                    self.tr("吸附: 关", "Snap: Off")
                },
            );
        }

        // Rebuild outliner only when selection/list changes
        let out_sig = format!(
            "{}|{}|{:?}|{}",
            self.scene_editor_ui.state.robot_selected,
            self.scene_editor_ui.state.selected_idx.map(|i| i as i32).unwrap_or(-1),
            self.scene_editor_ui
                .state
                .objects
                .iter()
                .map(|o| (&o.id, &o.name))
                .collect::<Vec<_>>(),
            self.en
        );
        if out_sig != self.scene_editor_ui.last_outliner_sig {
            self.scene_editor_ui.last_outliner_sig = out_sig;
            if let Some(outliner) = &self.scene_editor_ui.outliner_box {
                if let Some(mut v) = outliner.borrow_mut::<View>() {
                    v.children.clear();
                }
                self.scene_editor_ui.outliner_btns.clear();
                let r_prefix = if self.scene_editor_ui.state.robot_selected {
                    "● "
                } else {
                    "○ "
                };
                let r_btn = se_btn(
                    cx,
                    &format!(
                        "{r_prefix}{}",
                        self.tr("主机器人 · 初始位姿", "Principal Robot · Initial Pose")
                    ),
                );
                Self::append(cx, outliner, "scene_outliner_robot", r_btn.clone());
                self.scene_editor_ui.outliner_robot_btn = Some(r_btn);
                for (i, obj) in self.scene_editor_ui.state.objects.iter().enumerate() {
                    let prefix = if !self.scene_editor_ui.state.robot_selected
                        && self.scene_editor_ui.state.selected_idx == Some(i)
                    {
                        "● "
                    } else {
                        "○ "
                    };
                    let b = se_btn(cx, &format!("{prefix}{} ({})", obj.name, obj.id));
                    Self::append(cx, outliner, &format!("scene_outliner_item_{i}"), b.clone());
                    self.scene_editor_ui.outliner_btns.push((b, i));
                }
                let light = style::theme_key(cx, &self.root).0;
                style::apply_theme(cx, outliner, light);
            }
        }

        if self.scene_editor_ui.list_mode {
            self.rebuild_scene_cards(cx, s);
        }

        // G13 fix: refresh inspector whenever selection or transform changes,
        // skipping only the single TextInput currently holding keyboard focus.
        self.sync_inspector_values(cx);
        self.push_external_props_to_viewport(cx);
        if self.scene_editor_ui.pending_auto_frame && show_se {
            self.scene_editor_ui.pending_auto_frame = false;
            let (mut bmin, mut bmax) = self.scene_editor_ui.state.scene_world_aabb();
            let foot_z = self.scene_editor_ui.robot_foot_offset_z;
            if let Some(mut rv) = self
                .root
                .widget(cx, ids!(scene_editor_viewport))
                .borrow_mut::<RobotView>()
            {
                if let Some(r) = rv.robot() {
                    let (rmin, rmax) = r.bounds_world();
                    let rp = self.scene_editor_ui.state.robot_initial_pose.position;
                    for k in 0..3 {
                        let oz = if k == 2 { rp[k] as f32 + foot_z } else { rp[k] as f32 };
                        bmin[k] = bmin[k].min(rmin[k] + oz);
                        bmax[k] = bmax[k].max(rmax[k] + oz);
                    }
                }
                rv.focus_world_bounds(cx, bmin, bmax);
            }
        }
    }

    fn sync_inspector_values(&mut self, cx: &mut Cx) {
        let is_robot = self.scene_editor_ui.state.robot_selected;
        let light = style::theme_key(cx, &self.root).0;
        if let Some(bc) = &self.scene_editor_ui.editor_breadcrumb_lbl {
            let txt = self
                .selected(Kind::Scene)
                .map(|r| {
                    format!(
                        "{} {} [{}]",
                        self.tr("当前场景：", "Scene: "),
                        r.key(),
                        self.scene_editor_ui.selected_simulator.label()
                    )
                })
                .unwrap_or_else(|| {
                    format!(
                        "{} [{}]",
                        self.tr("当前场景：新建草稿", "Scene: New Draft"),
                        self.scene_editor_ui.selected_simulator.label()
                    )
                });
            bc.set_text(cx, &txt);
        }
        if let Some(chip) = &self.scene_editor_ui.selected_target_chip {
            let label = if is_robot {
                self.tr("当前选中：主机器人", "Selected: Principal Robot").to_string()
            } else if let Some(i) = self.scene_editor_ui.state.selected_idx {
                let name = self
                    .scene_editor_ui
                    .state
                    .objects
                    .get(i)
                    .map(|o| o.name.as_str())
                    .unwrap_or("prop");
                let short_name = style::truncate_display_units(name, 16);
                format!("{} #{i} {short_name}", self.tr("当前选中：道具", "Selected: Prop"))
            } else {
                self.tr("未选中对象", "Nothing Selected").to_string()
            };
            style::set_chip_tone(cx, chip, &label, light, if is_robot { 0 } else { 1 });
        }
        if let Some(desel) = &self.scene_editor_ui.btn_deselect_prop {
            desel.set_visible(cx, !is_robot && self.scene_editor_ui.state.selected_idx.is_some());
        }
        let vals_opt: Option<([f32; 9], String)> = if is_robot {
            let p = self.scene_editor_ui.state.robot_initial_pose;
            let vals = [
                p.position[0] as f32,
                p.position[1] as f32,
                p.position[2] as f32,
                p.rpy_rad[0] as f32,
                p.rpy_rad[1] as f32,
                p.rpy_rad[2] as f32,
                1.0,
                1.0,
                1.0,
            ];
            let sig = format!(
                "robot|{:.3}|{:.3}|{:.3}|{:.3}|{:.3}|{:.3}",
                vals[0], vals[1], vals[2], vals[3], vals[4], vals[5]
            );
            Some((vals, sig))
        } else {
            self.scene_editor_ui
                .state
                .selected_idx
                .and_then(|i| self.scene_editor_ui.state.objects.get(i).map(|o| (i, o)))
                .map(|(i, o)| {
                    let vals = [
                        o.position[0], o.position[1], o.position[2],
                        o.rpy_rad[0], o.rpy_rad[1], o.rpy_rad[2],
                        o.scale[0], o.scale[1], o.scale[2],
                    ];
                    let sig = format!(
                        "prop:{i}:{}:{:.3}|{:.3}|{:.3}|{:.3}|{:.3}|{:.3}|{:.3}|{:.3}|{:.3}",
                        o.id, vals[0], vals[1], vals[2], vals[3], vals[4], vals[5], vals[6], vals[7], vals[8]
                    );
                    (vals, sig)
                })
        };
        if let Some((vals, sig)) = vals_opt {
            if sig != self.scene_editor_ui.last_inspector_sig {
                self.scene_editor_ui.last_inspector_sig = sig;
                let focused = cx.key_focus();
                for (i, val) in vals.into_iter().enumerate() {
                    if let Some(inp) = &self.scene_editor_ui.insp_inputs[i] {
                        if !focused.is_empty() && focused == inp.area() {
                            continue;
                        }
                        inp.set_text(cx, &format!("{val:.3}"));
                        inp.as_text_input()
                            .set_is_read_only(cx, is_robot && i >= 6);
                    }
                    if (3..6).contains(&i) {
                        if let Some(sl) = &self.scene_editor_ui.rot_sliders[i - 3] {
                            let mut deg = (val as f64).to_degrees().rem_euclid(360.0);
                            if deg > 180.0 + 1e-3 {
                                deg -= 360.0;
                            } else if deg > 180.0 {
                                deg = 180.0;
                            }
                            sl.as_slider().set_value(cx, deg);
                        }
                    }
                }
            }
        }
    }

    fn push_external_props_to_viewport(&mut self, cx: &mut Cx) {
        let vp = self.root.widget(cx, ids!(scene_editor_viewport));
        let Some(mut rv) = vp.borrow_mut::<RobotView>() else {
            return;
        };
        if !self.scene_editor_ui.mesh_uploaded {
            let flat = |v: &[[f32; 3]]| -> Vec<f32> { v.iter().flat_map(|p| *p).collect() };
            let (b_pos, b_nrm, b_idx) = unit_box_mesh();
            let (bp, bn) = (flat(&b_pos), flat(&b_nrm));
            for key in [0x5101u64, 0x5104, 0x5105, 0x5106] {
                rv.upsert_external_mesh(cx, key, &bp, &bn, &b_idx);
            }
            let (c_pos, c_nrm, c_idx) = unit_cylinder_mesh();
            rv.upsert_external_mesh(cx, 0x5102, &flat(&c_pos), &flat(&c_nrm), &c_idx);
            let (s_pos, s_nrm, s_idx) = unit_sphere_mesh();
            rv.upsert_external_mesh(cx, 0x5103, &flat(&s_pos), &flat(&s_nrm), &s_idx);

            for (key, (p, n, i)) in [
                (GIZMO_MESH_SHAFT, gizmo_shaft_mesh()),
                (GIZMO_MESH_CONE, gizmo_cone_mesh()),
                (GIZMO_MESH_PLANE, gizmo_plane_mesh()),
                (GIZMO_MESH_RING, gizmo_ring_mesh()),
                (GIZMO_MESH_CUBE, gizmo_cube_mesh()),
                (GIZMO_MESH_CHEVRON, gizmo_chevron_mesh()),
            ] {
                rv.upsert_external_mesh(cx, key, &flat(&p), &flat(&n), &i);
            }
            self.scene_editor_ui.mesh_uploaded = true;
        }
        // Keep principal robot base pose synchronized every frame.
        let rp = self.scene_editor_ui.state.robot_initial_pose;
        rv.set_base_pose(
            cx,
            [
                rp.position[0] as f32,
                rp.position[1] as f32,
                rp.position[2] as f32 + self.scene_editor_ui.robot_foot_offset_z,
            ],
            rp.quat_xyzw_f32(),
        );
        let cam_eye = rv.camera_eye_z_up();

        for (key, (_mesh_key, _mesh, uploaded)) in &mut self.scene_editor_ui.custom_meshes {
            if !*uploaded {
                let flat = |v: &[[f32; 3]]| -> Vec<f32> { v.iter().flat_map(|p| *p).collect() };
                rv.upsert_external_mesh(cx, *_mesh_key, &flat(&_mesh.positions), &flat(&_mesh.normals), &_mesh.indices);
                *uploaded = true;
                let _ = key;
            }
        }
        let sel_idx = if self.scene_editor_ui.state.robot_selected {
            None
        } else {
            self.scene_editor_ui.state.selected_idx
        };
        let mut items: Vec<ExternalItem> = self
            .scene_editor_ui
            .state
            .objects
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let mut color = o.color_rgba;
                if sel_idx == Some(i) {
                    color[0] = (color[0] * 1.15).min(1.0);
                    color[1] = (color[1] * 1.15).min(1.0);
                    color[2] = (color[2] * 1.15).min(1.0);
                }
                let mesh_key = match &o.primitive {
                    PrimitiveKind::StlMesh { rel_path } => self
                        .scene_editor_ui
                        .custom_meshes
                        .get(rel_path)
                        .map(|(k, _, _)| *k)
                        .unwrap_or(0x5106),
                    other => other.mesh_key(),
                };
                ExternalItem {
                    mesh_key,
                    transform: o.transform_col_major(),
                    scale: o.scale,
                    color,
                    roughness: 0.55,
                    metallic: 0.1,
                }
            })
            .collect();

        // Render ground compass ring & outer heading chevron (G11/G56: no double red cone overlap)
        items.extend(robot_foot_marker_items(
            &rp,
            self.scene_editor_ui.state.robot_selected,
        ));

        // Render Blender-style 3D Gizmo on selected entity (G13)
        if let Some((origin, rot)) = self.scene_editor_ui.state.selected_origin_and_rot() {
            let g_scale = gizmo_scale_for_camera(origin, cam_eye);
            let active_h = self.scene_editor_ui.state.active_drag.as_ref().map(|d| d.handle);
            let mode = self.scene_editor_ui.state.gizmo_mode;
            let effective_mode = if self.scene_editor_ui.state.robot_selected && mode == GizmoMode::Scale {
                GizmoMode::Move
            } else {
                mode
            };
            items.extend(gizmo_items(
                origin,
                rot,
                effective_mode,
                self.scene_editor_ui.state.coord_space,
                g_scale,
                self.scene_editor_ui.state.hovered_handle,
                active_h,
            ));
        }

        rv.set_external_items(cx, items);
    }

    fn flush_scene_editor_to_form(&mut self, cx: &mut Cx) {
        let mut props = self.json("props").unwrap_or_else(|_| serde_json::json!({}));
        let mut layout = self.json("layout").unwrap_or_else(|_| serde_json::json!({}));
        self.scene_editor_ui.state.write_to_props(&mut props);
        self.scene_editor_ui
            .state
            .write_instances_to_layout(&mut layout);
        self.set_field(cx, "props", &serde_json::to_string_pretty(&props).unwrap_or_default());
        self.set_field(cx, "layout", &serde_json::to_string_pretty(&layout).unwrap_or_default());
    }

    pub(super) fn focus_selected_in_viewport(&mut self, cx: &mut Cx) {
        let (bmin, bmax) = self
            .scene_editor_ui
            .state
            .selected_world_aabb()
            .unwrap_or_else(|| self.scene_editor_ui.state.scene_world_aabb());
        if let Some(mut rv) = self
            .root
            .widget(cx, ids!(scene_editor_viewport))
            .borrow_mut::<RobotView>()
        {
            rv.focus_world_bounds(cx, bmin, bmax);
        }
    }

    pub(super) fn handle_scene_editor_key(
        &mut self,
        cx: &mut Cx,
        key: style::SceneEditorKey,
    ) -> bool {
        if self.section != Section::Scene {
            return false;
        }
        use style::SceneEditorKey as K;
        match key {
            K::Grab => {
                self.scene_editor_ui.state.gizmo_mode = GizmoMode::Move;
                self.scene_editor_ui.state.begin_modal(TransformOp::Grab);
            }
            K::Rotate => {
                self.scene_editor_ui.state.gizmo_mode = GizmoMode::Rotate;
                self.scene_editor_ui.state.begin_modal(TransformOp::Rotate);
            }
            K::Scale => {
                self.scene_editor_ui.state.gizmo_mode = GizmoMode::Scale;
                self.scene_editor_ui.state.begin_modal(TransformOp::Scale);
            }
            K::AxisX => self.scene_editor_ui.state.toggle_axis(AxisConstraint::X),
            K::AxisY => self.scene_editor_ui.state.toggle_axis(AxisConstraint::Y),
            K::AxisZ => self.scene_editor_ui.state.toggle_axis(AxisConstraint::Z),
            K::NudgePos { fine } => self.scene_editor_ui.state.apply_modal_delta(0.10, fine),
            K::NudgeNeg { fine } => self.scene_editor_ui.state.apply_modal_delta(-0.10, fine),
            K::Confirm => {
                if self.scene_editor_ui.state.confirm_modal() {
                    self.flush_scene_editor_to_form(cx);
                }
            }
            K::Cancel => {
                if self.scene_editor_ui.state.cancel_gizmo_drag() {
                    if let Some(mut rv) = self
                        .root
                        .widget(cx, ids!(scene_editor_viewport))
                        .borrow_mut::<RobotView>()
                    {
                        rv.set_orbit_locked(false);
                    }
                } else {
                    self.scene_editor_ui.state.cancel_modal();
                }
            }
            K::Undo => {
                if self.scene_editor_ui.state.undo() {
                    self.scene_editor_ui.last_inspector_sig.clear();
                    self.flush_scene_editor_to_form(cx);
                }
            }
            K::Redo => {
                if self.scene_editor_ui.state.redo() {
                    self.scene_editor_ui.last_inspector_sig.clear();
                    self.flush_scene_editor_to_form(cx);
                }
            }
            K::Duplicate => {
                if self.scene_editor_ui.state.duplicate_selected() {
                    self.scene_editor_ui.last_inspector_sig.clear();
                    self.flush_scene_editor_to_form(cx);
                }
            }
            K::FocusSelected => self.focus_selected_in_viewport(cx),
            K::ViewFront | K::ViewRight | K::ViewTop | K::ViewIso => {
                let preset = match key {
                    K::ViewFront => CameraViewPreset::Front,
                    K::ViewRight => CameraViewPreset::RightSide,
                    K::ViewTop => CameraViewPreset::Top,
                    _ => CameraViewPreset::Isometric,
                };
                self.scene_editor_ui.state.last_view_preset = Some(preset);
                let (yaw, pitch) = preset.yaw_pitch();
                if let Some(mut rv) = self
                    .root
                    .widget(cx, ids!(scene_editor_viewport))
                    .borrow_mut::<RobotView>()
                {
                    rv.set_view_angles(cx, yaw, pitch);
                }
            }
        }
        self.root.redraw(cx);
        true
    }

    pub(super) fn handle_scene_editor_pointer(
        &mut self,
        cx: &mut Cx,
        kind: style::ScenePointerKind,
        abs: DVec2,
        secondary: bool,
        shift: bool,
    ) -> bool {
        if self.section != Section::Scene || self.scene_editor_ui.list_mode {
            return false;
        }
        let vp_ref = self.root.widget(cx, ids!(scene_editor_viewport));
        let (ray, cam_eye) = {
            let Some(rv) = vp_ref.borrow::<RobotView>() else {
                return false;
            };
            (rv.screen_ray_z_up(abs), rv.camera_eye_z_up())
        };
        match kind {
            style::ScenePointerKind::Down => {
                if self.scene_editor_ui.state.modal.is_some() {
                    if secondary {
                        self.scene_editor_ui.state.cancel_modal();
                    } else if self.scene_editor_ui.state.confirm_modal() {
                        self.flush_scene_editor_to_form(cx);
                    }
                    self.root.redraw(cx);
                    return true;
                }
                if secondary {
                    if self.scene_editor_ui.state.cancel_gizmo_drag() {
                        if let Some(mut rv) = vp_ref.borrow_mut::<RobotView>() {
                            rv.set_orbit_locked(false);
                        }
                        self.root.redraw(cx);
                        return true;
                    }
                    return false;
                }
                let Some((origin, dir)) = ray else {
                    return false;
                };
                // 1) Try picking active 3D gizmo handle first!
                if let Some((g_orig, g_rot)) = self.scene_editor_ui.state.selected_origin_and_rot() {
                    let g_scale = gizmo_scale_for_camera(g_orig, cam_eye);
                    let mode = self.scene_editor_ui.state.gizmo_mode;
                    let eff_mode = if self.scene_editor_ui.state.robot_selected && mode == GizmoMode::Scale {
                        GizmoMode::Move
                    } else {
                        mode
                    };
                    if let Some(handle) = pick_gizmo_handle(
                        origin,
                        dir,
                        g_orig,
                        g_rot,
                        eff_mode,
                        self.scene_editor_ui.state.coord_space,
                        g_scale,
                    ) {
                        if self.scene_editor_ui.state.begin_gizmo_drag(handle, origin, dir, cam_eye) {
                            if let Some(mut rv) = vp_ref.borrow_mut::<RobotView>() {
                                rv.set_orbit_locked(true);
                            }
                            self.root.redraw(cx);
                            return true;
                        }
                    }
                }
                // 2) Try picking a scene prop OBB.
                if let Some(hit_idx) = pick_object(origin, dir, &self.scene_editor_ui.state.objects) {
                    self.scene_editor_ui.state.select_prop(hit_idx);
                    self.scene_editor_ui.last_inspector_sig.clear();
                    self.root.redraw(cx);
                    return true;
                }
                // 3) Try picking the principal robot bounding box.
                let rp = self.scene_editor_ui.state.robot_initial_pose;
                let proxy = SceneObject3D {
                    id: "principal-robot-pick".into(),
                    name: "Principal Robot".into(),
                    primitive: PrimitiveKind::Box,
                    position: [rp.position[0] as f32, rp.position[1] as f32, rp.position[2] as f32 + 0.68],
                    rpy_rad: [rp.rpy_rad[0] as f32, rp.rpy_rad[1] as f32, rp.rpy_rad[2] as f32],
                    scale: [0.46, 0.56, 1.36],
                    color_rgba: [1.0; 4],
                    locked: false,
                };
                if crate::scene_editor::ray_intersect_obb(origin, dir, &proxy).is_some() {
                    self.scene_editor_ui.state.select_robot();
                    self.scene_editor_ui.last_inspector_sig.clear();
                    self.root.redraw(cx);
                    return true;
                }
                false
            }
            style::ScenePointerKind::Move => {
                let Some((origin, dir)) = ray else {
                    return false;
                };
                if self.scene_editor_ui.state.active_drag.is_some() {
                    if self.scene_editor_ui.state.update_gizmo_drag(origin, dir, shift) {
                        self.root.redraw(cx);
                    }
                    return true;
                }
                let prev = self.scene_editor_ui.state.hovered_handle;
                let next = self
                    .scene_editor_ui
                    .state
                    .selected_origin_and_rot()
                    .and_then(|(g_orig, g_rot)| {
                        let g_scale = gizmo_scale_for_camera(g_orig, cam_eye);
                        let mode = self.scene_editor_ui.state.gizmo_mode;
                        let eff_mode = if self.scene_editor_ui.state.robot_selected && mode == GizmoMode::Scale {
                            GizmoMode::Move
                        } else {
                            mode
                        };
                        pick_gizmo_handle(
                            origin,
                            dir,
                            g_orig,
                            g_rot,
                            eff_mode,
                            self.scene_editor_ui.state.coord_space,
                            g_scale,
                        )
                    });
                if next != prev {
                    self.scene_editor_ui.state.hovered_handle = next;
                    self.root.redraw(cx);
                }
                false
            }
            style::ScenePointerKind::Up => {
                if self.scene_editor_ui.state.active_drag.is_some() {
                    if let Some(mut rv) = vp_ref.borrow_mut::<RobotView>() {
                        rv.set_orbit_locked(false);
                    }
                    if self.scene_editor_ui.state.end_gizmo_drag() {
                        self.scene_editor_ui.last_inspector_sig.clear();
                        self.flush_scene_editor_to_form(cx);
                    }
                    self.root.redraw(cx);
                    return true;
                }
                false
            }
        }
    }

    fn rebuild_scene_cards(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let query = self
            .scene_editor_ui
            .scene_list_search
            .as_ref()
            .map(|w| w.text().trim().to_lowercase())
            .unwrap_or_default();
        let show_arch = self.scene_editor_ui.show_archived_scenes;
        if let Some(b) = &self.scene_editor_ui.btn_scene_show_archived {
            b.set_text(
                cx,
                if show_arch {
                    self.tr("隐藏已归档", "Hide archived")
                } else {
                    self.tr("显示已归档", "Show archived")
                },
            );
        }
        for (idx, target) in [
            (0usize, None),
            (1, Some(SimulatorBackend::Mujoco)),
            (2, Some(SimulatorBackend::DsimIsaac)),
            (3, Some(SimulatorBackend::Nexus)),
        ] {
            if let Some(b) = &self.scene_editor_ui.sim_filter_btns[idx] {
                style::set_toggle_active(cx, b, self.scene_editor_ui.simulator_filter == target);
            }
        }
        if let Some(rr) = &self.scene_editor_ui.scene_rename_row {
            rr.set_visible(cx, self.scene_editor_ui.rename_target_scene.is_some());
        }
        let sim_filter = self.scene_editor_ui.simulator_filter;
        let light = style::theme_key(cx, &self.root).0;
        let inspected_key = self.scene_editor_ui.inspected_scene.as_ref().map(ResourceRef::key);
        let sig = format!(
            "{query}|{show_arch}|{sim_filter:?}|{}|{light}|{inspected_key:?}|{:?}|{:?}|{:?}",
            self.en,
            s.resources
                .scenes
                .values()
                .map(|sc| (&sc.meta.reference.id, sc.meta.reference.version, &sc.meta.name, sc.simulator, sc.builtin_sample))
                .collect::<Vec<_>>(),
            s.resources.archived_scenes,
            self.scene_editor_ui.rename_target_scene
        );
        if sig == self.scene_editor_ui.last_scene_list_sig {
            return;
        }
        self.scene_editor_ui.last_scene_list_sig = sig;
        let Some(container) = self.scene_editor_ui.scene_list_cards_inner.clone() else {
            return;
        };
        style::clear_web_children(cx, &container);
        self.scene_editor_ui.scene_inspect_btns.clear();
        self.scene_editor_ui.scene_list_btns.clear();
        self.scene_editor_ui.scene_create_task_btns.clear();
        self.scene_editor_ui.scene_copy_btns.clear();
        self.scene_editor_ui.scene_clone_btns.clear();
        self.scene_editor_ui.scene_rename_btns.clear();
        self.scene_editor_ui.scene_arch_btns.clear();
        self.scene_editor_ui.scene_del_btns.clear();

        let filtered: Vec<&SceneDefinition> = s
            .resources
            .scenes
            .values()
            .filter(|sc| show_arch || !s.resources.archived_scenes.contains(&sc.meta.reference.key()))
            .filter(|sc| sim_filter.is_none_or(|f| sc.simulator == f))
            .filter(|sc| {
                if query.is_empty() {
                    return true;
                }
                let dev_name = s
                    .resources
                    .devices
                    .get(&sc.principal_device.key())
                    .map(|d| d.meta.name.to_lowercase())
                    .unwrap_or_default();
                sc.meta.name.to_lowercase().contains(&query)
                    || sc.meta.reference.key().to_lowercase().contains(&query)
                    || sc.principal_device.key().to_lowercase().contains(&query)
                    || sc.simulator.label().to_lowercase().contains(&query)
                    || dev_name.contains(&query)
            })
            .collect();

        if filtered.is_empty() {
            Self::label(
                cx,
                &container,
                "scene_cards_empty",
                self.tr("没有匹配的场景", "No matching scenes"),
                true,
            );
            if self.scene_editor_ui.inspected_scene.is_some() {
                self.scene_editor_ui.inspected_scene = None;
            }
            self.rebuild_scene_inspector(cx, s);
            cx.widget_tree_mark_dirty(container.widget_uid());
            return;
        }

        let mut inspected_visible = false;
        let mut grid_cards: Vec<WidgetRef> = Vec::new();
        for (i, sc) in filtered.into_iter().enumerate() {
            let key = sc.meta.reference.key();
            let archived = s.resources.archived_scenes.contains(&key);
            let is_inspected = inspected_key.as_deref() == Some(key.as_str());
            if is_inspected {
                inspected_visible = true;
            }
            let card = style::make_web_surface_card(cx, is_inspected, light);
            let arch_tag = if archived {
                self.tr(" [已归档]", " [Archived]")
            } else {
                ""
            };
            let is_real_scene = sc.meta.reference.id.contains("_real")
                || sc.meta.reference.id.contains("-real-")
                || sc.meta.reference.id.ends_with("-real")
                || sc.meta.name.contains("实机");
            let sim_badge = if is_real_scene {
                self.tr("实机映射", "Real Hardware")
            } else {
                sc.simulator.label()
            };
            let mut thumb_box = style::make_web_subcard(cx, light);
            script_apply_eval!(cx, thumb_box, {
                height: 156.0
                padding: mod.turtle.Inset{left: 4.0 right: 4.0 top: 4.0 bottom: 4.0}
                align: mod.turtle.Align{x: 0.5 y: 0.5}
            });
            let thumb_img = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    Image{width:Fill height:148 fit:ImageFit.Smallest}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let cache_key = format!("se-thumb-{}-{}", sc.meta.reference.key(), sc.simulator.label());
            let (thumb_bytes, has_disk_thumb) =
                if let Some((cached, from_disk)) = self.scene_editor_ui.thumb_cache.get(&cache_key)
                {
                    (Some(cached.clone()), *from_disk)
                } else {
                    let dev = s.resources.devices.get(&sc.principal_device.key());
                    let disk = sc
                        .layout
                        .get("thumbnail_rel_path")
                        .and_then(Value::as_str)
                        .and_then(|rel| read_safe_scene_thumbnail(&s.data_root, rel));
                    let from_disk = disk.is_some();
                    let rendered = disk.or_else(|| {
                        crate::scene_thumbnail::render_scene_thumbnail_jpeg(sc, dev).ok()
                    });
                    match rendered {
                        Some(bytes) => {
                            let arc = std::sync::Arc::new(bytes);
                            self.scene_editor_ui
                                .thumb_cache
                                .insert(cache_key.clone(), (arc.clone(), from_disk));
                            (Some(arc), from_disk)
                        }
                        None => (None, false),
                    }
                };
            let thumb = if has_disk_thumb {
                self.tr("已缓存", "Cached")
            } else if thumb_bytes.is_some() {
                self.tr("内置预览", "Preview")
            } else {
                self.tr("无缩略图", "None")
            };
            if let Some(bytes) = thumb_bytes {
                let _ = thumb_img.as_image().load_image_from_data_async(
                    cx,
                    std::path::Path::new(&format!("{cache_key}.jpg")),
                    bytes,
                );
            }
            Self::append(cx, &thumb_box, &format!("scene_card_thumb_{i}"), thumb_img);
            Self::append(cx, &card, &format!("scene_card_thumb_box_{i}"), thumb_box);
            let card_body = self.column(cx);
            let hdr_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let title_lbl = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Title{width:Fill max_lines:1 text_overflow:Ellipsis text:""}
                });
                WidgetRef::script_from_value(vm, v)
            });
            title_lbl.set_text(cx, &format!("{}{arch_tag}", sc.meta.name));
            let sim_chip = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.StatusChip{}
                });
                WidgetRef::script_from_value(vm, v)
            });
            style::set_chip_tone(
                cx,
                &sim_chip,
                sim_badge,
                light,
                if is_real_scene { 2 } else { 0 },
            );
            Self::append(cx, &hdr_row, &format!("scene_card_title_{i}"), title_lbl);
            Self::append(cx, &hdr_row, &format!("scene_card_sim_{i}"), sim_chip);
            Self::append(cx, &card_body, &format!("scene_card_hdr_{i}"), hdr_row);
            let prop_count = sc
                .props
                .get("objects")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            let tag_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right{wrap:true} spacing:6 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let mc = crate::web_kit::make_mono_chip(cx, &key, light);
            let ot_robot = crate::web_kit::make_outline_tag(cx, &sc.contract.robot_profile, light);
            let ot_props = crate::web_kit::make_outline_tag(
                cx,
                &if self.en {
                    format!("{prop_count} props")
                } else {
                    format!("{prop_count} 道具")
                },
                light,
            );
            Self::append(cx, &tag_row, &format!("scene_card_id_{i}"), mc);
            Self::append(cx, &tag_row, &format!("scene_card_robot_{i}"), ot_robot);
            Self::append(cx, &tag_row, &format!("scene_card_props_{i}"), ot_props);
            if sc.builtin_sample {
                let ot_smp = crate::web_kit::make_outline_tag(
                    cx,
                    self.tr("内置示例", "Sample"),
                    light,
                );
                Self::append(cx, &tag_row, &format!("scene_card_smp_{i}"), ot_smp);
            }
            Self::append(cx, &card_body, &format!("scene_card_tags_{i}"), tag_row);
            let rp = sc.robot_initial_pose.position;
            let yaw_deg = sc.robot_initial_pose.rpy_rad[2].to_degrees();
            let meta_text = if self.en {
                format!(
                    "Pose ({:.2}, {:.2}, {:.2}, {:.0}°) · Thumb: {thumb}",
                    rp[0], rp[1], rp[2], yaw_deg
                )
            } else {
                format!(
                    "初始位姿 ({:.2}, {:.2}, {:.2}, {:.0}°) · 缩略图: {thumb}",
                    rp[0], rp[1], rp[2], yaw_deg
                )
            };
            Self::label(
                cx,
                &card_body,
                &format!("scene_card_meta_{i}"),
                &meta_text,
                true,
            );
            Self::append(cx, &card, &format!("scene_card_body_{i}"), card_body);
            let hl = crate::web_kit::make_web_hairline(cx, light);
            Self::append(cx, &card, &format!("scene_card_hl_{i}"), hl);
            let acts_col = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Down spacing:8}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let primary_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let util_row = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Right{wrap:true} spacing:4 align:Align{y:0.5}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let b_open = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.Primary{width:Fit height:28 min_height:28 padding:Inset{left:12 right:12 top:0 bottom:0}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            b_open.set_text(cx, self.tr("进入 3D 场景编辑", "Open 3D Editor"));
            let mk_card_action = |cx: &mut Cx, label: &str| {
                let b = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        mod.widgets.robotics.Action{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                b.set_text(cx, label);
                b
            };
            let b_insp = mk_card_action(cx, self.tr("查看详情", "Inspect"));
            let b_task = mk_card_action(cx, self.tr("以此创建任务", "Create Task"));
            let b_copy = se_ghost_btn(cx, self.tr("复制 ID", "Copy ID"));
            let b_clone = se_ghost_btn(cx, self.tr("克隆", "Clone"));
            let b_ren = se_ghost_btn(cx, self.tr("改名", "Rename"));
            let b_arch = se_ghost_btn(
                cx,
                if archived {
                    self.tr("恢复", "Restore")
                } else {
                    self.tr("归档", "Archive")
                },
            );
            let b_del = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.SoftDanger{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            b_del.set_text(cx, self.tr("删除", "Delete"));
            for (sid, b) in [("open", &b_open), ("insp", &b_insp), ("task", &b_task)] {
                Self::append(cx, &primary_row, &format!("scene_card_{sid}_{i}"), b.clone());
            }
            let primary_spacer = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:1}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &primary_row, &format!("scene_card_spacer_{i}"), primary_spacer);
            Self::append(cx, &primary_row, &format!("scene_card_del_{i}"), b_del.clone());
            for (sid, b) in [
                ("copy", &b_copy),
                ("clone", &b_clone),
                ("ren", &b_ren),
                ("arch", &b_arch),
            ] {
                Self::append(cx, &util_row, &format!("scene_card_{sid}_{i}"), b.clone());
            }
            Self::append(cx, &acts_col, &format!("scene_card_primary_{i}"), primary_row);
            Self::append(cx, &acts_col, &format!("scene_card_utils_{i}"), util_row);
            Self::append(cx, &card, &format!("scene_card_acts_{i}"), acts_col);
            grid_cards.push(card);

            self.scene_editor_ui.scene_inspect_btns.push((b_insp, sc.meta.reference.clone()));
            self.scene_editor_ui.scene_list_btns.push((b_open, sc.meta.reference.clone()));
            self.scene_editor_ui.scene_create_task_btns.push((b_task, sc.meta.reference.clone()));
            self.scene_editor_ui.scene_copy_btns.push((b_copy, key));
            self.scene_editor_ui.scene_clone_btns.push((b_clone, sc.meta.reference.clone()));
            self.scene_editor_ui.scene_rename_btns.push((b_ren, sc.meta.reference.clone()));
            self.scene_editor_ui.scene_arch_btns.push((b_arch, sc.meta.reference.clone()));
            self.scene_editor_ui.scene_del_btns.push((b_del, sc.meta.reference.clone()));
        }
        crate::web_kit::rebuild_web_grid(cx, &container, grid_cards, 2, 14.0);
        if self.scene_editor_ui.inspected_scene.is_some() && !inspected_visible {
            self.scene_editor_ui.inspected_scene = None;
        }
        self.rebuild_scene_inspector(cx, s);
        cx.widget_tree_mark_dirty(container.widget_uid());
        let light = style::theme_key(cx, &self.root).0;
        style::apply_theme(cx, &container, light);
        container.redraw(cx);
    }

    pub(super) fn rebuild_scene_inspector(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let Some(drawer) = self.scene_editor_ui.scene_list_inspector.clone() else {
            return;
        };
        let Some(sc_ref) = self.scene_editor_ui.inspected_scene.clone() else {
            drawer.set_visible(cx, false);
            self.scene_editor_ui.scene_insp_close_btn = None;
            self.scene_editor_ui.scene_insp_open_btn = None;
            self.scene_editor_ui.scene_insp_task_btn = None;
            self.scene_editor_ui.scene_insp_clone_btn = None;
            self.scene_editor_ui.scene_insp_rename_btn = None;
            self.scene_editor_ui.scene_insp_arch_btn = None;
            self.scene_editor_ui.scene_insp_del_btn = None;
            self.scene_editor_ui.last_scene_insp_sig.clear();
            return;
        };
        let Some(sc) = s.resources.scenes.get(&sc_ref.key()).cloned() else {
            self.scene_editor_ui.inspected_scene = None;
            drawer.set_visible(cx, false);
            self.scene_editor_ui.last_scene_insp_sig.clear();
            return;
        };
        drawer.set_visible(cx, true);
        let light = style::theme_key(cx, &self.root).0;
        let archived = s.resources.archived_scenes.contains(&sc_ref.key());
        let sig = format!("{}|{light}|{archived}|{}|{:?}", sc_ref.key(), self.en, sc.meta.name);
        if sig == self.scene_editor_ui.last_scene_insp_sig {
            return;
        }
        self.scene_editor_ui.last_scene_insp_sig = sig;
        style::clear_web_children(cx, &drawer);
        let (hdr, close_btn) = style::make_web_inspector_header(
            cx,
            sc.simulator.label(),
            0,
            &sc.meta.name,
            light,
        );
        Self::append(cx, &drawer, "scene_insp_hdr", hdr);
        self.scene_editor_ui.scene_insp_close_btn = Some(close_btn);

        let thumb_img = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                Image{width:Fill height:168 fit:ImageFit.Smallest}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let cache_key = format!("se-thumb-{}-{}", sc.meta.reference.key(), sc.simulator.label());
        if let Some((bytes, _)) = self.scene_editor_ui.thumb_cache.get(&cache_key).cloned() {
            let _ = thumb_img.as_image().load_image_from_data_async(
                cx,
                std::path::Path::new(&format!("{cache_key}.jpg")),
                bytes,
            );
        }
        Self::append(cx, &drawer, "scene_insp_thumb", thumb_img);

        let sub = style::make_web_subcard(cx, light);
        let rp = sc.robot_initial_pose.position;
        let yaw_deg = sc.robot_initial_pose.rpy_rad[2].to_degrees();
        let prop_count = sc
            .props
            .get("objects")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        for (i, (k, v)) in [
            (self.tr("唯一 ID / 版本", "ID / Version"), sc.meta.reference.key()),
            (self.tr("仿真后端", "Simulator"), sc.simulator.label().to_string()),
            (self.tr("绑定机器人", "Principal Robot"), sc.contract.robot_profile.clone()),
            (
                self.tr("初始位姿", "Initial Pose"),
                format!("({:.2}, {:.2}, {:.2}) m · {:.0}°", rp[0], rp[1], rp[2], yaw_deg),
            ),
            (self.tr("道具数量", "Props"), prop_count.to_string()),
            (
                self.tr("状态", "Status"),
                if archived {
                    self.tr("已归档", "Archived").into()
                } else if sc.builtin_sample {
                    self.tr("内置示例", "Builtin Sample").into()
                } else {
                    self.tr("可用", "Active").into()
                },
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let kv = style::make_web_kv_row(cx, k, &v);
            Self::append(cx, &sub, &format!("scene_insp_kv_{i}"), kv);
        }
        Self::append(cx, &drawer, "scene_insp_kv_card", sub);

        let b_open = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Primary{width:Fill height:32 min_height:32}
            });
            WidgetRef::script_from_value(vm, v)
        });
        b_open.set_text(cx, self.tr("进入 3D 场景编辑 →", "Open 3D Editor →"));
        Self::append(cx, &drawer, "scene_insp_open_btn", b_open.clone());
        let act_row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Right{wrap:true} spacing:6}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let b_task = se_btn(cx, self.tr("以此创建任务", "Create Task"));
        let b_clone = se_ghost_btn(cx, self.tr("克隆", "Clone"));
        let b_ren = se_ghost_btn(cx, self.tr("改名", "Rename"));
        let b_arch = se_ghost_btn(cx, if archived { self.tr("恢复", "Restore") } else { self.tr("归档", "Archive") });
        let b_del = se_soft_danger_btn(cx, self.tr("删除", "Delete"));
        for (id, b) in [
            ("scene_insp_task", &b_task),
            ("scene_insp_clone", &b_clone),
            ("scene_insp_ren", &b_ren),
            ("scene_insp_arch", &b_arch),
            ("scene_insp_del", &b_del),
        ] {
            Self::append(cx, &act_row, id, b.clone());
        }
        Self::append(cx, &drawer, "scene_insp_act_row", act_row);
        self.scene_editor_ui.scene_insp_open_btn = Some(b_open);
        self.scene_editor_ui.scene_insp_task_btn = Some(b_task);
        self.scene_editor_ui.scene_insp_clone_btn = Some(b_clone);
        self.scene_editor_ui.scene_insp_rename_btn = Some(b_ren);
        self.scene_editor_ui.scene_insp_arch_btn = Some(b_arch);
        self.scene_editor_ui.scene_insp_del_btn = Some(b_del);
        style::apply_theme(cx, &drawer, light);
        drawer.redraw(cx);
    }

    pub(super) fn handle_scene_editor_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
    ) -> bool {
        if self.section != Section::Scene {
            return false;
        }
        if self
            .scene_editor_ui
            .scene_insp_close_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.inspected_scene = None;
            self.scene_editor_ui.last_scene_list_sig.clear();
            self.rebuild_scene_cards(cx, s);
            return true;
        }
        if let Some((_, sc_ref)) = self
            .scene_editor_ui
            .scene_inspect_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            self.scene_editor_ui.inspected_scene = Some(sc_ref);
            self.scene_editor_ui.last_scene_list_sig.clear();
            self.rebuild_scene_cards(cx, s);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_deselect_prop
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.state.select_robot();
            self.scene_editor_ui.last_inspector_sig.clear();
            self.scene_editor_ui.last_outliner_sig.clear();
            self.sync_inspector_values(cx);
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_save_scene
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Err(err) = self.run_command(cx, backend, Command::Save) {
                self.notice = err;
                self.notice_error = true;
            }
            return true;
        }
        if self
            .scene_editor_ui
            .scene_insp_open_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(sc_ref) = self.scene_editor_ui.inspected_scene.clone() {
                if let Some(sc) = s.resources.scenes.get(&sc_ref.key()) {
                    self.selections.insert(Kind::Scene, sc_ref);
                    self.selections.insert(Kind::Device, sc.principal_device.clone());
                    self.scene_editor_ui.list_mode = false;
                    self.update_pickers(cx, s);
                    self.build_scene_editor_sync_vis(cx);
                    self.root.redraw(cx);
                    return true;
                }
            }
        }
        if self
            .scene_editor_ui
            .scene_insp_task_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(sc_ref) = self.scene_editor_ui.inspected_scene.clone() {
                if let Some(sc) = s.resources.scenes.get(&sc_ref.key()) {
                    select_robot_scene(Lab::Training, sc_ref, sc.principal_device.clone());
                    self.navigation = Some("robotics_training_lab".into());
                    return true;
                }
            }
        }
        if self
            .scene_editor_ui
            .scene_insp_clone_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(sc_ref) = self.scene_editor_ui.inspected_scene.clone() {
                if let Some(orig) = s.resources.scenes.get(&sc_ref.key()) {
                    let cloned = build_cloned_scene(orig, &s.resources.scenes, self.en);
                    backend.dispatch(Intent::Robotics(RoboticsIntent::SaveScene(cloned)));
                    self.scene_editor_ui.last_scene_list_sig.clear();
                    self.notice = self.tr("已克隆场景为新草稿。", "Scene cloned.").into();
                    self.notice_error = false;
                    return true;
                }
            }
        }
        if self
            .scene_editor_ui
            .scene_insp_rename_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(sc_ref) = self.scene_editor_ui.inspected_scene.clone() {
                self.scene_editor_ui.rename_target_scene = Some(sc_ref.clone());
                if let (Some(inp), Some(sc)) = (
                    &self.scene_editor_ui.scene_rename_input,
                    s.resources.scenes.get(&sc_ref.key()),
                ) {
                    inp.set_text(cx, &sc.meta.name);
                }
                if let Some(row) = &self.scene_editor_ui.scene_rename_row {
                    row.set_visible(cx, true);
                }
                self.scene_editor_ui.last_scene_list_sig.clear();
                self.rebuild_scene_cards(cx, s);
                return true;
            }
        }
        if self
            .scene_editor_ui
            .scene_insp_arch_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(sc_ref) = self.scene_editor_ui.inspected_scene.clone() {
                let arch = !s.resources.archived_scenes.contains(&sc_ref.key());
                backend.dispatch(Intent::Robotics(RoboticsIntent::SetSceneArchived {
                    scene: sc_ref,
                    archived: arch,
                }));
                self.scene_editor_ui.last_scene_list_sig.clear();
                return true;
            }
        }
        if self
            .scene_editor_ui
            .scene_insp_del_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(sc_ref) = self.scene_editor_ui.inspected_scene.clone() {
                let key = sc_ref.key();
                let msg = if self.en {
                    format!("Delete scene {key}? References from tasks, assembly projects, or active jobs will automatically block deletion.")
                } else {
                    format!("确定要删除场景 {key} 吗？若仍被任务、编排项目或活动作业引用，后台将自动阻断。")
                };
                self.open_resource_delete_confirm(
                    cx,
                    super::PendingResourceDelete::Scene(sc_ref),
                    self.tr("确认删除场景", "Confirm Delete Scene"),
                    &msg,
                );
                return true;
            }
        }
        if self
            .scene_editor_ui
            .btn_back_to_list
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
            || self
                .scene_editor_ui
                .btn_mode_list
                .as_ref()
                .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.list_mode = true;
            self.scene_editor_ui.last_scene_list_sig.clear();
            self.build_scene_editor_sync_vis(cx);
            return true;
        }
        if let Some(pk) = &self.scene_editor_ui.scene_simulator_pick {
            if let Some(idx) = pk.as_drop_down().selected(actions) {
                if let Some(&sim) = SimulatorBackend::ALL.get(idx) {
                    self.scene_editor_ui.selected_simulator = sim;
                    self.root.redraw(cx);
                    return true;
                }
            }
        }
        for (idx, target) in [
            (0usize, None),
            (1, Some(SimulatorBackend::Mujoco)),
            (2, Some(SimulatorBackend::DsimIsaac)),
            (3, Some(SimulatorBackend::Nexus)),
        ] {
            if self.scene_editor_ui.sim_filter_btns[idx]
                .as_ref()
                .is_some_and(|b| b.as_button().clicked(actions))
            {
                self.scene_editor_ui.simulator_filter = target;
                self.scene_editor_ui.last_scene_list_sig.clear();
                self.rebuild_scene_cards(cx, s);
                return true;
            }
        }
        if let Some((_, sc_ref)) = self
            .scene_editor_ui
            .scene_create_task_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            if let Some(sc) = s.resources.scenes.get(&sc_ref.key()) {
                select_robot_scene(Lab::Training, sc_ref, sc.principal_device.clone());
                self.navigation = Some("robotics_training_lab".into());
                return true;
            }
        }
        if self
            .scene_editor_ui
            .btn_mode_editor
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if self
                .selected(Kind::Device)
                .is_none_or(|d| !s.resources.devices.contains_key(&d.key()))
            {
                let fallback = self
                    .selected(Kind::Scene)
                    .and_then(|r| s.resources.scenes.get(&r.key()))
                    .map(|sc| sc.principal_device.clone())
                    .or_else(|| Kind::Device.records(s).first().map(|m| m.reference.clone()));
                if let Some(dev_ref) = fallback {
                    self.selections.insert(Kind::Device, dev_ref);
                }
            }
            self.scene_editor_ui.list_mode = false;
            self.update_pickers(cx, s);
            self.build_scene_editor_sync_vis(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_gizmo_move
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.state.gizmo_mode = GizmoMode::Move;
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_gizmo_rotate
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.state.gizmo_mode = GizmoMode::Rotate;
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_gizmo_scale
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.state.gizmo_mode = GizmoMode::Scale;
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_coord_space
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.state.coord_space = match self.scene_editor_ui.state.coord_space {
                CoordSpace::World => CoordSpace::Local,
                CoordSpace::Local => CoordSpace::World,
            };
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_snap_toggle
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.state.snap.enabled = !self.scene_editor_ui.state.snap.enabled;
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_duplicate
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if self.scene_editor_ui.state.duplicate_selected() {
                self.scene_editor_ui.last_inspector_sig.clear();
                self.flush_scene_editor_to_form(cx);
            }
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_redo
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if self.scene_editor_ui.state.redo() {
                self.scene_editor_ui.last_inspector_sig.clear();
                self.flush_scene_editor_to_form(cx);
            }
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_focus
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.focus_selected_in_viewport(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_scene_show_archived
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.show_archived_scenes = !self.scene_editor_ui.show_archived_scenes;
            self.scene_editor_ui.last_scene_list_sig.clear();
            self.rebuild_scene_cards(cx, s);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_scene_new
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            let new_id = crate::stable_id::generate_stable_id(
                crate::stable_id::ResourceIdPrefix::Scene,
                "new-scene",
            );
            self.selections.remove(&Kind::Scene);
            if self
                .selected(Kind::Device)
                .is_none_or(|d| !s.resources.devices.contains_key(&d.key()))
            {
                if let Some(first_dev) = Kind::Device.records(s).first() {
                    self.selections
                        .insert(Kind::Device, first_dev.reference.clone());
                }
            }
            self.draft_stable_id.insert(Section::Scene, new_id.clone());
            self.set_field(cx, "id", &new_id);
            self.set_field(cx, "version", "1");
            self.set_field(cx, "name", self.tr("新建场景", "New Scene"));
            self.set_field(cx, "description", "");
            self.scene_editor_ui.state = SceneEditorState::default();
            self.scene_editor_ui.loaded_scene_key = None;
            self.scene_editor_ui.list_mode = false;
            self.flush_scene_editor_to_form(cx);
            self.refresh_stable_id_badge(cx);
            self.update_pickers(cx, s);
            self.build_scene_editor_sync_vis(cx);
            return true;
        }
        if let Some((_, key)) = self
            .scene_editor_ui
            .scene_copy_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            cx.copy_to_clipboard(&key);
            self.notice = if self.en {
                format!("Copied scene ID: {key}")
            } else {
                format!("已复制场景唯一 ID：{key}")
            };
            self.notice_error = false;
            return true;
        }
        if let Some((_, sc_ref)) = self
            .scene_editor_ui
            .scene_clone_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            if let Some(orig) = s.resources.scenes.get(&sc_ref.key()) {
                let cloned = build_cloned_scene(orig, &s.resources.scenes, self.en);
                backend.dispatch(Intent::Robotics(RoboticsIntent::SaveScene(cloned)));
                self.scene_editor_ui.last_scene_list_sig.clear();
                self.notice = self.tr("已克隆场景为新草稿。", "Scene cloned.").into();
                self.notice_error = false;
            }
            return true;
        }
        if let Some((_, sc_ref)) = self
            .scene_editor_ui
            .scene_rename_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            if let Some(sc) = s.resources.scenes.get(&sc_ref.key()) {
                self.scene_editor_ui.rename_target_scene = Some(sc_ref);
                if let Some(inp) = &self.scene_editor_ui.scene_rename_input {
                    inp.set_text(cx, &sc.meta.name);
                }
                self.notice = self
                    .tr("请在上方改名输入框填写新名称并点击保存改名。", "Edit name above and click Save Name.")
                    .into();
                self.notice_error = false;
            }
            return true;
        }
        if self
            .scene_editor_ui
            .btn_scene_rename_cancel
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.rename_target_scene = None;
            if let Some(rr) = &self.scene_editor_ui.scene_rename_row {
                rr.set_visible(cx, false);
            }
            self.scene_editor_ui.last_scene_list_sig.clear();
            return true;
        }
        if self
            .scene_editor_ui
            .btn_scene_rename_save
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if let Some(sc_ref) = self.scene_editor_ui.rename_target_scene.clone() {
                let new_name = self
                    .scene_editor_ui
                    .scene_rename_input
                    .as_ref()
                    .map(|w| w.text().trim().to_string())
                    .unwrap_or_default();
                if new_name.is_empty() {
                    self.notice = self.tr("场景名称不能为空。", "Scene name cannot be empty.").into();
                    self.notice_error = true;
                } else {
                    backend.dispatch(Intent::Robotics(RoboticsIntent::RenameScene {
                        scene: sc_ref,
                        name: new_name,
                    }));
                    self.scene_editor_ui.rename_target_scene = None;
                    if let Some(rr) = &self.scene_editor_ui.scene_rename_row {
                        rr.set_visible(cx, false);
                    }
                    self.scene_editor_ui.last_scene_list_sig.clear();
                    self.notice = self
                        .tr("已提交场景改名请求。", "Scene rename submitted.")
                        .into();
                    self.notice_error = false;
                }
            }
            return true;
        }
        if let Some((_, sc_ref)) = self
            .scene_editor_ui
            .scene_arch_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            let archived = !s.resources.archived_scenes.contains(&sc_ref.key());
            backend.dispatch(Intent::Robotics(RoboticsIntent::SetSceneArchived {
                scene: sc_ref,
                archived,
            }));
            self.scene_editor_ui.last_scene_list_sig.clear();
            return true;
        }
        if let Some((_, sc_ref)) = self
            .scene_editor_ui
            .scene_del_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            let key = sc_ref.key();
            let msg = if self.en {
                format!("Delete scene {key}? References from tasks, assembly projects, or active jobs will automatically block deletion.")
            } else {
                format!("确定要删除场景 {key} 吗？若仍被任务、编排项目或活动作业引用，后台将自动阻断。")
            };
            self.open_resource_delete_confirm(
                cx,
                super::PendingResourceDelete::Scene(sc_ref),
                self.tr("确认删除场景", "Confirm Delete Scene"),
                &msg,
            );
            return true;
        }
        if self
            .scene_editor_ui
            .btn_import_mesh
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            let path_str = self
                .scene_editor_ui
                .mesh_path_input
                .as_ref()
                .map(|w| w.text().trim().to_string())
                .unwrap_or_default();
            let unit_scale = match self
                .scene_editor_ui
                .mesh_unit_pick
                .as_ref()
                .map(|w| w.as_drop_down().selected_item())
                .unwrap_or(0)
            {
                1 => 0.01f32,  // cm -> m
                2 => 0.001f32, // mm -> m
                _ => 1.0f32,   // m
            };
            if path_str.is_empty() {
                self.notice = self
                    .tr("请输入本地 .stl 或 .obj 模型绝对路径。", "Enter a .stl or .obj file path.")
                    .into();
                self.notice_error = true;
            } else {
                let path = PathBuf::from(&path_str);
                match load_external_prop_mesh(&path, unit_scale) {
                    Ok(mesh) => {
                        let mesh_key = 0x5300 + self.scene_editor_ui.next_custom_mesh_key;
                        self.scene_editor_ui.next_custom_mesh_key += 1;
                        let name = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("ImportedMesh")
                            .to_string();
                        let extents = mesh.extents_m;
                        self.scene_editor_ui
                            .custom_meshes
                            .insert(path_str.clone(), (mesh_key, mesh, false));
                        let mut obj = SceneObject3D::new_prop(
                            PrimitiveKind::StlMesh { rel_path: path_str },
                            &name,
                            [0.48, 0.0, extents[2] * 0.5],
                        );
                        obj.scale = extents;
                        crate::scene_editor::snap_to_ground(&mut obj);
                        self.scene_editor_ui.state.add_object(obj);
                        self.scene_editor_ui.last_inspector_sig.clear();
                        self.flush_scene_editor_to_form(cx);
                        self.notice = if self.en {
                            format!("Imported mesh {name} ({:.3}x{:.3}x{:.3} m)", extents[0], extents[1], extents[2])
                        } else {
                            format!("已导入外部模型 {name}（{:.3}×{:.3}×{:.3} m）", extents[0], extents[1], extents[2])
                        };
                        self.notice_error = false;
                        self.root.redraw(cx);
                    }
                    Err(err) => {
                        self.notice = err;
                        self.notice_error = true;
                    }
                }
            }
            return true;
        }
        if let Some((_, sc_ref)) = self
            .scene_editor_ui
            .scene_list_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            self.select(Kind::Scene, sc_ref.clone(), s);
            if self
                .selected(Kind::Device)
                .is_none_or(|d| !s.resources.devices.contains_key(&d.key()))
            {
                if let Some(first_dev) = Kind::Device.records(s).first() {
                    self.selections
                        .insert(Kind::Device, first_dev.reference.clone());
                }
            }
            self.scene_editor_ui.loaded_scene_key = None;
            self.scene_editor_ui.list_mode = false;
            self.scene_editor_ui.pending_auto_frame = true;
            self.build_scene_editor_sync_vis(cx);
            self.inspect(cx, s);
            if let Some(sc) = s.resources.scenes.get(&sc_ref.key()) {
                self.set_field(cx, "version", &sc.meta.reference.version.to_string());
            }
            self.update_pickers(cx, s);
            return true;
        }
        if let Some((_, kind)) = self
            .scene_editor_ui
            .prop_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            let name = match &kind {
                PrimitiveKind::Box => "Box",
                PrimitiveKind::Cylinder => "Cylinder",
                PrimitiveKind::Sphere => "Sphere",
                PrimitiveKind::Table => "Table",
                PrimitiveKind::TargetPad => "TargetPad",
                PrimitiveKind::StlMesh { .. } => "Mesh",
            };
            let (old_min, old_max) = self.scene_editor_ui.state.scene_world_aabb();
            let old_r = ((old_max[0] - old_min[0]).powi(2)
                + (old_max[1] - old_min[1]).powi(2)
                + (old_max[2] - old_min[2]).powi(2))
            .sqrt();
            let z = if matches!(kind, PrimitiveKind::Table) { 0.36 } else { 0.76 };
            let mut obj = SceneObject3D::new_prop(kind, name, [0.48, 0.0, z]);
            crate::scene_editor::snap_to_ground(&mut obj);
            self.scene_editor_ui.state.add_object(obj);
            let (new_min, new_max) = self.scene_editor_ui.state.scene_world_aabb();
            let new_r = ((new_max[0] - new_min[0]).powi(2)
                + (new_max[1] - new_min[1]).powi(2)
                + (new_max[2] - new_min[2]).powi(2))
            .sqrt();
            if new_r > old_r * 1.25 {
                self.scene_editor_ui.pending_auto_frame = true;
            }
            self.scene_editor_ui.last_inspector_sig.clear();
            self.flush_scene_editor_to_form(cx);
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .outliner_robot_btn
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.state.select_robot();
            self.scene_editor_ui.last_inspector_sig.clear();
            self.root.redraw(cx);
            return true;
        }
        if let Some((_, idx)) = self
            .scene_editor_ui
            .outliner_btns
            .iter()
            .find(|(b, _)| b.as_button().clicked(actions))
            .cloned()
        {
            self.scene_editor_ui.state.select_prop(idx);
            self.scene_editor_ui.rot_slider_undo_armed = [true; 3];
            self.scene_editor_ui.last_inspector_sig.clear();
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_snap_ground
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if self.scene_editor_ui.state.snap_selected_ground() {
                self.scene_editor_ui.last_inspector_sig.clear();
                self.flush_scene_editor_to_form(cx);
            }
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_snap_surface
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if self.scene_editor_ui.state.snap_selected_surface() {
                self.scene_editor_ui.last_inspector_sig.clear();
                self.flush_scene_editor_to_form(cx);
            }
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_undo
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            if self.scene_editor_ui.state.undo() {
                self.scene_editor_ui.rot_slider_undo_armed = [true; 3];
                self.scene_editor_ui.last_inspector_sig.clear();
                self.flush_scene_editor_to_form(cx);
            }
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_delete_prop
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            self.scene_editor_ui.state.delete_selected();
            self.scene_editor_ui.last_inspector_sig.clear();
            self.flush_scene_editor_to_form(cx);
            self.root.redraw(cx);
            return true;
        }
        let mut rot_slided = false;
        let has_rot_target = self.scene_editor_ui.state.robot_selected
            || self.scene_editor_ui.state.selected_idx.is_some();
        for k in 0..3 {
            let Some(sl) = &self.scene_editor_ui.rot_sliders[k] else {
                continue;
            };
            let slider_ref = sl.as_slider();
            if slider_ref.end_slide(actions).is_some() {
                self.scene_editor_ui.rot_slider_undo_armed[k] = true;
            }
            if let Some(deg) = slider_ref.slided(actions) {
                if has_rot_target {
                    if self.scene_editor_ui.rot_slider_undo_armed[k] {
                        self.scene_editor_ui.state.push_current_undo();
                        self.scene_editor_ui.rot_slider_undo_armed = [true; 3];
                        self.scene_editor_ui.rot_slider_undo_armed[k] = false;
                    }
                    let rad = (deg as f64).to_radians();
                    if self.scene_editor_ui.state.robot_selected {
                        self.scene_editor_ui.state.robot_initial_pose.rpy_rad[k] = rad;
                    } else if let Some(idx) = self.scene_editor_ui.state.selected_idx {
                        if let Some(obj) = self.scene_editor_ui.state.objects.get_mut(idx) {
                            obj.rpy_rad[k] = rad as f32;
                        }
                    }
                    if let Some(inp) = &self.scene_editor_ui.insp_inputs[3 + k] {
                        inp.set_text(cx, &format!("{rad:.3}"));
                    }
                    rot_slided = true;
                }
            }
        }
        if rot_slided {
            self.scene_editor_ui.last_inspector_sig.clear();
            self.flush_scene_editor_to_form(cx);
            self.root.redraw(cx);
            return true;
        }
        if self
            .scene_editor_ui
            .btn_apply_transform
            .as_ref()
            .is_some_and(|b| b.as_button().clicked(actions))
        {
            let read = |slot: usize, cur: f64| -> f64 {
                self.scene_editor_ui.insp_inputs[slot]
                    .as_ref()
                    .and_then(|w| w.text().trim().parse::<f64>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(cur)
            };
            if self.scene_editor_ui.state.robot_selected {
                self.scene_editor_ui.state.push_current_undo();
                let p = &mut self.scene_editor_ui.state.robot_initial_pose;
                p.position = [read(0, p.position[0]), read(1, p.position[1]), read(2, p.position[2])];
                p.rpy_rad = [read(3, p.rpy_rad[0]), read(4, p.rpy_rad[1]), read(5, p.rpy_rad[2])];
                self.scene_editor_ui.last_inspector_sig.clear();
                self.flush_scene_editor_to_form(cx);
                self.root.redraw(cx);
            } else if let Some(idx) = self.scene_editor_ui.state.selected_idx {
                self.scene_editor_ui.state.push_current_undo();
                if let Some(obj) = self.scene_editor_ui.state.objects.get_mut(idx) {
                    obj.position = [
                        read(0, obj.position[0] as f64) as f32,
                        read(1, obj.position[1] as f64) as f32,
                        read(2, obj.position[2] as f64) as f32,
                    ];
                    obj.rpy_rad = [
                        read(3, obj.rpy_rad[0] as f64) as f32,
                        read(4, obj.rpy_rad[1] as f64) as f32,
                        read(5, obj.rpy_rad[2] as f64) as f32,
                    ];
                    obj.scale = [
                        read(6, obj.scale[0] as f64).max(0.005) as f32,
                        read(7, obj.scale[1] as f64).max(0.005) as f32,
                        read(8, obj.scale[2] as f64).max(0.005) as f32,
                    ];
                }
                self.scene_editor_ui.last_inspector_sig.clear();
                self.flush_scene_editor_to_form(cx);
                self.root.redraw(cx);
            }
            return true;
        }
        false
    }

    pub(super) fn build_scene_editor_sync_vis(&mut self, cx: &mut Cx) {
        self.apply_master_list_visibility(cx);
        if let Some(list_box) = &self.scene_editor_ui.scene_list_box {
            list_box.set_visible(cx, self.scene_editor_ui.list_mode);
        }
        let body = self.root.widget(cx, ids!(scene_editor_body));
        if !body.is_empty() {
            body.set_visible(cx, !self.scene_editor_ui.list_mode);
        }
        self.root.redraw(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g10_proxy_robot_urdfs_parse_cleanly() {
        for profile in ["unitree_g1_23dof_dex1", "unitree_g1_23dof_dex1_real", "rebot_b601_rs"] {
            let xml = build_proxy_robot_urdf(profile);
            let robot = robot_assets::robot::load_robot_from_string(&xml, "");
            assert!(
                robot.is_ok(),
                "proxy URDF failed for {profile}: {:?}",
                robot.err()
            );
        }
    }

    #[test]
    fn g13_inspector_refreshes_values_on_selection_switch() {
        let (mut cx, mut panel) = super::super::tests::setup();
        panel.section = Section::Scene;
        panel.build_scene_editor_ui(&mut cx, &panel.root.clone());
        let mut a = SceneObject3D::new_prop(PrimitiveKind::Box, "A", [0.1, 0.2, 0.3]);
        a.scale = [0.08, 0.08, 0.08];
        let mut b = SceneObject3D::new_prop(PrimitiveKind::Box, "B", [0.9, -0.4, 0.5]);
        b.scale = [0.2, 0.2, 0.2];
        panel.scene_editor_ui.state.add_object(a);
        panel.scene_editor_ui.state.add_object(b);
        panel.scene_editor_ui.state.select_prop(0);
        panel.sync_inspector_values(&mut cx);
        assert_eq!(panel.scene_editor_ui.insp_inputs[0].as_ref().unwrap().text(), "0.100");
        // Switching selection must overwrite non-empty fields immediately!
        panel.scene_editor_ui.state.select_prop(1);
        panel.sync_inspector_values(&mut cx);
        assert_eq!(panel.scene_editor_ui.insp_inputs[0].as_ref().unwrap().text(), "0.900");
        assert_eq!(panel.scene_editor_ui.insp_inputs[1].as_ref().unwrap().text(), "-0.400");
        // Selecting robot updates to robot_initial_pose.
        panel.scene_editor_ui.state.robot_initial_pose.position = [0.33, 0.44, 0.0];
        panel.scene_editor_ui.state.select_robot();
        panel.sync_inspector_values(&mut cx);
        assert_eq!(panel.scene_editor_ui.insp_inputs[0].as_ref().unwrap().text(), "0.330");
    }

    #[test]
    fn g09_scene_card_grid_renders_and_filters() {
        let (mut cx, mut panel) = super::super::tests::setup();
        panel.section = Section::Scene;
        panel.scene_editor_ui.list_mode = true;
        panel.build_scene_editor_ui(&mut cx, &panel.root.clone());
        let mut snap = RoboticsSnapshot::default();
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(&mut snap.resources);
        panel.rebuild_scene_cards(&mut cx, &snap);
        assert_eq!(panel.scene_editor_ui.scene_list_btns.len(), 2);
        assert_eq!(panel.scene_editor_ui.scene_clone_btns.len(), 2);
        assert_eq!(panel.scene_editor_ui.scene_del_btns.len(), 2);
        // Filtering narrows card list
        panel
            .scene_editor_ui
            .scene_list_search
            .as_ref()
            .unwrap()
            .set_text(&mut cx, "real");
        panel.scene_editor_ui.last_scene_list_sig.clear();
        panel.rebuild_scene_cards(&mut cx, &snap);
        assert_eq!(panel.scene_editor_ui.scene_list_btns.len(), 1);
    }

    #[test]
    fn red_green_g30_clicking_edit_on_seeded_g1_card_loads_real_robot_and_mounts_into_viewport() {
        let (mut cx, mut panel) = super::super::tests::setup();
        panel.section = Section::Scene;
        panel.scene_editor_ui.list_mode = true;
        panel.build_scene_editor_ui(&mut cx, &panel.root.clone());
        let mut snap = RoboticsSnapshot::default();
        snap.data_root = dorobot_studio_core::runtime::root().join("data");
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(&mut snap.resources);
        let first_scene = snap.resources.scenes.values().next().unwrap().meta.reference.clone();
        panel.selections.insert(Kind::Scene, first_scene);
        panel.scene_editor_ui.list_mode = false;
        panel.sync_scene_editor_ui(&mut cx, &snap);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while panel.scene_editor_ui.robot_preview_rx.is_some()
            && std::time::Instant::now() < deadline
        {
            panel.poll_robot_preview(&mut cx);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let vp = panel.root.widget(&cx, ids!(scene_editor_viewport));
        let (has_robot, links, min_z) = {
            let rv = vp.borrow::<RobotView>().unwrap();
            let r = rv.robot();
            (
                r.is_some(),
                r.map(|x| x.links.len()).unwrap_or(0),
                r.map(|x| x.bounds_world().0.z).unwrap_or(0.0),
            )
        };
        assert!(has_robot, "scene_editor_viewport must mount principal robot");
        assert!(links > 20, "expected real G1+Dex1 URDF links > 20, got {links}");
        let foot_offset_z = panel.scene_editor_ui.robot_foot_offset_z;
        assert!(foot_offset_z > 0.7, "expected foot_offset_z > 0.7 for floating G1, got {foot_offset_z}");
        assert!(min_z.abs() <= 0.02, "feet should rest near z=0 floor after set_base_pose, got {min_z}");

        // Self-heal: clearing the viewport robot must trigger reload instead of staying stuck on loaded_robot_key.
        if let Some(mut rv) = vp.borrow_mut::<RobotView>() {
            rv.clear_robot(&mut cx);
        }
        panel.sync_scene_editor_ui(&mut cx, &snap);
        assert!(panel.scene_editor_ui.robot_preview_rx.is_some(), "expected reload after clear_robot");
    }

    #[test]
    fn red_green_g27_camera_framing_and_inspector_input_widths() {
        let (mut cx, mut panel) = super::super::tests::setup();
        panel.section = Section::Scene;
        panel.scene_editor_ui.list_mode = false;
        panel.build_scene_editor_ui(&mut cx, &panel.root.clone());
        let vp = panel.root.widget(&cx, ids!(scene_editor_viewport));
        let dist = {
            let mut rv = vp.borrow_mut::<RobotView>().unwrap();
            rv.focus_world_bounds(&mut cx, [-0.5, -0.5, 0.0], [0.8, 0.6, 1.35]);
            rv.view_distance()
        };
        assert!(dist >= 3.4, "expected comfortable HUD-padded framing >= 3.4m, got {dist}");

        // Axis labels must be Fixed(12.0), never Fill!
        let x_lbl = panel.root.widget(&cx, ids!(scene_insp_pos_x_lbl));
        assert!(!x_lbl.is_empty());
        assert_eq!(x_lbl.borrow_mut::<Label>().unwrap().walk(&mut cx).width, Size::Fixed(12.0));
        // Mesh path input and import button must live in separate rows.
        assert!(!panel.root.widget(&cx, ids!(scene_mesh_path_row)).is_empty());
        assert!(!panel.root.widget(&cx, ids!(scene_mesh_import_row)).is_empty());
    }

    #[test]
    fn red_green_g39_scene_card_buttons_inherit_light_theme() {
        let (mut cx, mut panel) = super::super::tests::setup();
        panel.section = Section::Scene;
        panel.scene_editor_ui.list_mode = true;
        style::apply_theme(&mut cx, &panel.root, true);
        let mut snap = RoboticsSnapshot::default();
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(&mut snap.resources);
        panel.build_scene_editor_ui(&mut cx, &panel.root.clone());
        panel.sync_scene_editor_ui(&mut cx, &snap);

        assert!(
            !panel.scene_editor_ui.scene_list_btns.is_empty(),
            "expected seeded scene cards"
        );
        let src = include_str!("scene_editor_ui.rs");
        assert!(
            src.contains("style::apply_theme(cx, &container, light)"),
            "rebuild_scene_cards must apply active theme to freshly built buttons"
        );
        let (edit_btn, _) = &panel.scene_editor_ui.scene_list_btns[0];
        let btn_ref = edit_btn.clone();
        let bg_light = btn_ref
            .borrow::<Button>()
            .map(|b| format!("{:?}", b.draw_bg))
            .unwrap_or_default();
        assert!(!bg_light.is_empty());
        assert!(!panel.scene_editor_ui.scene_del_btns.is_empty());
    }

    #[test]
    fn red_green_g52_scene_master_detail_and_simulator_backend_persistence() {
        let (mut cx, mut panel) = super::super::tests::setup();
        panel.lab = Lab::Scene;
        panel.section = Section::Scene;
        let mut snap = RoboticsSnapshot::default();
        let tmp = std::env::temp_dir().join(format!(
            "dorobot-g52-scene-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        snap.data_root = tmp.clone();
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(&mut snap.resources, &tmp);

        // Default landing is full-width Scene Master List.
        assert!(panel.scene_editor_ui.list_mode);
        panel.build(&mut cx, &snap);
        panel.sync_scene_editor_ui(&mut cx, &snap);
        assert!(panel.root.widget(&cx, ids!(robotics_master_list)).visible());
        assert!(!panel.root.widget(&cx, ids!(robotics_viewport)).visible());
        assert!(!panel.root.widget(&cx, ids!(robotics_inspector)).visible());
        let all_count = panel.scene_editor_ui.scene_list_btns.len();
        assert!(all_count >= 4, "expected >=4 seeded scenes across simulators, got {all_count}");

        // Filtering by DsimIsaac narrows the list cleanly.
        panel.scene_editor_ui.simulator_filter = Some(SimulatorBackend::DsimIsaac);
        panel.scene_editor_ui.last_scene_list_sig.clear();
        panel.rebuild_scene_cards(&mut cx, &snap);
        let dsim_count = panel.scene_editor_ui.scene_list_btns.len();
        assert!(dsim_count >= 1 && dsim_count < all_count, "dsim filter got {dsim_count}/{all_count}");

        // Entering 3D editor reveals viewport + inspector and persists selected SimulatorBackend.
        let first_scene = snap.resources.scenes.values().next().unwrap().clone();
        panel.selections.insert(Kind::Scene, first_scene.meta.reference.clone());
        panel.selections.insert(Kind::Device, first_scene.principal_device.clone());
        panel.scene_editor_ui.list_mode = false;
        panel.build_scene_editor_sync_vis(&mut cx);
        assert!(!panel.root.widget(&cx, ids!(robotics_master_list)).visible());
        assert!(panel.root.widget(&cx, ids!(robotics_viewport)).visible());
        assert!(panel.root.widget(&cx, ids!(robotics_inspector)).visible());

        panel.set_field(&mut cx, "id", &first_scene.meta.reference.id);
        panel.set_field(&mut cx, "version", &(first_scene.meta.reference.version + 1).to_string());
        panel.set_field(&mut cx, "name", "G52 Sim Test");
        panel.set_field(&mut cx, "layout", "{}");
        panel.set_field(&mut cx, "props", "{}");
        panel.scene_editor_ui.selected_simulator = SimulatorBackend::DsimIsaac;
        let saved = panel.save(&snap).expect("save scene");
        match saved {
            RoboticsIntent::SaveScene(sc) => {
                assert_eq!(sc.simulator, SimulatorBackend::DsimIsaac);
            }
            other => panic!("expected SaveScene, got {other:?}"),
        }

        // Back button returns to full-width list mode.
        let back_uid = panel.scene_editor_ui.btn_back_to_list.as_ref().unwrap().widget_uid();
        let back_act = cx.capture_actions(|cx| {
            cx.widget_action(back_uid, ButtonAction::Clicked(KeyModifiers::default()));
        });
        let mut backend = dorobot_studio_core::api::mock::MockBackend::default();
        assert!(panel.handle_scene_editor_actions(&mut cx, &back_act, &mut backend, &snap));
        assert!(panel.scene_editor_ui.list_mode);
        assert!(panel.root.widget(&cx, ids!(robotics_master_list)).visible());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn red_green_r18_scene_real_badge_thumbnail_and_clone_strips_sample_flags() {
        let (mut cx, mut panel) = super::super::tests::setup();
        panel.section = Section::Scene;
        let mut snap = RoboticsSnapshot::default();
        let tmp = std::env::temp_dir().join(format!("dorobot-r18-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        snap.data_root = tmp.clone();
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(&mut snap.resources);
        let mut real_sc = snap.resources.scenes.values().next().unwrap().clone();
        real_sc.meta.reference = ResourceRef {
            id: "g1-real-tabletop-scene".into(),
            version: 1,
        };
        real_sc.meta.name = "G1 Dex1 桌面工作台（实机）".into();
        real_sc.builtin_sample = true;
        real_sc.meta.description = "[内置示例] Real bench".into();
        real_sc.layout = serde_json::json!({
            "source": "builtin_sample",
            "thumbnail_rel_path": "stale/thumb.jpg"
        });
        snap.resources.scenes.clear();
        snap.resources
            .scenes
            .insert(real_sc.meta.reference.key(), real_sc);
        panel.build(&mut cx, &snap);
        panel.sync_scene_editor_ui(&mut cx, &snap);

        let cards_inner = panel.scene_editor_ui.scene_list_cards_inner.as_ref().unwrap();
        let sim_chip = cards_inner.widget(&cx, ids!(scene_card_sim_0));
        let mut chip_texts = Vec::new();
        fn collect_chip(w: &WidgetRef, out: &mut Vec<String>) {
            let t = w.text();
            if !t.is_empty() {
                out.push(t);
            }
            w.try_children(&mut |_, c| collect_chip(&c, out));
        }
        collect_chip(&sim_chip, &mut chip_texts);
        assert!(
            chip_texts.iter().any(|t| t.contains("实机映射")),
            "real scene must display Real Hardware chip badge, got: {chip_texts:?}"
        );
        assert!(
            !panel.scene_editor_ui.thumb_cache.is_empty(),
            "CPU fallback thumbnail must be cached for scene cards"
        );
        let clone_btn = panel.scene_editor_ui.scene_clone_btns[0].0.clone();
        let act = cx.capture_actions(|cx| {
            cx.widget_action(clone_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()));
        });
        struct CaptureBackend {
            inner: dorobot_studio_core::api::mock::MockBackend,
            intents: Vec<Intent>,
        }
        impl Backend for CaptureBackend {
            fn screen(&self) -> dorobot_studio_core::api::Screen { self.inner.screen() }
            fn library(&self) -> &dorobot_studio_core::api::LibraryState { self.inner.library() }
            fn hardware(&self) -> &dorobot_studio_core::api::HardwareState { self.inner.hardware() }
            fn record(&self) -> &dorobot_studio_core::api::RecordState { self.inner.record() }
            fn playback(&self) -> &dorobot_studio_core::api::PlaybackState { self.inner.playback() }
            fn eval(&self) -> &dorobot_studio_core::api::EvalState { self.inner.eval() }
            fn dispatch(&mut self, intent: Intent) { self.intents.push(intent); }
        }
        let mut backend = CaptureBackend {
            inner: dorobot_studio_core::api::mock::MockBackend::new(),
            intents: Vec::new(),
        };
        assert!(panel.handle_scene_editor_actions(&mut cx, &act, &mut backend, &snap));
        let cloned = backend
            .intents
            .iter()
            .find_map(|i| match i {
                Intent::Robotics(RoboticsIntent::SaveScene(sc)) => Some(sc),
                _ => None,
            })
            .expect("SaveScene dispatched");
        assert!(!cloned.builtin_sample);
        assert!(!cloned.meta.description.starts_with("[内置示例]"));
        assert!(cloned.layout.get("source").is_none());
        assert!(cloned.layout.get("thumbnail_rel_path").is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn red_green_u9d_d10_scene_card_open_and_new_scene_save_without_manual_device() {
        let (mut cx, mut panel) = super::super::tests::setup();
        panel.lab = Lab::Scene;
        panel.section = Section::Scene;
        let mut snap = RoboticsSnapshot::default();
        let tmp = std::env::temp_dir().join(format!(
            "dorobot-u9d-d10-scene-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        snap.data_root = tmp.clone();
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(&mut snap.resources, &tmp);

        panel.build(&mut cx, &snap);
        panel.sync_scene_editor_ui(&mut cx, &snap);
        assert!(
            panel.selected(Kind::Device).is_none(),
            "test must start without manually inserted Kind::Device"
        );
        let (card_btn, sc_ref) = panel
            .scene_editor_ui
            .scene_list_btns
            .iter()
            .find(|(_, r)| r.id == "g1-dex1-tabletop-sim-scene" && r.version == 1)
            .or_else(|| panel.scene_editor_ui.scene_list_btns.first())
            .cloned()
            .expect("expected seeded scene card");
        let expected_sc = snap
            .resources
            .scenes
            .get(&sc_ref.key())
            .cloned()
            .expect("expected scene definition");

        let mut backend = dorobot_studio_core::api::mock::MockBackend::default();
        let open_act = cx.capture_actions(|cx| {
            cx.widget_action(card_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()));
        });
        assert!(panel.handle_scene_editor_actions(&mut cx, &open_act, &mut backend, &snap));
        assert_eq!(panel.selected(Kind::Scene), Some(sc_ref.clone()));
        assert_eq!(
            panel.selected(Kind::Device),
            Some(expected_sc.principal_device.clone()),
            "D10: clicking scene card must bind principal_device as Kind::Device"
        );
        let badge = panel.root.label(&cx, ids!(robotics_stable_id_badge)).text();
        let expected_tag = format!("{}@{}", sc_ref.id, sc_ref.version);
        assert!(
            badge.contains(&expected_tag) && !badge.contains("(草稿)") && !badge.contains("(Draft)"),
            "D10: badge must show opened scene ID+version, got: {badge}"
        );
        match panel.save(&snap) {
            Ok(RoboticsIntent::SaveScene(saved)) => {
                assert_eq!(saved.principal_device, expected_sc.principal_device);
                assert_eq!(saved.meta.reference.id, sc_ref.id);
                assert_eq!(saved.meta.reference.version, sc_ref.version + 1);
            }
            other => panic!("D10: expected Ok(SaveScene(_)) after opening scene card, got {other:?}"),
        }

        let new_btn = panel
            .scene_editor_ui
            .btn_scene_new
            .as_ref()
            .expect("btn_scene_new")
            .clone();
        let new_act = cx.capture_actions(|cx| {
            cx.widget_action(new_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()));
        });
        assert!(panel.handle_scene_editor_actions(&mut cx, &new_act, &mut backend, &snap));
        assert!(panel.selected(Kind::Scene).is_none());
        assert!(
            panel.selected(Kind::Device).is_some(),
            "D10: btn_scene_new must default Kind::Device when unselected"
        );
        let new_id = panel.input("id");
        let new_badge = panel.root.label(&cx, ids!(robotics_stable_id_badge)).text();
        assert!(
            new_badge.contains(&new_id) && (new_badge.contains("(草稿)") || new_badge.contains("(Draft)")),
            "D10: new scene badge must show draft ID {new_id}, got: {new_badge}"
        );
        match panel.save(&snap) {
            Ok(RoboticsIntent::SaveScene(new_sc)) => {
                assert_eq!(new_sc.meta.reference.version, 1);
            }
            other => panic!("D10: expected Ok(SaveScene(_)) after New Scene, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn red_green_pr142_fu_scene_rename_dispatches_rename_intent_and_inspector_clone_generates_unique_ids() {
        let (mut cx, mut panel) = super::super::tests::setup();
        let mut snap = RoboticsSnapshot::default();
        dorobot_studio_core::api::robotics::migrate_and_seed_v2(
            &mut snap.resources,
            std::path::Path::new("relative-no-fs"),
        );
        let sc_ref = snap.resources.scenes.values().next().unwrap().meta.reference.clone();
        if let Some(sc) = snap.resources.scenes.get_mut(&sc_ref.key()) {
            if let Some(obj) = sc.layout.as_object_mut() {
                obj.insert("thumbnail_rel_path".into(), serde_json::json!("thumbs/old.jpg"));
            }
        }
        panel.lab = Lab::Scene;
        panel.set_section_for_test(Section::Scene);
        panel.scene_editor_ui.list_mode = true;
        panel.scene_editor_ui.inspected_scene = Some(sc_ref.clone());
        panel.build_for_test(&mut cx, &snap);
        panel.sync_scene_editor_ui(&mut cx, &snap);

        let mut backend = super::super::tests::UiRecorder {
            inner: dorobot_studio_core::api::mock::MockBackend::new(),
            intents: vec![],
            snapshot: Some(snap.clone()),
        };

        // 1. Rename dispatches RenameScene (not SaveScene) and hides rename row.
        panel.scene_editor_ui.rename_target_scene = Some(sc_ref.clone());
        if let Some(inp) = &panel.scene_editor_ui.scene_rename_input {
            inp.set_text(&mut cx, "Renamed Scene");
        }
        let ren_btn = panel.scene_editor_ui.btn_scene_rename_save.as_ref().unwrap().clone();
        let ren_act = cx.capture_actions(|cx| {
            cx.widget_action(ren_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_scene_editor_actions(&mut cx, &ren_act, &mut backend, &snap));
        assert!(
            backend.intents.iter().any(|i| matches!(
                i,
                Intent::Robotics(RoboticsIntent::RenameScene { scene, name })
                    if *scene == sc_ref && name == "Renamed Scene"
            )),
            "expected RenameScene intent, got: {:?}",
            backend.intents
        );
        assert!(
            !backend.intents.iter().any(|i| matches!(i, Intent::Robotics(RoboticsIntent::SaveScene(_)))),
            "rename must not dispatch immutable SaveScene"
        );
        assert!(panel.scene_editor_ui.rename_target_scene.is_none());

        // 2. Inspector clone twice yields two distinct scene IDs with builtin_sample=false and no thumbnail_rel_path.
        backend.intents.clear();
        let mut cloned_ids = std::collections::BTreeSet::new();
        for _ in 0..2 {
            let clone_btn = panel
                .scene_editor_ui
                .scene_insp_clone_btn
                .as_ref()
                .unwrap()
                .clone();
            let clone_act = cx.capture_actions(|cx| {
                cx.widget_action(clone_btn.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
            });
            assert!(panel.handle_scene_editor_actions(&mut cx, &clone_act, &mut backend, &snap));
            if let Some(Intent::Robotics(RoboticsIntent::SaveScene(c))) = backend.intents.pop() {
                assert!(!c.builtin_sample);
                assert!(c.layout.get("thumbnail_rel_path").is_none());
                cloned_ids.insert(c.meta.reference.id.clone());
                snap.resources.scenes.insert(c.meta.reference.key(), c);
            } else {
                panic!("expected SaveScene for inspector clone");
            }
        }
        assert_eq!(cloned_ids.len(), 2, "inspector clones must produce unique IDs");

        // 3. Collision against an existing @2 version re-mints a valid stable ID (<prefix>-<slug>-<4hex>).
        let mut collided = snap.resources.scenes.values().next().unwrap().clone();
        collided.meta.reference = ResourceRef {
            id: "scene-dup-copy-aaaa".into(),
            version: 2,
        };
        let mut map = BTreeMap::new();
        map.insert(collided.meta.reference.key(), collided.clone());
        let mut seq = 0usize;
        let cloned_valid = build_cloned_scene_with_id_gen(&collided, &map, true, || {
            seq += 1;
            if seq == 1 {
                "scene-dup-copy-aaaa".into()
            } else {
                "scene-dup-copy-bbbb".into()
            }
        });
        assert_eq!(cloned_valid.meta.reference.id, "scene-dup-copy-bbbb");
        assert!(crate::stable_id::is_valid_stable_id(&cloned_valid.meta.reference.id));
    }
}
