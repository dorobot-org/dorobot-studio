//! Pure-Rust deterministic CPU Z-buffer 3D thumbnail renderer (`320x200` JPEG).
//!
//! Makepad's `RobotView` renders to `TextureFormat::RenderBGRAu8` without a CPU
//! readback API, and headless unit tests have no GPU context. Rendering the
//! ground grid, principal robot silhouette, and `scene.props["objects"]` boxes
//! on the CPU via `jpeg-encoder` guarantees deterministic, fast thumbnails on
//! every `SaveScene` across Windows/macOS/Linux.

use dorobot_studio_core::api::robotics::{DeviceDefinition, SceneDefinition};
use jpeg_encoder::{ColorType, Encoder};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub const THUMB_WIDTH: usize = 320;
pub const THUMB_HEIGHT: usize = 200;
pub const DEFAULT_YAW_RAD: f32 = 0.72;
pub const DEFAULT_PITCH_RAD: f32 = 0.16;

struct Rasterizer {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
    zbuf: Vec<f32>,
    yaw: f32,
    pitch: f32,
    center: [f32; 3],
    cam_dist: f32,
    focal: f32,
}

impl Rasterizer {
    fn new(w: usize, h: usize, yaw: f32, pitch: f32) -> Self {
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            let t = y as f32 / (h.max(1) - 1) as f32;
            let r = (224.0 + (241.0 - 224.0) * t) as u8;
            let g = (231.0 + (245.0 - 231.0) * t) as u8;
            let b = (240.0 + (249.0 - 240.0) * t) as u8;
            for x in 0..w {
                let idx = (y * w + x) * 3;
                rgb[idx] = r;
                rgb[idx + 1] = g;
                rgb[idx + 2] = b;
            }
        }
        Self {
            w,
            h,
            rgb,
            zbuf: vec![f32::INFINITY; w * h],
            yaw,
            pitch,
            center: [0.15, 0.0, 0.72],
            cam_dist: 2.65,
            focal: 270.0,
        }
    }

    fn to_camera(&self, p: [f32; 3]) -> [f32; 3] {
        let dx = p[0] - self.center[0];
        let dy = p[1] - self.center[1];
        let dz = p[2] - self.center[2];
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let rx = cy * dx - sy * dy;
        let ry = sy * dx + cy * dy;
        let rz = dz;
        let depth = cp * ry - sp * rz + self.cam_dist;
        let up = sp * ry + cp * rz;
        [rx, up, depth]
    }

    fn project(&self, p: [f32; 3]) -> Option<(f32, f32, f32)> {
        let c = self.to_camera(p);
        if c[2] <= 0.15 {
            return None;
        }
        let inv_z = self.focal / c[2];
        Some((
            self.w as f32 * 0.5 + c[0] * inv_z,
            self.h as f32 * 0.52 - c[1] * inv_z,
            c[2],
        ))
    }

    fn put_px(&mut self, x: i32, y: i32, z: f32, color: [u8; 3]) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let i = y as usize * self.w + x as usize;
        if z < self.zbuf[i] {
            self.zbuf[i] = z;
            let o = i * 3;
            self.rgb[o] = color[0];
            self.rgb[o + 1] = color[1];
            self.rgb[o + 2] = color[2];
        }
    }

    fn draw_line(&mut self, a: [f32; 3], b: [f32; 3], color: [u8; 3]) {
        let (Some(pa), Some(pb)) = (self.project(a), self.project(b)) else {
            return;
        };
        let dx = pb.0 - pa.0;
        let dy = pb.1 - pa.1;
        let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let x = (pa.0 + dx * t).round() as i32;
            let y = (pa.1 + dy * t).round() as i32;
            let z = pa.2 + (pb.2 - pa.2) * t;
            self.put_px(x, y, z, color);
        }
    }

    fn draw_tri(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3], base_color: [u8; 3]) {
        let (Some(pa), Some(pb), Some(pc)) = (self.project(a), self.project(b), self.project(c))
        else {
            return;
        };
        let area = (pb.0 - pa.0) * (pc.1 - pa.1) - (pb.1 - pa.1) * (pc.0 - pa.0);
        if area.abs() < 0.01 {
            return;
        }
        // Simple directional Lambert shading.
        let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            ab[1] * ac[2] - ab[2] * ac[1],
            ab[2] * ac[0] - ab[0] * ac[2],
            ab[0] * ac[1] - ab[1] * ac[0],
        ];
        let nlen = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-6);
        let nx = n[0] / nlen;
        let ny = n[1] / nlen;
        let nz = n[2] / nlen;
        let light = [0.42f32, -0.35, 0.84];
        let ndl = (nx * light[0] + ny * light[1] + nz * light[2]).abs();
        let shade = (0.48 + 0.52 * ndl).clamp(0.0, 1.0);
        let color = [
            (base_color[0] as f32 * shade).min(255.0) as u8,
            (base_color[1] as f32 * shade).min(255.0) as u8,
            (base_color[2] as f32 * shade).min(255.0) as u8,
        ];

        let min_x = pa.0.min(pb.0).min(pc.0).floor().max(0.0) as i32;
        let max_x = pa.0.max(pb.0).max(pc.0).ceil().min((self.w - 1) as f32) as i32;
        let min_y = pa.1.min(pb.1).min(pc.1).floor().max(0.0) as i32;
        let max_y = pa.1.max(pb.1).max(pc.1).ceil().min((self.h - 1) as f32) as i32;
        let inv_area = 1.0 / area;
        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let w0 = ((pb.0 - px) * (pc.1 - py) - (pb.1 - py) * (pc.0 - px)) * inv_area;
                let w1 = ((pc.0 - px) * (pa.1 - py) - (pc.1 - py) * (pa.0 - px)) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let z = w0 * pa.2 + w1 * pb.2 + w2 * pc.2;
                    self.put_px(x, y, z, color);
                }
            }
        }
    }

    fn draw_box(&mut self, pos: [f32; 3], scale: [f32; 3], rpy: [f32; 3], color: [u8; 3]) {
        let hx = scale[0].abs().max(0.005) * 0.5;
        let hy = scale[1].abs().max(0.005) * 0.5;
        let hz = scale[2].abs().max(0.005) * 0.5;
        let (sr, cr) = rpy[0].sin_cos();
        let (sp, cp) = rpy[1].sin_cos();
        let (sy, cy) = rpy[2].sin_cos();
        let xform = |lx: f32, ly: f32, lz: f32| -> [f32; 3] {
            // Intrinsic ZYX rotation matching SceneObject3D / URDF.
            let y1 = cr * ly - sr * lz;
            let z1 = sr * ly + cr * lz;
            let x1 = lx;
            let x2 = cp * x1 + sp * z1;
            let z2 = -sp * x1 + cp * z1;
            let y2 = y1;
            let x3 = cy * x2 - sy * y2;
            let y3 = sy * x2 + cy * y2;
            [pos[0] + x3, pos[1] + y3, pos[2] + z2]
        };
        let c = [
            xform(-hx, -hy, -hz),
            xform(hx, -hy, -hz),
            xform(hx, hy, -hz),
            xform(-hx, hy, -hz),
            xform(-hx, -hy, hz),
            xform(hx, -hy, hz),
            xform(hx, hy, hz),
            xform(-hx, hy, hz),
        ];
        const FACES: [[usize; 4]; 6] = [
            [0, 1, 2, 3],
            [4, 5, 6, 7],
            [0, 1, 5, 4],
            [2, 3, 7, 6],
            [1, 2, 6, 5],
            [3, 0, 4, 7],
        ];
        for f in FACES {
            self.draw_tri(c[f[0]], c[f[1]], c[f[2]], color);
            self.draw_tri(c[f[0]], c[f[2]], c[f[3]], color);
        }
    }
}

fn read_vec3(v: Option<&Value>, default: [f32; 3]) -> [f32; 3] {
    let Some(arr) = v.and_then(Value::as_array) else {
        return default;
    };
    if arr.len() < 3 {
        return default;
    }
    [
        arr[0].as_f64().unwrap_or(default[0] as f64) as f32,
        arr[1].as_f64().unwrap_or(default[1] as f64) as f32,
        arr[2].as_f64().unwrap_or(default[2] as f64) as f32,
    ]
}

fn read_rgb(v: Option<&Value>, default: [u8; 3]) -> [u8; 3] {
    let Some(arr) = v.and_then(Value::as_array) else {
        return default;
    };
    if arr.len() < 3 {
        return default;
    }
    let ch = |idx: usize, d: u8| -> u8 {
        let f = arr[idx].as_f64().unwrap_or(d as f64 / 255.0);
        if f <= 1.0 && f >= 0.0 {
            (f * 255.0).round().clamp(0.0, 255.0) as u8
        } else {
            f.round().clamp(0.0, 255.0) as u8
        }
    };
    [ch(0, default[0]), ch(1, default[1]), ch(2, default[2])]
}

pub fn render_scene_thumbnail_jpeg(
    scene: &SceneDefinition,
    device: Option<&DeviceDefinition>,
) -> Result<Vec<u8>, String> {
    let mut r = Rasterizer::new(THUMB_WIDTH, THUMB_HEIGHT, DEFAULT_YAW_RAD, DEFAULT_PITCH_RAD);

    // 1. Floor reference grid.
    let grid_col = [180, 192, 208];
    for i in -4..=4 {
        let v = i as f32 * 0.25;
        r.draw_line([v, -1.0, 0.0], [v, 1.0, 0.0], grid_col);
        r.draw_line([-1.0, v, 0.0], [1.0, v, 0.0], grid_col);
    }

    // 2. Principal robot silhouette derived from profile family, transformed by robot_initial_pose.
    let rp = scene.robot_initial_pose;
    let rpos = [rp.position[0] as f32, rp.position[1] as f32, rp.position[2] as f32];
    let rrpy = [rp.rpy_rad[0] as f32, rp.rpy_rad[1] as f32, rp.rpy_rad[2] as f32];
    let (sr, cr) = rrpy[0].sin_cos();
    let (sp, cp) = rrpy[1].sin_cos();
    let (sy, cy) = rrpy[2].sin_cos();
    let xf = |p: [f32; 3]| -> [f32; 3] {
        let y1 = cr * p[1] - sr * p[2];
        let z1 = sr * p[1] + cr * p[2];
        let x2 = cp * p[0] + sp * z1;
        let z2 = -sp * p[0] + cp * z1;
        let x3 = cy * x2 - sy * y1;
        let y3 = sy * x2 + cy * y1;
        [rpos[0] + x3, rpos[1] + y3, rpos[2] + z2]
    };
    let add_rpy = |local_rpy: [f32; 3]| -> [f32; 3] {
        [local_rpy[0] + rrpy[0], local_rpy[1] + rrpy[1], local_rpy[2] + rrpy[2]]
    };
    // Ground coordinate triad + forward (+X) heading indicator at robot base.
    r.draw_line(xf([0.0, 0.0, 0.01]), xf([0.42, 0.0, 0.01]), [220, 48, 48]);
    r.draw_line(xf([0.42, 0.0, 0.01]), xf([0.33, 0.06, 0.01]), [220, 48, 48]);
    r.draw_line(xf([0.42, 0.0, 0.01]), xf([0.33, -0.06, 0.01]), [220, 48, 48]);
    r.draw_line(xf([0.0, 0.0, 0.01]), xf([0.0, 0.28, 0.01]), [42, 168, 88]);
    r.draw_line(xf([0.0, 0.0, 0.01]), xf([0.0, 0.0, 0.28]), [44, 114, 224]);

    let profile = device
        .map(|d| d.contract.robot_profile.as_str())
        .unwrap_or(scene.contract.robot_profile.as_str())
        .to_ascii_lowercase();
    let robot_body = if profile.contains("real") {
        [217, 119, 6]
    } else if profile.contains("rebot") || profile.contains("ur3") {
        [59, 130, 246]
    } else {
        [37, 87, 167]
    };
    if profile.contains("rebot") || profile.contains("ur3") || profile.contains("so101") {
        // Tabletop arm silhouette.
        r.draw_box(xf([0.0, 0.0, 0.05]), [0.20, 0.20, 0.10], add_rpy([0.0, 0.0, 0.0]), [71, 85, 105]);
        r.draw_box(xf([0.0, 0.0, 0.24]), [0.09, 0.09, 0.30], add_rpy([0.0, 0.15, 0.0]), robot_body);
        r.draw_box(xf([0.15, 0.0, 0.38]), [0.28, 0.07, 0.07], add_rpy([0.0, -0.25, 0.0]), robot_body);
        r.draw_box(xf([0.30, 0.0, 0.36]), [0.08, 0.12, 0.06], add_rpy([0.0, 0.0, 0.0]), [51, 65, 85]);
    } else {
        // Humanoid / biped silhouette (default G1 / AgiBot).
        r.draw_box(xf([0.0, 0.11, 0.35]), [0.11, 0.10, 0.68], add_rpy([0.0, 0.0, 0.0]), [71, 85, 105]);
        r.draw_box(xf([0.0, -0.11, 0.35]), [0.11, 0.10, 0.68], add_rpy([0.0, 0.0, 0.0]), [71, 85, 105]);
        r.draw_box(xf([0.0, 0.0, 0.94]), [0.22, 0.32, 0.44], add_rpy([0.0, 0.0, 0.0]), robot_body);
        r.draw_box(xf([0.0, 0.0, 1.30]), [0.18, 0.18, 0.20], add_rpy([0.0, 0.0, 0.0]), [51, 65, 85]);
        r.draw_box(xf([0.14, 0.23, 0.95]), [0.34, 0.08, 0.08], add_rpy([0.0, 0.3, 0.0]), [34, 139, 94]);
        r.draw_box(xf([0.14, -0.23, 0.95]), [0.34, 0.08, 0.08], add_rpy([0.0, 0.3, 0.0]), [217, 119, 6]);
    }

    // 3. Props from `scene.props["objects"]` (fallback to compact tabletop + block if empty).
    let objects = scene
        .props
        .get("objects")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty());
    if let Some(objs) = objects {
        for obj in objs {
            let pos = read_vec3(obj.get("position"), [0.45, 0.0, 0.72]);
            let scale = read_vec3(obj.get("scale"), [0.12, 0.12, 0.12]);
            let rpy = read_vec3(obj.get("rpy_rad").or_else(|| obj.get("rotation")), [0.0, 0.0, 0.0]);
            let col = read_rgb(obj.get("color_rgba"), [203, 68, 74]);
            r.draw_box(pos, scale, rpy, col);
        }
    } else {
        // Default tabletop reference prop for visual differentiation.
        r.draw_box([0.52, 0.0, 0.36], [0.50, 0.86, 0.72], [0.0, 0.0, 0.0], [186, 152, 118]);
        r.draw_box([0.46, -0.05, 0.76], [0.08, 0.08, 0.08], [0.0, 0.0, 0.25], [203, 68, 74]);
        r.draw_box([0.48, 0.18, 0.73], [0.14, 0.14, 0.02], [0.0, 0.0, 0.0], [37, 99, 235]);
    }

    let mut out = Vec::new();
    let encoder = Encoder::new(&mut out, 88);
    encoder
        .encode(&r.rgb, THUMB_WIDTH as u16, THUMB_HEIGHT as u16, ColorType::Rgb)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;
    Ok(out)
}

pub fn thumbnail_rel_path(scene: &SceneDefinition) -> String {
    format!(
        "thumbnails/{}@{}.jpg",
        scene.meta.reference.id, scene.meta.reference.version
    )
}

/// Atomically persist the JPEG thumbnail under `<data_root>/thumbnails/<id>@<ver>.jpg`
/// and return the relative path suitable for `scene.layout["thumbnail_rel_path"]`.
pub fn save_scene_thumbnail(
    data_root: &Path,
    scene: &SceneDefinition,
    device: Option<&DeviceDefinition>,
) -> Result<(String, PathBuf), String> {
    let rel = thumbnail_rel_path(scene);
    let abs = data_root.join(&rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create thumbnail dir: {e}"))?;
    }
    let bytes = render_scene_thumbnail_jpeg(scene, device)?;
    let tmp = abs.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, &bytes).map_err(|e| format!("write thumbnail tmp: {e}"))?;
    fs::rename(&tmp, &abs).map_err(|e| format!("rename thumbnail: {e}"))?;
    Ok((rel, abs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::api::robotics::{ResourceMeta, ResourceRef, RobotContract};
    use serde_json::json;

    #[test]
    fn renders_valid_320x200_jpeg_thumbnail() {
        let scene = SceneDefinition {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: "scene-test-a1b2".into(),
                    version: 1,
                },
                name: "Test Scene".into(),
                description: String::new(),
            },
            principal_device: ResourceRef {
                id: "robot-g1-0001".into(),
                version: 1,
            },
            contract: RobotContract {
                robot_profile: "unitree_g1_23dof_dex1".into(),
                base_mode: dorobot_studio_core::api::robotics::BaseMode::Fixed,
                action_schema: "pos25".into(),
                observation_schema: "obs".into(),
                physics_profile: "default".into(),
                sensor_profile: "3cam".into(),
            },
            simulator: dorobot_studio_core::api::robotics::SimulatorBackend::Mujoco,
            layout: json!({}),
            props: json!({
                "objects": [
                    {"id":"prop-cube-1","name":"Red Cube","primitive":"box","position":[0.45,0.0,0.76],"rpy_rad":[0.0,0.0,0.4],"scale":[0.1,0.1,0.1],"color_rgba":[0.9,0.2,0.2,1.0]}
                ]
            }),
            robot_initial_pose: dorobot_studio_core::api::robotics::RobotInitialPose::default(),
            builtin_sample: false,
        };
        let jpg = render_scene_thumbnail_jpeg(&scene, None).unwrap();
        assert!(jpg.len() > 1000, "unexpectedly small JPEG: {}", jpg.len());
        assert_eq!(&jpg[..2], &[0xFF, 0xD8], "missing JPEG SOI");
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9], "missing JPEG EOI");

        let mut moved = scene;
        moved.robot_initial_pose = dorobot_studio_core::api::robotics::RobotInitialPose {
            position: [0.35, -0.25, 0.0],
            rpy_rad: [0.0, 0.0, 1.2],
        };
        let jpg_moved = render_scene_thumbnail_jpeg(&moved, None).unwrap();
        assert_ne!(jpg, jpg_moved, "robot_initial_pose must visibly shift thumbnail");
    }
}
