//! Lightweight Blender-style 3D Scene Layout Editor core state, math,
//! ray-OBB picking, ground/surface snapping, undo stack, and lossless
//! `SceneDefinition.props["objects"]` serialization.

use dorobot_studio_core::api::robotics::robot_assets::robot_view::ExternalItem;
use dorobot_studio_core::api::robotics::RobotInitialPose;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrimitiveKind {
    Box,
    Cylinder,
    Sphere,
    Table,
    TargetPad,
    StlMesh { rel_path: String },
}

impl PrimitiveKind {
    pub fn mesh_key(&self) -> u64 {
        match self {
            Self::Box => 0x5101,
            Self::Cylinder => 0x5102,
            Self::Sphere => 0x5103,
            Self::Table => 0x5104,
            Self::TargetPad => 0x5105,
            Self::StlMesh { .. } => 0x5106,
        }
    }

    pub fn default_scale(&self) -> [f32; 3] {
        match self {
            Self::Box => [0.08, 0.08, 0.08],
            Self::Cylinder => [0.07, 0.07, 0.12],
            Self::Sphere => [0.08, 0.08, 0.08],
            Self::Table => [0.55, 0.90, 0.72],
            Self::TargetPad => [0.16, 0.16, 0.015],
            Self::StlMesh { .. } => [0.10, 0.10, 0.10],
        }
    }

    pub fn default_color(&self) -> [f32; 4] {
        match self {
            Self::Box => [0.82, 0.27, 0.29, 1.0],
            Self::Cylinder => [0.18, 0.56, 0.78, 1.0],
            Self::Sphere => [0.22, 0.68, 0.44, 1.0],
            Self::Table => [0.73, 0.60, 0.46, 1.0],
            Self::TargetPad => [0.16, 0.42, 0.88, 1.0],
            Self::StlMesh { .. } => [0.65, 0.68, 0.74, 1.0],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneObject3D {
    pub id: String,
    pub name: String,
    pub primitive: PrimitiveKind,
    /// Z-up meters `[x, y, z]`.
    pub position: [f32; 3],
    /// Intrinsic ZYX Euler `[roll, pitch, yaw]` in radians.
    pub rpy_rad: [f32; 3],
    /// Full extents / per-axis scale in meters (clamped >= 0.005).
    pub scale: [f32; 3],
    pub color_rgba: [f32; 4],
    #[serde(default)]
    pub locked: bool,
}

impl SceneObject3D {
    pub fn new_prop(primitive: PrimitiveKind, name: &str, position: [f32; 3]) -> Self {
        let scale = primitive.default_scale();
        let color_rgba = primitive.default_color();
        let id = crate::stable_id::generate_stable_id(crate::stable_id::ResourceIdPrefix::Scene, name)
            .replacen("scene-", "prop-", 1);
        Self {
            id,
            name: name.to_string(),
            primitive,
            position,
            rpy_rad: [0.0, 0.0, 0.0],
            scale,
            color_rgba,
            locked: false,
        }
    }

    /// Rotation matrix columns for intrinsic ZYX Euler `(roll, pitch, yaw)`.
    fn rot_cols(&self) -> [[f32; 3]; 3] {
        let (sr, cr) = self.rpy_rad[0].sin_cos();
        let (sp, cp) = self.rpy_rad[1].sin_cos();
        let (sy, cy) = self.rpy_rad[2].sin_cos();
        [
            [cy * cp, sy * cp, -sp],
            [cy * sp * sr - sy * cr, sy * sp * sr + cy * cr, cp * sr],
            [cy * sp * cr + sy * sr, sy * sp * cr - cy * sr, cp * cr],
        ]
    }

    /// Column-major unscaled rigid transform `4x4` for `ExternalItem`.
    pub fn transform_col_major(&self) -> [f32; 16] {
        let [cx, cy, cz] = self.rot_cols();
        [
            cx[0], cx[1], cx[2], 0.0,
            cy[0], cy[1], cy[2], 0.0,
            cz[0], cz[1], cz[2], 0.0,
            self.position[0], self.position[1], self.position[2], 1.0,
        ]
    }

    /// 8 world-space OBB corners.
    pub fn world_corners(&self) -> [[f32; 3]; 8] {
        let [cx, cy, cz] = self.rot_cols();
        let hx = self.scale[0].abs().max(0.005) * 0.5;
        let hy = self.scale[1].abs().max(0.005) * 0.5;
        let hz = self.scale[2].abs().max(0.005) * 0.5;
        let mut out = [[0.0f32; 3]; 8];
        let mut idx = 0;
        for sx in [-hx, hx] {
            for sy in [-hy, hy] {
                for sz in [-hz, hz] {
                    out[idx] = [
                        self.position[0] + cx[0] * sx + cy[0] * sy + cz[0] * sz,
                        self.position[1] + cx[1] * sx + cy[1] * sy + cz[1] * sz,
                        self.position[2] + cx[2] * sx + cy[2] * sy + cz[2] * sz,
                    ];
                    idx += 1;
                }
            }
        }
        out
    }

    /// World-space axis-aligned bounding box `(min, max)`.
    pub fn world_aabb(&self) -> ([f32; 3], [f32; 3]) {
        let corners = self.world_corners();
        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];
        for c in corners {
            for k in 0..3 {
                bmin[k] = bmin[k].min(c[k]);
                bmax[k] = bmax[k].max(c[k]);
            }
        }
        (bmin, bmax)
    }
}

/// Ray-OBB slab intersection in the object's inverse rigid transform space.
/// Returns hit distance `t >= 0` along `(origin, dir)` or `None`.
pub fn ray_intersect_obb(origin: [f32; 3], dir: [f32; 3], obj: &SceneObject3D) -> Option<f32> {
    let [cx, cy, cz] = obj.rot_cols();
    let rel = [
        origin[0] - obj.position[0],
        origin[1] - obj.position[1],
        origin[2] - obj.position[2],
    ];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let o_l = [dot(cx, rel), dot(cy, rel), dot(cz, rel)];
    let d_l = [dot(cx, dir), dot(cy, dir), dot(cz, dir)];
    let half = [
        obj.scale[0].abs().max(0.005) * 0.5,
        obj.scale[1].abs().max(0.005) * 0.5,
        obj.scale[2].abs().max(0.005) * 0.5,
    ];
    let mut t_near = f32::NEG_INFINITY;
    let mut t_far = f32::INFINITY;
    for k in 0..3 {
        if d_l[k].abs() < 1e-7 {
            if o_l[k].abs() > half[k] {
                return None;
            }
        } else {
            let t1 = (-half[k] - o_l[k]) / d_l[k];
            let t2 = (half[k] - o_l[k]) / d_l[k];
            t_near = t_near.max(t1.min(t2));
            t_far = t_far.min(t1.max(t2));
        }
    }
    if t_far >= t_near.max(0.0) {
        Some(if t_near >= 0.0 { t_near } else { t_far })
    } else {
        None
    }
}

pub fn pick_object(origin: [f32; 3], dir: [f32; 3], objects: &[SceneObject3D]) -> Option<usize> {
    objects
        .iter()
        .enumerate()
        .filter(|(_, o)| !o.locked)
        .filter_map(|(i, o)| ray_intersect_obb(origin, dir, o).map(|t| (i, t)))
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(i, _)| i)
}

/// Shift object along Z so its lowest world-space OBB corner sits flush on `z = 0`.
pub fn snap_to_ground(obj: &mut SceneObject3D) {
    let (bmin, _) = obj.world_aabb();
    obj.position[2] -= bmin[2];
}

/// Shift object along Z to rest flush on top of the highest overlapping support surface
/// (or `z = 0` when nothing overlaps in XY).
pub fn snap_to_surface(objects: &mut [SceneObject3D], idx: usize) {
    let Some(target) = objects.get(idx) else {
        return;
    };
    let (tmin, tmax) = target.world_aabb();
    let mut support_z = 0.0f32;
    for (i, other) in objects.iter().enumerate() {
        if i == idx {
            continue;
        }
        let (omin, omax) = other.world_aabb();
        let overlap_x = tmax[0] > omin[0] && tmin[0] < omax[0];
        let overlap_y = tmax[1] > omin[1] && tmin[1] < omax[1];
        if overlap_x && overlap_y && omax[2] <= tmin[2] + 0.25 {
            support_z = support_z.max(omax[2]);
        }
    }
    if let Some(obj) = objects.get_mut(idx) {
        obj.position[2] += support_z - tmin[2];
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorSelection {
    Robot,
    Prop(usize),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GizmoMode {
    #[default]
    Move,
    Rotate,
    Scale,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoordSpace {
    #[default]
    World,
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapSettings {
    pub enabled: bool,
    pub grid_step_m: f32,
    pub angle_step_deg: f32,
    pub scale_step: f32,
}

impl Default for SnapSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            grid_step_m: 0.05,
            angle_step_deg: 15.0,
            scale_step: 0.05,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GizmoHandle {
    MoveX,
    MoveY,
    MoveZ,
    MoveXY,
    MoveXZ,
    MoveYZ,
    RotateX,
    RotateY,
    RotateZ,
    ScaleX,
    ScaleY,
    ScaleZ,
    ScaleUniform,
}

pub const GIZMO_MESH_SHAFT: u64 = 0x5201;
pub const GIZMO_MESH_CONE: u64 = 0x5202;
pub const GIZMO_MESH_PLANE: u64 = 0x5203;
pub const GIZMO_MESH_RING: u64 = 0x5204;
pub const GIZMO_MESH_CUBE: u64 = 0x5205;
pub const GIZMO_MESH_CHEVRON: u64 = 0x5206;

fn v_add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn v_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn v_scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn v_dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn v_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn v_len(a: [f32; 3]) -> f32 {
    v_dot(a, a).sqrt()
}
fn v_norm(a: [f32; 3]) -> [f32; 3] {
    let l = v_len(a);
    if l < 1e-6 {
        [0.0, 0.0, 1.0]
    } else {
        [a[0] / l, a[1] / l, a[2] / l]
    }
}

pub fn rpy_to_rot_cols(rpy: [f32; 3]) -> [[f32; 3]; 3] {
    let (sr, cr) = rpy[0].sin_cos();
    let (sp, cp) = rpy[1].sin_cos();
    let (sy, cy) = rpy[2].sin_cos();
    [
        [cy * cp, sy * cp, -sp],
        [cy * sp * sr - sy * cr, sy * sp * sr + cy * cr, cp * sr],
        [cy * sp * cr + sy * sr, sy * sp * cr - cy * sr, cp * cr],
    ]
}

fn basis_col_major(cx: [f32; 3], cy: [f32; 3], cz: [f32; 3], pos: [f32; 3]) -> [f32; 16] {
    [
        cx[0], cx[1], cx[2], 0.0,
        cy[0], cy[1], cy[2], 0.0,
        cz[0], cz[1], cz[2], 0.0,
        pos[0], pos[1], pos[2], 1.0,
    ]
}

fn basis_with_z(axis_z: [f32; 3], hint_x: [f32; 3]) -> [[f32; 3]; 3] {
    let z = v_norm(axis_z);
    let mut x = v_sub(hint_x, v_scale(z, v_dot(hint_x, z)));
    if v_len(x) < 1e-4 {
        x = v_cross([0.0, 1.0, 0.0], z);
        if v_len(x) < 1e-4 {
            x = v_cross([1.0, 0.0, 0.0], z);
        }
    }
    let x = v_norm(x);
    let y = v_norm(v_cross(z, x));
    [x, y, z]
}

pub fn gizmo_axes(rot_cols: [[f32; 3]; 3], space: CoordSpace) -> [[f32; 3]; 3] {
    match space {
        CoordSpace::World => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        CoordSpace::Local => rot_cols,
    }
}

pub fn gizmo_scale_for_camera(origin: [f32; 3], cam_eye: [f32; 3]) -> f32 {
    (v_len(v_sub(origin, cam_eye)) * 0.165).clamp(0.14, 1.10)
}

fn ray_plane_hit(
    ray_origin: [f32; 3],
    ray_dir: [f32; 3],
    plane_pt: [f32; 3],
    plane_normal: [f32; 3],
) -> Option<[f32; 3]> {
    let denom = v_dot(ray_dir, plane_normal);
    if denom.abs() < 1e-5 {
        return None;
    }
    let t = v_dot(v_sub(plane_pt, ray_origin), plane_normal) / denom;
    if t < 0.0 {
        return None;
    }
    Some(v_add(ray_origin, v_scale(ray_dir, t)))
}

/// Closest point distance between ray `(o, d)` and segment `[a, b]`.
fn ray_segment_distance(o: [f32; 3], d: [f32; 3], a: [f32; 3], b: [f32; 3]) -> f32 {
    let u = v_sub(b, a);
    let w0 = v_sub(a, o);
    let aa = v_dot(u, u);
    let bb = v_dot(u, d);
    let cc = v_dot(d, d);
    let dd = v_dot(u, w0);
    let ee = v_dot(d, w0);
    let denom = aa * cc - bb * bb;
    let (s, t) = if denom.abs() < 1e-7 {
        (0.0, if cc > 1e-7 { (ee / cc).max(0.0) } else { 0.0 })
    } else {
        let s = ((bb * ee - cc * dd) / denom).clamp(0.0, 1.0);
        let t = ((bb * s + ee) / cc).max(0.0);
        (s, t)
    };
    v_len(v_sub(v_add(a, v_scale(u, s)), v_add(o, v_scale(d, t))))
}

pub fn pick_gizmo_handle(
    ray_origin: [f32; 3],
    ray_dir: [f32; 3],
    origin: [f32; 3],
    rot_cols: [[f32; 3]; 3],
    mode: GizmoMode,
    space: CoordSpace,
    scale: f32,
) -> Option<GizmoHandle> {
    let axes = gizmo_axes(rot_cols, space);
    let mut best: Option<(GizmoHandle, f32)> = None;
    let mut consider = |h: GizmoHandle, score: f32, limit: f32| {
        if score <= limit && best.is_none_or(|(_, b)| score < b) {
            best = Some((h, score));
        }
    };
    match mode {
        GizmoMode::Move => {
            // Plane handles checked first with generous hit box around inner quadrant (0.27).
            for (h, i, j, n_idx) in [
                (GizmoHandle::MoveXY, 0, 1, 2),
                (GizmoHandle::MoveXZ, 0, 2, 1),
                (GizmoHandle::MoveYZ, 1, 2, 0),
            ] {
                if let Some(hit) = ray_plane_hit(ray_origin, ray_dir, origin, axes[n_idx]) {
                    let rel = v_sub(hit, origin);
                    let u = v_dot(rel, axes[i]) / scale;
                    let v = v_dot(rel, axes[j]) / scale;
                    if (0.18..=0.38).contains(&u) && (0.18..=0.38).contains(&v) {
                        return Some(h);
                    }
                }
            }
            let thresh = 0.080 * scale;
            for (h, ax) in [
                (GizmoHandle::MoveX, axes[0]),
                (GizmoHandle::MoveY, axes[1]),
                (GizmoHandle::MoveZ, axes[2]),
            ] {
                let d = ray_segment_distance(
                    ray_origin,
                    ray_dir,
                    v_add(origin, v_scale(ax, 0.08 * scale)),
                    v_add(origin, v_scale(ax, 1.08 * scale)),
                );
                consider(h, d, thresh);
            }
        }
        GizmoMode::Rotate => {
            let ring_r = 0.86 * scale;
            let band = 0.085 * scale;
            for (h, ax) in [
                (GizmoHandle::RotateX, axes[0]),
                (GizmoHandle::RotateY, axes[1]),
                (GizmoHandle::RotateZ, axes[2]),
            ] {
                if let Some(hit) = ray_plane_hit(ray_origin, ray_dir, origin, ax) {
                    let r = v_len(v_sub(hit, origin));
                    let err = (r - ring_r).abs();
                    consider(h, err, band);
                }
            }
        }
        GizmoMode::Scale => {
            let d_center = ray_segment_distance(ray_origin, ray_dir, origin, v_add(origin, [1e-4, 0.0, 0.0]));
            if d_center <= 0.12 * scale {
                return Some(GizmoHandle::ScaleUniform);
            }
            let thresh = 0.085 * scale;
            for (h, ax) in [
                (GizmoHandle::ScaleX, axes[0]),
                (GizmoHandle::ScaleY, axes[1]),
                (GizmoHandle::ScaleZ, axes[2]),
            ] {
                let d = ray_segment_distance(
                    ray_origin,
                    ray_dir,
                    v_add(origin, v_scale(ax, 0.10 * scale)),
                    v_add(origin, v_scale(ax, 1.05 * scale)),
                );
                consider(h, d, thresh);
            }
        }
    }
    best.map(|(h, _)| h)
}

fn handle_tint(base: [f32; 4], active: bool) -> [f32; 4] {
    if active {
        [1.0, 0.96, 0.35, 1.0]
    } else {
        base
    }
}

pub fn robot_foot_marker_items(
    pose: &RobotInitialPose,
    gizmo_active_on_robot: bool,
) -> Vec<ExternalItem> {
    let origin = [
        pose.position[0] as f32,
        pose.position[1] as f32,
        pose.position[2] as f32 + 0.003,
    ];
    let axes = rpy_to_rot_cols([
        pose.rpy_rad[0] as f32,
        pose.rpy_rad[1] as f32,
        pose.rpy_rad[2] as f32,
    ]);
    let mut items = Vec::with_capacity(3);
    // Sleek ground compass ring (zero overlap with 3D Move Gizmo red +X axis).
    items.push(ExternalItem {
        mesh_key: GIZMO_MESH_RING,
        transform: basis_col_major(axes[0], axes[1], axes[2], origin),
        scale: [0.28, 0.28, 0.25],
        color: [0.22, 0.72, 0.88, 0.75],
        roughness: 0.4,
        metallic: 0.05,
    });
    // Outer flat forward heading chevron along robot +X at r=0.25m.
    items.push(ExternalItem {
        mesh_key: GIZMO_MESH_CHEVRON,
        transform: basis_col_major(axes[0], axes[1], axes[2], v_add(origin, v_scale(axes[0], 0.25))),
        scale: [1.0, 1.0, 1.0],
        color: [0.15, 0.78, 0.95, 0.92],
        roughness: 0.35,
        metallic: 0.05,
    });
    if !gizmo_active_on_robot {
        items.push(ExternalItem {
            mesh_key: GIZMO_MESH_CUBE,
            transform: basis_col_major(axes[0], axes[1], axes[2], origin),
            scale: [0.35, 0.35, 0.08],
            color: [0.22, 0.72, 0.88, 0.88],
            roughness: 0.4,
            metallic: 0.05,
        });
    }
    items
}

pub fn gizmo_items(
    origin: [f32; 3],
    rot_cols: [[f32; 3]; 3],
    mode: GizmoMode,
    space: CoordSpace,
    scale: f32,
    hovered: Option<GizmoHandle>,
    active: Option<GizmoHandle>,
) -> Vec<ExternalItem> {
    let axes = gizmo_axes(rot_cols, space);
    // Refined Blender 4.x axis palette.
    let colors = [
        [0.91, 0.22, 0.31, 0.95],
        [0.45, 0.78, 0.16, 0.95],
        [0.18, 0.54, 0.96, 0.95],
    ];
    let hover_colors = [
        [1.00, 0.52, 0.58, 1.00],
        [0.68, 0.95, 0.40, 1.00],
        [0.52, 0.78, 1.00, 1.00],
    ];
    let hi = |h: GizmoHandle| hovered == Some(h) || active == Some(h);
    let mut items = Vec::with_capacity(10);
    match mode {
        GizmoMode::Move => {
            let handles = [GizmoHandle::MoveX, GizmoHandle::MoveY, GizmoHandle::MoveZ];
            for i in 0..3 {
                let c = if hi(handles[i]) { hover_colors[i] } else { colors[i] };
                let [bx, by, bz] = basis_with_z(axes[i], axes[(i + 1) % 3]);
                // Stem leaves a crisp center breathing gap [0.11 .. 0.84].
                items.push(ExternalItem {
                    mesh_key: GIZMO_MESH_SHAFT,
                    transform: basis_col_major(bx, by, bz, v_add(origin, v_scale(axes[i], scale * 0.11))),
                    scale: [scale, scale, scale * 0.73],
                    color: c,
                    roughness: 0.3,
                    metallic: 0.0,
                });
                items.push(ExternalItem {
                    mesh_key: GIZMO_MESH_CONE,
                    transform: basis_col_major(
                        bx,
                        by,
                        bz,
                        v_add(origin, v_scale(axes[i], scale * 0.84)),
                    ),
                    scale: [scale, scale, scale],
                    color: c,
                    roughness: 0.3,
                    metallic: 0.0,
                });
            }
            for (h, i, j, n_idx, base) in [
                (GizmoHandle::MoveXY, 0, 1, 2, [0.18, 0.54, 0.96, 0.42]),
                (GizmoHandle::MoveXZ, 0, 2, 1, [0.45, 0.78, 0.16, 0.42]),
                (GizmoHandle::MoveYZ, 1, 2, 0, [0.91, 0.22, 0.31, 0.42]),
            ] {
                let center = v_add(
                    origin,
                    v_add(v_scale(axes[i], scale * 0.27), v_scale(axes[j], scale * 0.27)),
                );
                let col = if hi(h) {
                    [
                        (base[0] + 0.22_f32).min(1.0),
                        (base[1] + 0.22_f32).min(1.0),
                        (base[2] + 0.22_f32).min(1.0),
                        0.85,
                    ]
                } else {
                    base
                };
                items.push(ExternalItem {
                    mesh_key: GIZMO_MESH_PLANE,
                    transform: basis_col_major(axes[i], axes[j], axes[n_idx], center),
                    scale: [scale, scale, scale],
                    color: col,
                    roughness: 0.35,
                    metallic: 0.0,
                });
            }
            // Crisp Blender-style white center ring.
            items.push(ExternalItem {
                mesh_key: GIZMO_MESH_RING,
                transform: basis_col_major(axes[0], axes[1], axes[2], origin),
                scale: [scale * 0.11, scale * 0.11, scale * 0.11],
                color: [0.94, 0.96, 0.99, 0.85],
                roughness: 0.25,
                metallic: 0.0,
            });
        }
        GizmoMode::Rotate => {
            let handles = [GizmoHandle::RotateX, GizmoHandle::RotateY, GizmoHandle::RotateZ];
            for i in 0..3 {
                let [bx, by, bz] = basis_with_z(axes[i], axes[(i + 1) % 3]);
                items.push(ExternalItem {
                    mesh_key: GIZMO_MESH_RING,
                    transform: basis_col_major(bx, by, bz, origin),
                    scale: [scale, scale, scale],
                    color: if hi(handles[i]) { hover_colors[i] } else { colors[i] },
                    roughness: 0.3,
                    metallic: 0.0,
                });
            }
            items.push(ExternalItem {
                mesh_key: GIZMO_MESH_RING,
                transform: basis_col_major(axes[0], axes[1], axes[2], origin),
                scale: [scale * 0.10, scale * 0.10, scale * 0.10],
                color: [0.94, 0.96, 0.99, 0.85],
                roughness: 0.25,
                metallic: 0.0,
            });
        }
        GizmoMode::Scale => {
            let handles = [GizmoHandle::ScaleX, GizmoHandle::ScaleY, GizmoHandle::ScaleZ];
            for i in 0..3 {
                let c = if hi(handles[i]) { hover_colors[i] } else { colors[i] };
                let [bx, by, bz] = basis_with_z(axes[i], axes[(i + 1) % 3]);
                items.push(ExternalItem {
                    mesh_key: GIZMO_MESH_SHAFT,
                    transform: basis_col_major(bx, by, bz, v_add(origin, v_scale(axes[i], scale * 0.11))),
                    scale: [scale, scale, scale * 0.73],
                    color: c,
                    roughness: 0.3,
                    metallic: 0.0,
                });
                items.push(ExternalItem {
                    mesh_key: GIZMO_MESH_CUBE,
                    transform: basis_col_major(
                        bx,
                        by,
                        bz,
                        v_add(origin, v_scale(axes[i], scale * 0.86)),
                    ),
                    scale: [scale, scale, scale],
                    color: c,
                    roughness: 0.3,
                    metallic: 0.0,
                });
            }
            items.push(ExternalItem {
                mesh_key: GIZMO_MESH_RING,
                transform: basis_col_major(axes[0], axes[1], axes[2], origin),
                scale: [scale * 0.11, scale * 0.11, scale * 0.11],
                color: if hi(GizmoHandle::ScaleUniform) {
                    [1.00, 0.88, 0.35, 1.00]
                } else {
                    [0.94, 0.96, 0.99, 0.85]
                },
                roughness: 0.25,
                metallic: 0.0,
            });
        }
    }
    items
}

#[derive(Clone, Debug)]
pub struct EditorSnapshot {
    pub objects: Vec<SceneObject3D>,
    pub robot_initial_pose: RobotInitialPose,
}

#[derive(Clone, Debug)]
pub struct ActiveGizmoDrag {
    pub handle: GizmoHandle,
    pub target: EditorSelection,
    pub start_hit: [f32; 3],
    pub pre_snapshot: EditorSnapshot,
    pub pre_pos: [f32; 3],
    pub pre_rpy: [f32; 3],
    pub pre_scale: [f32; 3],
    pub axis_dir: [f32; 3],
    pub axis_b: [f32; 3],
    pub plane_normal: [f32; 3],
    pub start_angle: f32,
    pub origin: [f32; 3],
    pub cam_eye: [f32; 3],
    pub hud_delta: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransformOp {
    Grab,
    Rotate,
    Scale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AxisConstraint {
    X,
    Y,
    Z,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraViewPreset {
    Front,     // 1
    RightSide, // 3
    Top,       // 7
    Isometric, // 0
}

impl CameraViewPreset {
    pub fn yaw_pitch(self) -> (f32, f32) {
        match self {
            Self::Front => (0.0, 0.0),
            Self::RightSide => (std::f32::consts::FRAC_PI_2, 0.0),
            Self::Top => (0.0, 1.54),
            Self::Isometric => (0.72, 0.16),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ModalTransform {
    pub op: TransformOp,
    pub axis: Option<AxisConstraint>,
    pub fine: bool,
    pub target_idx: usize,
    pub pre_snapshot: SceneObject3D,
}

const UNDO_CAP: usize = 64;

#[derive(Clone, Debug, Default)]
pub struct SceneEditorState {
    pub objects: Vec<SceneObject3D>,
    pub robot_initial_pose: RobotInitialPose,
    pub selected_idx: Option<usize>,
    pub robot_selected: bool,
    pub gizmo_mode: GizmoMode,
    pub coord_space: CoordSpace,
    pub snap: SnapSettings,
    pub hovered_handle: Option<GizmoHandle>,
    pub active_drag: Option<ActiveGizmoDrag>,
    pub modal: Option<ModalTransform>,
    pub undo_stack: Vec<EditorSnapshot>,
    pub redo_stack: Vec<EditorSnapshot>,
    pub last_view_preset: Option<CameraViewPreset>,
}

impl SceneEditorState {
    pub fn selection(&self) -> Option<EditorSelection> {
        if self.robot_selected {
            Some(EditorSelection::Robot)
        } else {
            self.selected_idx.map(EditorSelection::Prop)
        }
    }

    pub fn select_robot(&mut self) {
        self.robot_selected = true;
        self.selected_idx = None;
        self.hovered_handle = None;
        self.active_drag = None;
    }

    pub fn select_prop(&mut self, idx: usize) {
        if idx < self.objects.len() {
            self.robot_selected = false;
            self.selected_idx = Some(idx);
            self.hovered_handle = None;
            self.active_drag = None;
        }
    }

    pub fn selected_origin_and_rot(&self) -> Option<([f32; 3], [[f32; 3]; 3])> {
        if self.robot_selected {
            let p = self.robot_initial_pose;
            let pos = [p.position[0] as f32, p.position[1] as f32, p.position[2] as f32];
            let rpy = [p.rpy_rad[0] as f32, p.rpy_rad[1] as f32, p.rpy_rad[2] as f32];
            Some((pos, rpy_to_rot_cols(rpy)))
        } else {
            self.selected_idx
                .and_then(|i| self.objects.get(i))
                .map(|o| (o.position, o.rot_cols()))
        }
    }

    pub fn snapshot(&self) -> EditorSnapshot {
        EditorSnapshot {
            objects: self.objects.clone(),
            robot_initial_pose: self.robot_initial_pose,
        }
    }

    pub fn load_from_scene(&mut self, props: &Value, robot_initial_pose: RobotInitialPose) {
        self.load_from_props(props);
        self.robot_initial_pose = robot_initial_pose;
        self.robot_selected = self.objects.is_empty();
    }

    pub fn load_from_props(&mut self, props: &Value) {
        self.objects = props
            .get("objects")
            .and_then(|v| serde_json::from_value::<Vec<SceneObject3D>>(v.clone()).ok())
            .unwrap_or_default();
        self.selected_idx = if self.objects.is_empty() { None } else { Some(0) };
        self.robot_selected = false;
        self.modal = None;
        self.active_drag = None;
        self.hovered_handle = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn write_to_props(&self, props: &mut Value) {
        if !props.is_object() {
            *props = json!({});
        }
        if let Some(map) = props.as_object_mut() {
            map.insert(
                "objects".into(),
                serde_json::to_value(&self.objects).unwrap_or_else(|_| json!([])),
            );
        }
    }

    pub fn write_instances_to_layout(&self, layout: &mut Value) {
        if !layout.is_object() {
            *layout = json!({});
        }
        let instances: Vec<Value> = self
            .objects
            .iter()
            .map(|o| {
                json!({
                    "id": o.id,
                    "name": o.name,
                    "position": o.position,
                    "rpy_rad": o.rpy_rad,
                    "scale": o.scale,
                })
            })
            .collect();
        if let Some(map) = layout.as_object_mut() {
            map.insert("instances".into(), Value::Array(instances));
        }
    }

    fn push_undo(&mut self, snapshot: EditorSnapshot) {
        if self.undo_stack.len() >= UNDO_CAP {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(snapshot);
        self.redo_stack.clear();
    }

    pub fn push_current_undo(&mut self) {
        let snap = self.snapshot();
        self.push_undo(snap);
    }

    pub fn add_object(&mut self, obj: SceneObject3D) {
        self.push_undo(self.snapshot());
        self.objects.push(obj);
        self.robot_selected = false;
        self.selected_idx = Some(self.objects.len() - 1);
    }

    pub fn duplicate_selected(&mut self) -> bool {
        if self.robot_selected {
            return false;
        }
        let Some(idx) = self.selected_idx else {
            return false;
        };
        let Some(src) = self.objects.get(idx).cloned() else {
            return false;
        };
        self.push_undo(self.snapshot());
        let mut copy = SceneObject3D::new_prop(src.primitive, &format!("{} Copy", src.name), [
            src.position[0] + 0.10,
            src.position[1],
            src.position[2],
        ]);
        copy.rpy_rad = src.rpy_rad;
        copy.scale = src.scale;
        copy.color_rgba = src.color_rgba;
        self.objects.push(copy);
        self.selected_idx = Some(self.objects.len() - 1);
        true
    }

    pub fn delete_selected(&mut self) {
        if self.robot_selected {
            return;
        }
        if let Some(idx) = self.selected_idx {
            if idx < self.objects.len() {
                self.push_undo(self.snapshot());
                self.objects.remove(idx);
                self.selected_idx = if self.objects.is_empty() {
                    None
                } else {
                    Some(idx.min(self.objects.len() - 1))
                };
            }
        }
    }

    pub fn begin_modal(&mut self, op: TransformOp) -> bool {
        let Some(idx) = self.selected_idx else {
            return false;
        };
        let Some(obj) = self.objects.get(idx) else {
            return false;
        };
        if obj.locked {
            return false;
        }
        self.modal = Some(ModalTransform {
            op,
            axis: None,
            fine: false,
            target_idx: idx,
            pre_snapshot: obj.clone(),
        });
        true
    }

    pub fn toggle_axis(&mut self, axis: AxisConstraint) {
        if let Some(m) = self.modal.as_mut() {
            m.axis = if m.axis == Some(axis) { None } else { Some(axis) };
        }
    }

    pub fn apply_modal_delta(&mut self, delta: f32, fine: bool) {
        let Some(m) = self.modal.as_mut() else {
            return;
        };
        m.fine = fine;
        let scaled = if fine { delta * 0.1 } else { delta };
        let Some(obj) = self.objects.get_mut(m.target_idx) else {
            return;
        };
        match m.op {
            TransformOp::Grab => match m.axis {
                Some(AxisConstraint::X) | None => obj.position[0] += scaled,
                Some(AxisConstraint::Y) => obj.position[1] += scaled,
                Some(AxisConstraint::Z) => obj.position[2] += scaled,
            },
            TransformOp::Rotate => match m.axis {
                Some(AxisConstraint::X) => obj.rpy_rad[0] += scaled,
                Some(AxisConstraint::Y) => obj.rpy_rad[1] += scaled,
                Some(AxisConstraint::Z) | None => obj.rpy_rad[2] += scaled,
            },
            TransformOp::Scale => match m.axis {
                Some(AxisConstraint::X) => obj.scale[0] = (obj.scale[0] + scaled).max(0.005),
                Some(AxisConstraint::Y) => obj.scale[1] = (obj.scale[1] + scaled).max(0.005),
                Some(AxisConstraint::Z) => obj.scale[2] = (obj.scale[2] + scaled).max(0.005),
                None => {
                    for k in 0..3 {
                        obj.scale[k] = (obj.scale[k] + scaled).max(0.005);
                    }
                }
            },
        }
    }

    pub fn confirm_modal(&mut self) -> bool {
        let Some(m) = self.modal.take() else {
            return false;
        };
        let mut prior = self.snapshot();
        if let Some(slot) = prior.objects.get_mut(m.target_idx) {
            *slot = m.pre_snapshot;
        }
        self.push_undo(prior);
        true
    }

    pub fn cancel_modal(&mut self) -> bool {
        let Some(m) = self.modal.take() else {
            return false;
        };
        if let Some(obj) = self.objects.get_mut(m.target_idx) {
            *obj = m.pre_snapshot;
        }
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.snapshot());
        self.modal = None;
        self.active_drag = None;
        self.objects = prev.objects;
        self.robot_initial_pose = prev.robot_initial_pose;
        self.selected_idx = self
            .selected_idx
            .filter(|&i| i < self.objects.len())
            .or_else(|| if !self.robot_selected && !self.objects.is_empty() { Some(0) } else { None });
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.snapshot());
        self.modal = None;
        self.active_drag = None;
        self.objects = next.objects;
        self.robot_initial_pose = next.robot_initial_pose;
        self.selected_idx = self
            .selected_idx
            .filter(|&i| i < self.objects.len())
            .or_else(|| if !self.robot_selected && !self.objects.is_empty() { Some(0) } else { None });
        true
    }

    pub fn snap_selected_ground(&mut self) -> bool {
        if self.robot_selected {
            self.push_undo(self.snapshot());
            self.robot_initial_pose.position[2] = 0.0;
            return true;
        }
        let Some(idx) = self.selected_idx else {
            return false;
        };
        if idx >= self.objects.len() {
            return false;
        }
        self.push_undo(self.snapshot());
        snap_to_ground(&mut self.objects[idx]);
        true
    }

    pub fn snap_selected_surface(&mut self) -> bool {
        if self.robot_selected {
            return false;
        }
        let Some(idx) = self.selected_idx else {
            return false;
        };
        if idx >= self.objects.len() {
            return false;
        }
        self.push_undo(self.snapshot());
        snap_to_surface(&mut self.objects, idx);
        true
    }

    pub fn begin_gizmo_drag(
        &mut self,
        handle: GizmoHandle,
        ray_origin: [f32; 3],
        ray_dir: [f32; 3],
        cam_eye: [f32; 3],
    ) -> bool {
        let Some(target) = self.selection() else {
            return false;
        };
        let (pre_pos, pre_rpy, pre_scale, rot_cols) = match target {
            EditorSelection::Robot => {
                if matches!(
                    handle,
                    GizmoHandle::ScaleX | GizmoHandle::ScaleY | GizmoHandle::ScaleZ | GizmoHandle::ScaleUniform
                ) {
                    return false;
                }
                let p = self.robot_initial_pose;
                let pos = [p.position[0] as f32, p.position[1] as f32, p.position[2] as f32];
                let rpy = [p.rpy_rad[0] as f32, p.rpy_rad[1] as f32, p.rpy_rad[2] as f32];
                (pos, rpy, [1.0, 1.0, 1.0], rpy_to_rot_cols(rpy))
            }
            EditorSelection::Prop(idx) => {
                let Some(o) = self.objects.get(idx) else {
                    return false;
                };
                if o.locked {
                    return false;
                }
                (o.position, o.rpy_rad, o.scale, o.rot_cols())
            }
        };
        let axes = gizmo_axes(rot_cols, self.coord_space);
        let to_cam = v_norm(v_sub(cam_eye, pre_pos));
        let make_axis_plane = |ax: [f32; 3]| -> [f32; 3] {
            let perp = v_cross(ax, to_cam);
            let n = v_cross(perp, ax);
            if v_len(n) < 1e-4 { to_cam } else { v_norm(n) }
        };
        let (axis_dir, axis_b, plane_normal) = match handle {
            GizmoHandle::MoveX | GizmoHandle::ScaleX => (axes[0], [0.0; 3], make_axis_plane(axes[0])),
            GizmoHandle::MoveY | GizmoHandle::ScaleY => (axes[1], [0.0; 3], make_axis_plane(axes[1])),
            GizmoHandle::MoveZ | GizmoHandle::ScaleZ => (axes[2], [0.0; 3], make_axis_plane(axes[2])),
            GizmoHandle::MoveXY => (axes[0], axes[1], axes[2]),
            GizmoHandle::MoveXZ => (axes[0], axes[2], axes[1]),
            GizmoHandle::MoveYZ => (axes[1], axes[2], axes[0]),
            GizmoHandle::RotateX => (axes[0], axes[1], axes[0]),
            GizmoHandle::RotateY => (axes[1], axes[2], axes[1]),
            GizmoHandle::RotateZ => (axes[2], axes[0], axes[2]),
            GizmoHandle::ScaleUniform => (to_cam, [0.0; 3], to_cam),
        };
        let Some(start_hit) = ray_plane_hit(ray_origin, ray_dir, pre_pos, plane_normal) else {
            return false;
        };
        let start_angle = if matches!(handle, GizmoHandle::RotateX | GizmoHandle::RotateY | GizmoHandle::RotateZ) {
            let [u, v, _] = basis_with_z(axis_dir, axis_b);
            let rel = v_sub(start_hit, pre_pos);
            v_dot(rel, v).atan2(v_dot(rel, u))
        } else {
            0.0
        };
        self.active_drag = Some(ActiveGizmoDrag {
            handle,
            target,
            start_hit,
            pre_snapshot: self.snapshot(),
            pre_pos,
            pre_rpy,
            pre_scale,
            axis_dir,
            axis_b,
            plane_normal,
            start_angle,
            origin: pre_pos,
            cam_eye,
            hud_delta: String::new(),
        });
        true
    }

    pub fn update_gizmo_drag(
        &mut self,
        ray_origin: [f32; 3],
        ray_dir: [f32; 3],
        fine: bool,
    ) -> bool {
        let Some(mut drag) = self.active_drag.take() else {
            return false;
        };
        let Some(hit) = ray_plane_hit(ray_origin, ray_dir, drag.origin, drag.plane_normal) else {
            self.active_drag = Some(drag);
            return false;
        };
        let delta_vec = v_sub(hit, drag.start_hit);
        let mult = if fine { 0.1 } else { 1.0 };
        let snap_val = |v: f32, step: f32| -> f32 {
            if self.snap.enabled && step > 1e-6 {
                (v / step).round() * step
            } else {
                v
            }
        };
        let mut new_pos = drag.pre_pos;
        let mut new_rpy = drag.pre_rpy;
        let mut new_scale = drag.pre_scale;
        match drag.handle {
            GizmoHandle::MoveX | GizmoHandle::MoveY | GizmoHandle::MoveZ => {
                let d = snap_val(v_dot(delta_vec, drag.axis_dir) * mult, self.snap.grid_step_m);
                new_pos = v_add(drag.pre_pos, v_scale(drag.axis_dir, d));
                let ax = match drag.handle {
                    GizmoHandle::MoveX => "X",
                    GizmoHandle::MoveY => "Y",
                    _ => "Z",
                };
                drag.hud_delta = format!("Move [{ax}] Δ{d:+.3} m");
            }
            GizmoHandle::MoveXY | GizmoHandle::MoveXZ | GizmoHandle::MoveYZ => {
                let d1 = snap_val(v_dot(delta_vec, drag.axis_dir) * mult, self.snap.grid_step_m);
                let d2 = snap_val(v_dot(delta_vec, drag.axis_b) * mult, self.snap.grid_step_m);
                new_pos = v_add(
                    drag.pre_pos,
                    v_add(v_scale(drag.axis_dir, d1), v_scale(drag.axis_b, d2)),
                );
                let pl = match drag.handle {
                    GizmoHandle::MoveXY => "XY",
                    GizmoHandle::MoveXZ => "XZ",
                    _ => "YZ",
                };
                drag.hud_delta = format!("Move [{pl}] Δ({d1:+.3}, {d2:+.3}) m");
            }
            GizmoHandle::RotateX | GizmoHandle::RotateY | GizmoHandle::RotateZ => {
                let [u, v, _] = basis_with_z(drag.axis_dir, drag.axis_b);
                let rel = v_sub(hit, drag.origin);
                let cur_angle = v_dot(rel, v).atan2(v_dot(rel, u));
                let mut d = cur_angle - drag.start_angle;
                while d > std::f32::consts::PI {
                    d -= std::f32::consts::TAU;
                }
                while d < -std::f32::consts::PI {
                    d += std::f32::consts::TAU;
                }
                d *= mult;
                let step_rad = self.snap.angle_step_deg.to_radians();
                d = snap_val(d, step_rad);
                let (idx, lbl) = match drag.handle {
                    GizmoHandle::RotateX => (0, "Roll"),
                    GizmoHandle::RotateY => (1, "Pitch"),
                    _ => (2, "Yaw"),
                };
                new_rpy[idx] = drag.pre_rpy[idx] + d;
                drag.hud_delta = format!("Rotate [{lbl}] Δ{:+.1}°", d.to_degrees());
            }
            GizmoHandle::ScaleX | GizmoHandle::ScaleY | GizmoHandle::ScaleZ => {
                let d = snap_val(v_dot(delta_vec, drag.axis_dir) * mult, self.snap.scale_step);
                let (idx, lbl) = match drag.handle {
                    GizmoHandle::ScaleX => (0, "SX"),
                    GizmoHandle::ScaleY => (1, "SY"),
                    _ => (2, "SZ"),
                };
                new_scale[idx] = (drag.pre_scale[idx] + d).max(0.005);
                drag.hud_delta = format!("Scale [{lbl}] {:.3} m", new_scale[idx]);
            }
            GizmoHandle::ScaleUniform => {
                let d0 = v_dot(v_sub(drag.start_hit, drag.origin), v_norm(v_sub(drag.cam_eye, drag.origin)));
                let _ = d0;
                let raw = v_dot(delta_vec, [0.577, 0.577, 0.577]) * mult;
                let d = snap_val(raw, self.snap.scale_step);
                for k in 0..3 {
                    new_scale[k] = (drag.pre_scale[k] + d).max(0.005);
                }
                drag.hud_delta = format!("Scale [XYZ] Δ{d:+.3} m");
            }
        }
        match drag.target {
            EditorSelection::Robot => {
                self.robot_initial_pose.position = [new_pos[0] as f64, new_pos[1] as f64, new_pos[2] as f64];
                self.robot_initial_pose.rpy_rad = [new_rpy[0] as f64, new_rpy[1] as f64, new_rpy[2] as f64];
            }
            EditorSelection::Prop(idx) => {
                if let Some(obj) = self.objects.get_mut(idx) {
                    obj.position = new_pos;
                    obj.rpy_rad = new_rpy;
                    obj.scale = new_scale;
                }
            }
        }
        self.active_drag = Some(drag);
        true
    }

    pub fn end_gizmo_drag(&mut self) -> bool {
        let Some(drag) = self.active_drag.take() else {
            return false;
        };
        let changed = match drag.target {
            EditorSelection::Robot => {
                self.robot_initial_pose != drag.pre_snapshot.robot_initial_pose
            }
            EditorSelection::Prop(idx) => {
                self.objects.get(idx) != drag.pre_snapshot.objects.get(idx)
            }
        };
        if changed {
            self.push_undo(drag.pre_snapshot);
        }
        changed
    }

    pub fn cancel_gizmo_drag(&mut self) -> bool {
        let Some(drag) = self.active_drag.take() else {
            return false;
        };
        self.objects = drag.pre_snapshot.objects;
        self.robot_initial_pose = drag.pre_snapshot.robot_initial_pose;
        true
    }

    pub fn scene_world_aabb(&self) -> ([f32; 3], [f32; 3]) {
        let rp = self.robot_initial_pose.position;
        let mut bmin = [rp[0] as f32 - 0.35, rp[1] as f32 - 0.35, rp[2] as f32];
        let mut bmax = [rp[0] as f32 + 0.35, rp[1] as f32 + 0.35, rp[2] as f32 + 1.35];
        for obj in &self.objects {
            let (omin, omax) = obj.world_aabb();
            for k in 0..3 {
                bmin[k] = bmin[k].min(omin[k]);
                bmax[k] = bmax[k].max(omax[k]);
            }
        }
        (bmin, bmax)
    }

    pub fn selected_world_aabb(&self) -> Option<([f32; 3], [f32; 3])> {
        if self.robot_selected {
            let rp = self.robot_initial_pose.position;
            return Some((
                [rp[0] as f32 - 0.4, rp[1] as f32 - 0.4, rp[2] as f32],
                [rp[0] as f32 + 0.4, rp[1] as f32 + 0.4, rp[2] as f32 + 1.4],
            ));
        }
        self.selected_idx
            .and_then(|i| self.objects.get(i))
            .map(SceneObject3D::world_aabb)
    }

    pub fn modal_hud_text(&self, en: bool) -> String {
        if let Some(drag) = &self.active_drag {
            if !drag.hud_delta.is_empty() {
                return drag.hud_delta.clone();
            }
        }
        let Some(m) = &self.modal else {
            return String::new();
        };
        let op = match (m.op, en) {
            (TransformOp::Grab, false) => "移动 (G)",
            (TransformOp::Grab, true) => "Grab (G)",
            (TransformOp::Rotate, false) => "旋转 (R)",
            (TransformOp::Rotate, true) => "Rotate (R)",
            (TransformOp::Scale, false) => "缩放 (S)",
            (TransformOp::Scale, true) => "Scale (S)",
        };
        let axis = match m.axis {
            Some(AxisConstraint::X) => "X",
            Some(AxisConstraint::Y) => "Y",
            Some(AxisConstraint::Z) => "Z",
            None => if en { "Free" } else { "自由" },
        };
        let fine = if m.fine { " · 0.1×" } else { "" };
        if en {
            format!("{op} [{axis}]{fine} · LMB/Enter Confirm · Esc Cancel")
        } else {
            format!("{op} [{axis}轴]{fine} · 左键/Enter 确认 · Esc 取消")
        }
    }
}

/// Build unit cube mesh `(positions, normals, indices)` centered at origin `[-0.5, +0.5]`.
pub fn unit_box_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    let faces: [([[f32; 3]; 4], [f32; 3]); 6] = [
        ([[-0.5, -0.5, 0.5], [0.5, -0.5, 0.5], [0.5, 0.5, 0.5], [-0.5, 0.5, 0.5]], [0.0, 0.0, 1.0]),
        ([[-0.5, 0.5, -0.5], [0.5, 0.5, -0.5], [0.5, -0.5, -0.5], [-0.5, -0.5, -0.5]], [0.0, 0.0, -1.0]),
        ([[0.5, -0.5, -0.5], [0.5, 0.5, -0.5], [0.5, 0.5, 0.5], [0.5, -0.5, 0.5]], [1.0, 0.0, 0.0]),
        ([[-0.5, 0.5, -0.5], [-0.5, -0.5, -0.5], [-0.5, -0.5, 0.5], [-0.5, 0.5, 0.5]], [-1.0, 0.0, 0.0]),
        ([[-0.5, 0.5, 0.5], [0.5, 0.5, 0.5], [0.5, 0.5, -0.5], [-0.5, 0.5, -0.5]], [0.0, 1.0, 0.0]),
        ([[-0.5, -0.5, -0.5], [0.5, -0.5, -0.5], [0.5, -0.5, 0.5], [-0.5, -0.5, 0.5]], [0.0, -1.0, 0.0]),
    ];
    let mut pos = Vec::with_capacity(24);
    let mut nrm = Vec::with_capacity(24);
    let mut idx = Vec::with_capacity(36);
    for (quad, n) in faces {
        let base = pos.len() as u32;
        pos.extend_from_slice(&quad);
        nrm.extend_from_slice(&[n, n, n, n]);
        idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (pos, nrm, idx)
}

/// Build unit cylinder mesh centered at origin (diameter=1, height=1 along Z).
pub fn unit_cylinder_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    const SEG: usize = 16;
    let mut pos = Vec::new();
    let mut nrm = Vec::new();
    let mut idx = Vec::new();
    for i in 0..SEG {
        let a0 = (i as f32 / SEG as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / SEG as f32) * std::f32::consts::TAU;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let base = pos.len() as u32;
        pos.push([0.5 * c0, 0.5 * s0, -0.5]);
        pos.push([0.5 * c1, 0.5 * s1, -0.5]);
        pos.push([0.5 * c1, 0.5 * s1, 0.5]);
        pos.push([0.5 * c0, 0.5 * s0, 0.5]);
        nrm.push([c0, s0, 0.0]);
        nrm.push([c1, s1, 0.0]);
        nrm.push([c1, s1, 0.0]);
        nrm.push([c0, s0, 0.0]);
        idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let bot_c = pos.len() as u32;
    pos.push([0.0, 0.0, -0.5]);
    nrm.push([0.0, 0.0, -1.0]);
    for i in 0..SEG {
        let a0 = (i as f32 / SEG as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / SEG as f32) * std::f32::consts::TAU;
        let base = pos.len() as u32;
        pos.push([0.5 * a1.cos(), 0.5 * a1.sin(), -0.5]);
        pos.push([0.5 * a0.cos(), 0.5 * a0.sin(), -0.5]);
        nrm.push([0.0, 0.0, -1.0]);
        nrm.push([0.0, 0.0, -1.0]);
        idx.extend_from_slice(&[bot_c, base, base + 1]);
    }
    let top_c = pos.len() as u32;
    pos.push([0.0, 0.0, 0.5]);
    nrm.push([0.0, 0.0, 1.0]);
    for i in 0..SEG {
        let a0 = (i as f32 / SEG as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / SEG as f32) * std::f32::consts::TAU;
        let base = pos.len() as u32;
        pos.push([0.5 * a0.cos(), 0.5 * a0.sin(), 0.5]);
        pos.push([0.5 * a1.cos(), 0.5 * a1.sin(), 0.5]);
        nrm.push([0.0, 0.0, 1.0]);
        nrm.push([0.0, 0.0, 1.0]);
        idx.extend_from_slice(&[top_c, base, base + 1]);
    }
    (pos, nrm, idx)
}

/// Build unit UV sphere mesh centered at origin (diameter=1).
pub fn unit_sphere_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    const LAT: usize = 10;
    const LON: usize = 16;
    let mut pos = Vec::new();
    let mut nrm = Vec::new();
    let mut idx = Vec::new();
    for i in 0..=LAT {
        let theta = (i as f32 / LAT as f32) * std::f32::consts::PI;
        let (st, ct) = theta.sin_cos();
        for j in 0..=LON {
            let phi = (j as f32 / LON as f32) * std::f32::consts::TAU;
            let (sp, cp) = phi.sin_cos();
            let n = [st * cp, st * sp, ct];
            pos.push([0.5 * n[0], 0.5 * n[1], 0.5 * n[2]]);
            nrm.push(n);
        }
    }
    let stride = (LON + 1) as u32;
    for i in 0..LAT as u32 {
        for j in 0..LON as u32 {
            let a = i * stride + j;
            let b = a + stride;
            idx.extend_from_slice(&[a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    (pos, nrm, idx)
}

/// Procedural slender Blender 4.x arrow shaft extending from `z=0` to `z=1` with radius `0.0085`.
pub fn gizmo_shaft_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    const SEG: usize = 16;
    let r = 0.0085f32;
    let mut pos = Vec::new();
    let mut nrm = Vec::new();
    let mut idx = Vec::new();
    for i in 0..SEG {
        let a0 = (i as f32 / SEG as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / SEG as f32) * std::f32::consts::TAU;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let base = pos.len() as u32;
        pos.push([r * c0, r * s0, 0.0]);
        pos.push([r * c1, r * s1, 0.0]);
        pos.push([r * c1, r * s1, 1.0]);
        pos.push([r * c0, r * s0, 1.0]);
        nrm.push([c0, s0, 0.0]);
        nrm.push([c1, s1, 0.0]);
        nrm.push([c1, s1, 0.0]);
        nrm.push([c0, s0, 0.0]);
        idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (pos, nrm, idx)
}

/// Procedural slender Blender 4.x arrow cone extending from `z=0` to `z=0.15` with base radius `0.028`.
pub fn gizmo_cone_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    const SEG: usize = 20;
    let r = 0.028f32;
    let h = 0.15f32;
    let mut pos = Vec::new();
    let mut nrm = Vec::new();
    let mut idx = Vec::new();
    for i in 0..SEG {
        let a0 = (i as f32 / SEG as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / SEG as f32) * std::f32::consts::TAU;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let base = pos.len() as u32;
        pos.push([r * c0, r * s0, 0.0]);
        pos.push([r * c1, r * s1, 0.0]);
        pos.push([0.0, 0.0, h]);
        let nm = v_norm([(c0 + c1) * 0.5, (s0 + s1) * 0.5, r / h]);
        nrm.extend_from_slice(&[nm, nm, nm]);
        idx.extend_from_slice(&[base, base + 1, base + 2]);
        let b2 = pos.len() as u32;
        pos.push([0.0, 0.0, 0.0]);
        pos.push([r * c1, r * s1, 0.0]);
        pos.push([r * c0, r * s0, 0.0]);
        nrm.extend_from_slice(&[[0.0, 0.0, -1.0]; 3]);
        idx.extend_from_slice(&[b2, b2 + 1, b2 + 2]);
    }
    (pos, nrm, idx)
}

/// Thin plane drag patch (`0.12 x 0.12 x 0.003`) centered at origin.
pub fn gizmo_plane_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    let (mut pos, nrm, idx) = unit_box_mesh();
    for p in &mut pos {
        p[0] *= 0.12;
        p[1] *= 0.12;
        p[2] *= 0.003;
    }
    (pos, nrm, idx)
}

/// Sleek cube handle (`0.048` edge) centered at origin.
pub fn gizmo_cube_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    let (mut pos, nrm, idx) = unit_box_mesh();
    for p in &mut pos {
        p[0] *= 0.048;
        p[1] *= 0.048;
        p[2] *= 0.048;
    }
    (pos, nrm, idx)
}

/// Smooth slender torus ring in XY plane (major radius `0.86`, minor radius `0.0095`).
pub fn gizmo_ring_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    const MAJ: usize = 64;
    const MIN: usize = 12;
    let r_maj = 0.86f32;
    let r_min = 0.0095f32;
    let mut pos = Vec::with_capacity((MAJ + 1) * (MIN + 1));
    let mut nrm = Vec::with_capacity((MAJ + 1) * (MIN + 1));
    let mut idx = Vec::with_capacity(MAJ * MIN * 6);
    for i in 0..=MAJ {
        let u = (i as f32 / MAJ as f32) * std::f32::consts::TAU;
        let (su, cu) = u.sin_cos();
        for j in 0..=MIN {
            let v = (j as f32 / MIN as f32) * std::f32::consts::TAU;
            let (sv, cv) = v.sin_cos();
            let rad = r_maj + r_min * cv;
            pos.push([rad * cu, rad * su, r_min * sv]);
            nrm.push([cv * cu, cv * su, sv]);
        }
    }
    let stride = (MIN + 1) as u32;
    for i in 0..MAJ as u32 {
        for j in 0..MIN as u32 {
            let a = i * stride + j;
            let b = a + stride;
            idx.extend_from_slice(&[a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    (pos, nrm, idx)
}

/// Flat ground heading chevron in XY plane (`z = 0..0.004`, base `x = 0`, tip `x = 0.11`).
pub fn gizmo_chevron_mesh() -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    let h = 0.004f32;
    let v0 = [0.0f32, -0.055, 0.0];
    let v1 = [0.11, 0.0, 0.0];
    let v2 = [0.0, 0.055, 0.0];
    let v3 = [0.0, -0.055, h];
    let v4 = [0.11, 0.0, h];
    let v5 = [0.0, 0.055, h];
    let pos = vec![
        v3, v4, v5, // top
        v0, v2, v1, // bottom
        v0, v1, v4, v3, // side 0-1
        v1, v2, v5, v4, // side 1-2
        v2, v0, v3, v5, // side 2-0
    ];
    let nrm = vec![
        [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0], [0.0, 0.0, -1.0], [0.0, 0.0, -1.0],
        [0.45, -0.89, 0.0], [0.45, -0.89, 0.0], [0.45, -0.89, 0.0], [0.45, -0.89, 0.0],
        [0.45, 0.89, 0.0], [0.45, 0.89, 0.0], [0.45, 0.89, 0.0], [0.45, 0.89, 0.0],
        [-1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [-1.0, 0.0, 0.0],
    ];
    let idx = vec![
        0, 1, 2,
        3, 4, 5,
        6, 7, 8, 6, 8, 9,
        10, 11, 12, 10, 12, 13,
        14, 15, 16, 14, 16, 17,
    ];
    (pos, nrm, idx)
}

#[derive(Clone, Debug)]
pub struct NormalizedPropMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    /// Physical extents `[sx, sy, sz]` in meters after applying `unit_scale`.
    pub extents_m: [f32; 3],
}

fn build_normalized_mesh(raw_tris: &[[[f32; 3]; 3]], unit_scale: f32) -> Result<NormalizedPropMesh, String> {
    if raw_tris.is_empty() {
        return Err("Mesh contains zero triangles".into());
    }
    if raw_tris.len() > 250_000 {
        return Err(format!("Mesh too large ({} triangles > 250000 limit)", raw_tris.len()));
    }
    let s = if unit_scale.is_finite() && unit_scale > 0.0 {
        unit_scale
    } else {
        1.0
    };
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    for tri in raw_tris {
        for v in tri {
            for k in 0..3 {
                let sv = v[k] * s;
                if !sv.is_finite() {
                    return Err("Mesh contains non-finite vertex coordinate".into());
                }
                bmin[k] = bmin[k].min(sv);
                bmax[k] = bmax[k].max(sv);
            }
        }
    }
    let center = [
        (bmin[0] + bmax[0]) * 0.5,
        (bmin[1] + bmax[1]) * 0.5,
        (bmin[2] + bmax[2]) * 0.5,
    ];
    let extents_m = [
        (bmax[0] - bmin[0]).max(0.005),
        (bmax[1] - bmin[1]).max(0.005),
        (bmax[2] - bmin[2]).max(0.005),
    ];
    let mut positions = Vec::with_capacity(raw_tris.len() * 3);
    let mut normals = Vec::with_capacity(raw_tris.len() * 3);
    let mut indices = Vec::with_capacity(raw_tris.len() * 3);
    for tri in raw_tris {
        let mut pts = [[0.0f32; 3]; 3];
        for (vi, v) in tri.iter().enumerate() {
            pts[vi] = [
                (v[0] * s - center[0]) / extents_m[0],
                (v[1] * s - center[1]) / extents_m[1],
                (v[2] * s - center[2]) / extents_m[2],
            ];
        }
        let ab = v_sub(pts[1], pts[0]);
        let ac = v_sub(pts[2], pts[0]);
        let n = v_norm(v_cross(ab, ac));
        let base = positions.len() as u32;
        positions.extend_from_slice(&pts);
        normals.extend_from_slice(&[n, n, n]);
        indices.extend_from_slice(&[base, base + 1, base + 2]);
    }
    Ok(NormalizedPropMesh {
        positions,
        normals,
        indices,
        extents_m,
    })
}

/// Pure-Rust zero-dependency binary + ASCII STL parser returning normalized unit mesh & extents.
pub fn parse_stl_mesh(bytes: &[u8], unit_scale: f32) -> Result<NormalizedPropMesh, String> {
    if bytes.len() >= 84 {
        let count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        let expected = 84usize.saturating_add(count.saturating_mul(50));
        if expected == bytes.len() && count > 0 {
            if count > 250_000 {
                return Err(format!("Binary STL too large ({count} triangles)"));
            }
            let mut tris = Vec::with_capacity(count);
            for i in 0..count {
                let off = 84 + i * 50 + 12; // skip facet normal
                let rd = |o: usize| -> f32 {
                    f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
                };
                tris.push([
                    [rd(off), rd(off + 4), rd(off + 8)],
                    [rd(off + 12), rd(off + 16), rd(off + 20)],
                    [rd(off + 24), rd(off + 28), rd(off + 32)],
                ]);
            }
            return build_normalized_mesh(&tris, unit_scale);
        }
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "Invalid ASCII STL encoding".to_string())?;
    let mut verts: Vec<[f32; 3]> = Vec::new();
    let mut tris: Vec<[[f32; 3]; 3]> = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if it.next() == Some("vertex") {
            let (Some(xs), Some(ys), Some(zs)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            let x = xs.parse::<f32>().map_err(|e| format!("STL vertex X: {e}"))?;
            let y = ys.parse::<f32>().map_err(|e| format!("STL vertex Y: {e}"))?;
            let z = zs.parse::<f32>().map_err(|e| format!("STL vertex Z: {e}"))?;
            verts.push([x, y, z]);
            if verts.len() == 3 {
                tris.push([verts[0], verts[1], verts[2]]);
                verts.clear();
            }
        }
    }
    build_normalized_mesh(&tris, unit_scale)
}

/// Pure-Rust zero-dependency Wavefront `.obj` parser supporting triangles, quads, and n-gons.
pub fn parse_obj_mesh(text: &str, unit_scale: f32) -> Result<NormalizedPropMesh, String> {
    let mut verts: Vec<[f32; 3]> = Vec::new();
    let mut tris: Vec<[[f32; 3]; 3]> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut it = trimmed.split_whitespace();
        match it.next() {
            Some("v") => {
                let (Some(xs), Some(ys), Some(zs)) = (it.next(), it.next(), it.next()) else {
                    continue;
                };
                let x = xs.parse::<f32>().map_err(|e| format!("OBJ vertex X: {e}"))?;
                let y = ys.parse::<f32>().map_err(|e| format!("OBJ vertex Y: {e}"))?;
                let z = zs.parse::<f32>().map_err(|e| format!("OBJ vertex Z: {e}"))?;
                verts.push([x, y, z]);
            }
            Some("f") => {
                let mut idxs = Vec::new();
                for tok in it {
                    let head = tok.split('/').next().unwrap_or("");
                    let raw_idx = head
                        .parse::<isize>()
                        .map_err(|e| format!("OBJ face index '{tok}': {e}"))?;
                    let resolved = if raw_idx > 0 {
                        (raw_idx - 1) as usize
                    } else if raw_idx < 0 {
                        let len = verts.len() as isize;
                        let p = len + raw_idx;
                        if p < 0 {
                            return Err(format!("OBJ negative face index out of range: {raw_idx}"));
                        }
                        p as usize
                    } else {
                        return Err("OBJ face index cannot be 0".into());
                    };
                    if resolved >= verts.len() {
                        return Err(format!("OBJ face index out of range: {raw_idx}"));
                    }
                    idxs.push(resolved);
                }
                for i in 1..idxs.len().saturating_sub(1) {
                    tris.push([verts[idxs[0]], verts[idxs[i]], verts[idxs[i + 1]]]);
                }
            }
            _ => {}
        }
    }
    build_normalized_mesh(&tris, unit_scale)
}

pub fn load_external_prop_mesh(
    path: &std::path::Path,
    unit_scale: f32,
) -> Result<NormalizedPropMesh, String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let bytes = std::fs::read(path).map_err(|e| format!("Read mesh {}: {e}", path.display()))?;
    match ext.as_str() {
        "stl" => parse_stl_mesh(&bytes, unit_scale),
        "obj" => {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| "OBJ file is not valid UTF-8".to_string())?;
            parse_obj_mesh(text, unit_scale)
        }
        other => Err(format!("Unsupported mesh format '.{other}' (expected .stl or .obj)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel_luminance(hex: u32) -> f64 {
        let ch = |shift: u32| -> f64 {
            let s = ((hex >> shift) & 0xFF) as f64 / 255.0;
            if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
    }

    fn wcag_contrast(fg: u32, bg: u32) -> f64 {
        let l1 = rel_luminance(fg);
        let l2 = rel_luminance(bg);
        (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
    }

    #[test]
    fn scene_editor_ray_obb_picking_snap_and_blender_modal_undo() {
        let mut st = SceneEditorState::default();
        let mut table = SceneObject3D::new_prop(PrimitiveKind::Table, "Table", [0.5, 0.0, 0.36]);
        table.scale = [0.5, 0.8, 0.72];
        snap_to_ground(&mut table);
        assert!(table.world_aabb().0[2].abs() < 1e-5);
        st.add_object(table);

        let mut cube = SceneObject3D::new_prop(PrimitiveKind::Box, "Red Cube", [0.5, 0.0, 1.0]);
        cube.scale = [0.1, 0.1, 0.1];
        cube.rpy_rad = [0.0, 0.0, 0.45];
        st.add_object(cube);
        assert!(st.snap_selected_surface());
        assert!((st.objects[1].world_aabb().0[2] - 0.72).abs() < 1e-4);

        // Ray hits rotated cube, misses background.
        let hit = pick_object([0.5, -2.0, 0.77], [0.0, 1.0, 0.0], &st.objects);
        assert_eq!(hit, Some(1));
        assert_eq!(pick_object([5.0, -2.0, 5.0], [0.0, 1.0, 0.0], &st.objects), None);

        // Blender modal: G + X + Shift (0.1x), Esc cancels, LMB confirms, Ctrl+Z undoes.
        let orig_x = st.objects[1].position[0];
        assert!(st.begin_modal(TransformOp::Grab));
        st.toggle_axis(AxisConstraint::X);
        st.apply_modal_delta(1.0, true);
        assert!((st.objects[1].position[0] - (orig_x + 0.1)).abs() < 1e-5);
        assert!(st.cancel_modal());
        assert!((st.objects[1].position[0] - orig_x).abs() < 1e-5);

        assert!(st.begin_modal(TransformOp::Grab));
        st.toggle_axis(AxisConstraint::X);
        st.apply_modal_delta(1.0, true);
        assert!(st.confirm_modal());
        assert!((st.objects[1].position[0] - (orig_x + 0.1)).abs() < 1e-5);
        assert!(st.undo());
        assert!((st.objects[1].position[0] - orig_x).abs() < 1e-5);
    }

    #[test]
    fn scene_editor_persists_objects_roundtrip_and_updates_thumbnail() {
        let mut st = SceneEditorState::default();
        st.add_object(SceneObject3D::new_prop(PrimitiveKind::Box, "Block", [0.4, 0.1, 0.8]));
        let mut props = json!({});
        let mut layout = json!({});
        st.write_to_props(&mut props);
        st.write_instances_to_layout(&mut layout);
        let mut st2 = SceneEditorState::default();
        st2.load_from_props(&props);
        assert_eq!(st2.objects.len(), 1);
        assert_eq!(st2.objects[0].name, "Block");
        assert_eq!(layout["instances"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn scene_editor_hud_colors_meet_wcag_contrast() {
        for i in 0..4 {
            let light = wcag_contrast(crate::style::STATUS_LIGHT_FG[i], crate::style::STATUS_LIGHT_BG[i]);
            let dark = wcag_contrast(crate::style::STATUS_DARK_FG[i], crate::style::STATUS_DARK_BG[i]);
            assert!(light >= 4.5, "light tone {i} contrast {light:.2} < 4.5");
            assert!(dark >= 4.5, "dark tone {i} contrast {dark:.2} < 4.5");
        }
    }

    #[test]
    fn g13_gizmo_pick_drag_redo_duplicate_and_robot_pose_undo() {
        let mut st = SceneEditorState::default();
        st.add_object(SceneObject3D::new_prop(PrimitiveKind::Box, "Cube", [0.4, 0.0, 0.8]));
        assert_eq!(st.objects.len(), 1);

        // Duplicate (Shift+D) + Undo + Redo
        assert!(st.duplicate_selected());
        assert_eq!(st.objects.len(), 2);
        assert!(st.undo());
        assert_eq!(st.objects.len(), 1);
        assert!(st.redo());
        assert_eq!(st.objects.len(), 2);

        // Move gizmo handle picking & drag on prop
        st.select_prop(0);
        let (orig, rot) = st.selected_origin_and_rot().unwrap();
        let cam = [0.4, -2.5, 0.8];
        let hit = pick_gizmo_handle(
            [0.85, -2.0, 0.8],
            [0.0, 1.0, 0.0],
            orig,
            rot,
            GizmoMode::Move,
            CoordSpace::World,
            1.0,
        );
        assert_eq!(hit, Some(GizmoHandle::MoveX));
        assert!(st.begin_gizmo_drag(GizmoHandle::MoveX, [0.85, -2.0, 0.8], [0.0, 1.0, 0.0], cam));
        st.snap.enabled = true;
        st.snap.grid_step_m = 0.05;
        assert!(st.update_gizmo_drag([1.12, -2.0, 0.8], [0.0, 1.0, 0.0], false));
        assert!((st.objects[0].position[0] - 0.65).abs() < 1e-4, "got {}", st.objects[0].position[0]);
        assert!(st.end_gizmo_drag());
        assert!(st.undo());
        assert!((st.objects[0].position[0] - 0.4).abs() < 1e-4);

        // Robot selection: rotate gizmo updates robot_initial_pose & undo/redo restores
        st.select_robot();
        assert!(st.begin_gizmo_drag(
            GizmoHandle::RotateZ,
            [0.86, 0.0, 2.0],
            [0.0, 0.0, -1.0],
            [0.0, 0.0, 2.0],
        ));
        st.snap.enabled = false;
        assert!(st.update_gizmo_drag([0.0, 0.86, 2.0], [0.0, 0.0, -1.0], false));
        assert!((st.robot_initial_pose.rpy_rad[2] - std::f64::consts::FRAC_PI_2).abs() < 1e-3);
        assert!(st.end_gizmo_drag());
        assert!(st.undo());
        assert!(st.robot_initial_pose.rpy_rad[2].abs() < 1e-5);
        assert!(st.redo());
        assert!((st.robot_initial_pose.rpy_rad[2] - std::f64::consts::FRAC_PI_2).abs() < 1e-3);

        // Procedural gizmo meshes are non-empty and valid
        for (p, n, i) in [
            gizmo_shaft_mesh(),
            gizmo_cone_mesh(),
            gizmo_plane_mesh(),
            gizmo_cube_mesh(),
            gizmo_ring_mesh(),
            gizmo_chevron_mesh(),
        ] {
            assert!(!p.is_empty() && p.len() == n.len() && !i.is_empty());
        }
        assert_eq!(robot_foot_marker_items(&st.robot_initial_pose, false).len(), 3);
        assert_eq!(robot_foot_marker_items(&st.robot_initial_pose, true).len(), 2);
        assert_eq!(gizmo_items(orig, rot, GizmoMode::Move, CoordSpace::World, 0.5, None, None).len(), 10);
        assert_eq!(gizmo_items(orig, rot, GizmoMode::Rotate, CoordSpace::Local, 0.5, None, None).len(), 4);
        assert_eq!(gizmo_items(orig, rot, GizmoMode::Scale, CoordSpace::World, 0.5, None, None).len(), 7);
    }

    #[test]
    fn g12_stl_ascii_binary_and_obj_parsers_normalize_with_unit_scale() {
        // ASCII STL in mm -> 0.001 scale yields 0.1m x 0.2m x 0.05m extents
        let ascii_stl = "\
solid tri
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 100 0 0
      vertex 0 200 50
    endloop
  endfacet
endsolid tri";
        let m_ascii = parse_stl_mesh(ascii_stl.as_bytes(), 0.001).unwrap();
        assert_eq!(m_ascii.indices.len(), 3);
        assert!((m_ascii.extents_m[0] - 0.1).abs() < 1e-4);
        assert!((m_ascii.extents_m[1] - 0.2).abs() < 1e-4);
        assert!((m_ascii.extents_m[2] - 0.05).abs() < 1e-4);

        // Binary STL (1 triangle)
        let mut bin = vec![0u8; 80];
        bin.extend_from_slice(&1u32.to_le_bytes());
        bin.extend_from_slice(&[0u8; 12]); // normal
        for v in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 10.0]] {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        bin.extend_from_slice(&[0u8; 2]); // attr byte count
        let m_bin = parse_stl_mesh(&bin, 0.01).unwrap();
        assert_eq!(m_bin.indices.len(), 3);
        assert!((m_bin.extents_m[0] - 0.1).abs() < 1e-4);

        // Wavefront OBJ quad fan triangulation
        let obj = "\
# quad
v 0 0 0
v 1 0 0
v 1 2 0
v 0 2 0
f 1/1/1 2/2/1 3/3/1 4/4/1";
        let m_obj = parse_obj_mesh(obj, 1.0).unwrap();
        assert_eq!(m_obj.indices.len(), 6);
        assert!((m_obj.extents_m[0] - 1.0).abs() < 1e-4);
        assert!((m_obj.extents_m[1] - 2.0).abs() < 1e-4);
    }

    #[test]
    fn red_green_g31_gizmo_and_props_emit_strictly_opaque_alpha_and_overlay_keys() {
        for kind in [
            PrimitiveKind::Box,
            PrimitiveKind::Cylinder,
            PrimitiveKind::Sphere,
            PrimitiveKind::Table,
            PrimitiveKind::TargetPad,
            PrimitiveKind::StlMesh { rel_path: "x.stl".into() },
        ] {
            assert_eq!(kind.default_color()[3], 1.0, "prop {kind:?} must be opaque");
        }
        let rot = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        for mode in [GizmoMode::Move, GizmoMode::Rotate, GizmoMode::Scale] {
            let items = gizmo_items([0.0, 0.0, 0.5], rot, mode, CoordSpace::World, 0.3, None, None);
            assert!(!items.is_empty());
            for it in &items {
                let expected_alpha_ok = if it.mesh_key == GIZMO_MESH_PLANE {
                    it.color[3] >= 0.35
                } else {
                    it.color[3] >= 0.80
                };
                assert!(expected_alpha_ok, "gizmo {mode:?} key {:x} unexpected alpha {}", it.mesh_key, it.color[3]);
                assert!((0x5201..=0x5206).contains(&it.mesh_key), "unexpected gizmo key {:x}", it.mesh_key);
            }
        }
        let compass = robot_foot_marker_items(&RobotInitialPose::default(), true);
        assert!(compass.iter().all(|it| it.mesh_key != GIZMO_MESH_CONE && it.mesh_key != GIZMO_MESH_SHAFT));
        for it in &compass {
            assert!(it.color[3] >= 0.70);
            assert!((0x5201..=0x5206).contains(&it.mesh_key));
        }
    }

    #[test]
    fn red_green_g56_blender_gizmo_slender_proportions_no_double_red_cone_and_easy_picking() {
        let (sp, _, _) = gizmo_shaft_mesh();
        let shaft_r = sp.iter().map(|v| (v[0] * v[0] + v[1] * v[1]).sqrt()).fold(0.0f32, f32::max);
        assert!(shaft_r <= 0.01, "shaft radius too thick: {shaft_r}");
        let (cp, _, _) = gizmo_cone_mesh();
        let cone_r = cp.iter().map(|v| (v[0] * v[0] + v[1] * v[1]).sqrt()).fold(0.0f32, f32::max);
        assert!(cone_r <= 0.032, "cone radius too bulky: {cone_r}");

        // Foot marker must emit NO cone or shaft when robot Move Gizmo is active (zero double red arrow).
        let marker = robot_foot_marker_items(&RobotInitialPose::default(), true);
        assert!(marker.iter().all(|it| it.mesh_key != GIZMO_MESH_CONE && it.mesh_key != GIZMO_MESH_SHAFT));
        assert!(marker.iter().any(|it| it.mesh_key == GIZMO_MESH_CHEVRON));

        // Picking remains generous even with slender visuals.
        let rot = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert_eq!(
            pick_gizmo_handle([0.55, -2.0, 0.04], [0.0, 1.0, 0.0], [0.0, 0.0, 0.0], rot, GizmoMode::Move, CoordSpace::World, 1.0),
            Some(GizmoHandle::MoveX)
        );
        assert_eq!(
            pick_gizmo_handle([0.27, 0.27, 2.0], [0.0, 0.0, -1.0], [0.0, 0.0, 0.0], rot, GizmoMode::Move, CoordSpace::World, 1.0),
            Some(GizmoHandle::MoveXY)
        );
        assert_eq!(
            pick_gizmo_handle([0.86, 0.0, 2.0], [0.0, 0.0, -1.0], [0.0, 0.0, 0.0], rot, GizmoMode::Rotate, CoordSpace::World, 1.0),
            Some(GizmoHandle::RotateZ)
        );
    }
}
