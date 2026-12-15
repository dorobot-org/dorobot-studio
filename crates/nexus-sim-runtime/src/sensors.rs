//! Calibrated Nexus sensor rendering through Rust, without Python bindings.
//! This private carrier world consumes measured poses and is never simulated.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use glamx::{Mat3, Mat4, Pose3, Quat, Vec3};
use glamx::glam::camera::rh::proj::directx;
use kiss3d::camera::Camera3d;
use kiss3d::event::WindowEvent;
use kiss3d::window::{Canvas, OffscreenSurface, NumSamples};
use nexus_viewer3d::{BackendType, NexusViewer};
use nexus3d::prelude::{NexusState, RbdCoupling};
use rapier3d::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::File,
    io::BufReader,
    path::PathBuf,
    rc::Rc,
};

type Matrix = [[f32; 4]; 4];
fn pose(m: Matrix) -> Result<Pose3> {
    ensure!(
        m.iter().flatten().all(|v| v.is_finite()) && m[3] == [0., 0., 0., 1.],
        "Invalid sensor pose"
    );
    let r = Mat3::from_cols(
        Vec3::new(m[0][0], m[1][0], m[2][0]),
        Vec3::new(m[0][1], m[1][1], m[2][1]),
        Vec3::new(m[0][2], m[1][2], m[2][2]),
    );
    ensure!(
        (r.transpose() * r - Mat3::IDENTITY)
            .to_cols_array()
            .iter()
            .all(|v| v.abs() < 1e-3)
            && (r.determinant() - 1.).abs() < 1e-3,
        "Sensor rotation must be orthonormal"
    );
    Ok(Pose3::from_parts(
        Vec3::new(m[0][3], m[1][3], m[2][3]),
        Quat::from_mat3(&r).normalize(),
    ))
}
fn size(w: u32, h: u32) -> Result<()> {
    ensure!(
        w > 0 && h > 0 && w <= 4096 && h <= 4096 && w as u64 * h as u64 <= 8_388_608,
        "Sensor resolution exceeds limit"
    );
    Ok(())
}
fn color(c: &[f32]) -> Result<()> {
    ensure!(
        c.iter().all(|v| v.is_finite() && (0. ..=1.).contains(v)),
        "Invalid sensor color"
    );
    Ok(())
}

fn validate_camera(camera: &Camera) -> Result<()> {
    size(camera.width, camera.height)?;
    ensure!(
        !camera.id.is_empty()
            && camera.vfov.is_finite()
            && camera.vfov > 0.
            && camera.vfov < 180.
            && camera.near.is_finite()
            && camera.far.is_finite()
            && camera.near > 0.
            && camera.far > camera.near,
        "Invalid camera projection"
    );
    Ok(())
}

fn frame_budget(width: u32, height: u32, depth: bool, segmentation: bool) -> Result<()> {
    size(width, height)?;
    let pixels = width as usize * height as usize;
    let mut encoded = (pixels * 3).div_ceil(3) * 4;
    if depth {
        encoded += (pixels * 4).div_ceil(3) * 4;
    }
    if segmentation {
        encoded += (pixels * 4).div_ceil(3) * 4;
    }
    // Leave room for field names, dimensions and the correlated wire envelope.
    ensure!(
        encoded + 1024 <= crate::MAX_RESPONSE,
        "Requested sensor channels exceed the 64 MiB response limit"
    );
    Ok(())
}

fn desired_cameras(
    current: &HashMap<String, (usize, Camera)>,
    frame: &Frame,
) -> Result<HashMap<String, Camera>> {
    ensure!(frame.live_cameras.len() <= 8, "Too many live cameras");
    let mut cameras = if frame.live_cameras.is_empty() {
        current
            .iter()
            .map(|(id, (_, camera))| (id.clone(), camera.clone()))
            .collect()
    } else {
        HashMap::new()
    };
    for camera in &frame.live_cameras {
        validate_camera(camera)?;
        ensure!(
            cameras.insert(camera.id.clone(), camera.clone()).is_none(),
            "Duplicate live camera id"
        );
    }
    if let Some(camera) = &frame.camera_spec {
        ensure!(camera.id == frame.camera, "Mismatched camera spec");
        validate_camera(camera)?;
        cameras.insert(camera.id.clone(), camera.clone());
    }
    ensure!(cameras.len() <= 8, "Too many sensor cameras");
    let camera = cameras
        .get(&frame.camera)
        .context("Unknown sensor camera")?;
    ensure!(
        frame.width == camera.width && frame.height == camera.height,
        "Camera resolution differs from request"
    );
    Ok(cameras)
}

#[derive(Deserialize)]
struct Shape {
    kind: String,
    pose: Matrix,
    rgba: [f32; 4],
    size: Option<[f32; 3]>,
    radius: Option<f32>,
    length: Option<f32>,
    vertices: Option<Vec<[f32; 3]>>,
    triangles: Option<Vec<[u32; 3]>>,
    mesh_path: Option<PathBuf>,
    scale: Option<[f32; 3]>,
}
#[derive(Deserialize)]
struct Body {
    id: String,
    pose: Matrix,
    shapes: Vec<Shape>,
    segmentation_id: u32,
    casts_shadows: bool,
}
#[derive(Clone, Deserialize, PartialEq)]
struct Camera {
    id: String,
    width: u32,
    height: u32,
    vfov: f32,
    near: f32,
    far: f32,
}
#[derive(Deserialize)]
struct Recipe {
    shadow_resolution: u32,
    shadow_layers: u32,
    shadow_softness_pcf_texels: f32,
    first_cascade_m: f32,
    shadow_distance_m: f32,
    antialiasing: u32,
    directional_light: [f32; 3],
    #[serde(default)]
    projection_clip_space: Option<String>,
}

/// Calibrated sensor pose uses OpenGL axes (-Z forward, +Y up), while the
/// WebGPU rasterizer clips depth to [0,1]. Keep those two conventions separate.
/// The pinned upstream sensor uses an OpenGL [-1,1] projection; that legacy
/// path stays untouched for frozen v1 observations. This camera is v2 only.
struct CorrectedSensorCamera {
    pose: Pose3,
    projection: Mat4,
    near: f32,
    far: f32,
}
impl CorrectedSensorCamera {
    fn new(spec: &Camera, pose: Pose3) -> Self {
        Self { pose, projection: directx::perspective(spec.vfov.to_radians(),
            spec.width as f32 / spec.height as f32, spec.near, spec.far), near: spec.near, far: spec.far }
    }
}
impl Camera3d for CorrectedSensorCamera {
    fn handle_event(&mut self, _: &Canvas, _: &WindowEvent) {}
    fn eye(&self) -> Vec3 { self.pose.translation }
    fn view_transform(&self) -> Pose3 { self.pose.inverse() }
    fn transformation(&self) -> Mat4 { self.projection * self.pose.inverse().to_mat4() }
    fn inverse_transformation(&self) -> Mat4 { self.transformation().inverse() }
    fn clip_planes(&self) -> (f32, f32) { (self.near, self.far) }
    fn update(&mut self, _: &Canvas) {}
    fn view_transform_pair(&self, _: usize) -> (Pose3, Mat4) { (self.pose.inverse(), self.projection) }
}
#[derive(Deserialize)]
struct Init {
    width: u32,
    height: u32,
    backend: String,
    recipe: Recipe,
    bodies: Vec<Body>,
    cameras: Vec<Camera>,
}
#[derive(Deserialize)]
struct Style {
    ambient: f32,
    ambient_color: [f32; 3],
    background: [f32; 4],
}
#[derive(Deserialize)]
struct Frame {
    camera: String,
    poses: HashMap<String, Matrix>,
    colors: HashMap<String, [f32; 4]>,
    camera_pose: Matrix,
    style: Style,
    width: u32,
    height: u32,
    depth: bool,
    segmentation: bool,
    #[serde(default)]
    live_cameras: Vec<Camera>,
    camera_spec: Option<Camera>,
    grid: Option<nexus_editor_grid::GridStyle>,
}
pub struct Sensors {
    state: NexusState,
    viewer: NexusViewer,
    bodies: HashMap<String, RigidBodyHandle>,
    cameras: HashMap<String, (usize, Camera)>,
    binary_response: Option<Vec<u8>>,
    grid_node:Option<kiss3d::scene::SceneNode3d>,
    grid_style:Rc<RefCell<nexus_editor_grid::GridStyle>>,
    recipe: Recipe,
    corrected_surface: Option<OffscreenSurface>,
}
fn shape(spec: &Shape) -> Result<SharedShape> {
    color(&spec.rgba)?;
    Ok(match spec.kind.as_str() {
        "box" => {
            let s = spec.size.context("Missing box size")?;
            ensure!(
                s.iter().all(|v| v.is_finite() && *v > 0.),
                "Invalid box size"
            );
            SharedShape::cuboid(s[0] / 2., s[1] / 2., s[2] / 2.)
        }
        "sphere" => {
            let r = spec.radius.context("Missing sphere radius")?;
            ensure!(r.is_finite() && r > 0., "Invalid sphere radius");
            SharedShape::ball(r)
        }
        "cylinder" => {
            let l = spec.length.context("Missing cylinder length")?;
            let r = spec.radius.context("Missing cylinder radius")?;
            ensure!(
                l.is_finite() && l > 0. && r.is_finite() && r > 0.,
                "Invalid cylinder size"
            );
            SharedShape::cylinder(l / 2., r)
        }
        "mesh" => {
            let (vertices, triangles) = if let Some(path) = &spec.mesh_path {
                let file = File::open(path).context("Sensor STL asset missing")?;
                ensure!(
                    file.metadata()?.len() <= 256 * 1024 * 1024,
                    "STL exceeds asset size limit"
                );
                let mesh = stl_io::read_stl(&mut BufReader::new(file))?;
                let scale = spec.scale.unwrap_or([1.; 3]);
                ensure!(
                    scale.iter().all(|v| v.is_finite() && *v != 0.),
                    "Invalid mesh scale"
                );
                // Preserve the original sensor adapter's independent triangle
                // vertices; deduplication would change generated mesh normals.
                let vertices = mesh
                    .faces
                    .iter()
                    .flat_map(|f| {
                        f.vertices.iter().map(|i| {
                            let v = mesh.vertices[*i];
                            [
                                (v[0] as f64 * scale[0] as f64) as f32,
                                (v[1] as f64 * scale[1] as f64) as f32,
                                (v[2] as f64 * scale[2] as f64) as f32,
                            ]
                        })
                    })
                    .collect::<Vec<_>>();
                let triangles = (0..mesh.faces.len() as u32)
                    .map(|i| [i * 3, i * 3 + 1, i * 3 + 2])
                    .collect::<Vec<_>>();
                (vertices, triangles)
            } else {
                (
                    spec.vertices.clone().context("Missing mesh vertices")?,
                    spec.triangles.clone().context("Missing mesh triangles")?,
                )
            };
            ensure!(
                !vertices.is_empty()
                    && !triangles.is_empty()
                    && vertices.iter().flatten().all(|v| v.is_finite())
                    && triangles
                        .iter()
                        .flatten()
                        .all(|i| (*i as usize) < vertices.len()),
                "Invalid mesh data"
            );
            SharedShape::trimesh(vertices.into_iter().map(Vec3::from).collect(), triangles)?
        }
        other => bail!("Unsupported sensor shape {other}"),
    })
}
impl Sensors {
    pub fn new(value: Value, runtime_started: &mut bool) -> Result<Self> {
        let init: Init = serde_json::from_value(value)?;
        size(init.width, init.height)?;
        ensure!(
            init.bodies.len() <= 4096 && init.cameras.len() <= 8,
            "Sensor scene exceeds allocation limit"
        );
        let backend = match init.backend.as_str() {
            "webgpu" => BackendType::Gpu,
            #[cfg(all(feature = "metal", target_os = "macos"))]
            "metal" => BackendType::Metal,
            _ => bail!("Unsupported sensor backend"),
        };
        let r = init.recipe;
        ensure!(matches!(r.projection_clip_space.as_deref(),None|Some("legacy-opengl")|Some("webgpu-zero-to-one-v2")),
                "Unsupported sensor projection clip space");
        ensure!(
            [1, 2, 4, 8].contains(&r.antialiasing)
                && r.shadow_resolution <= 8192
                && r.shadow_resolution > 0
                && (1..=4).contains(&r.shadow_layers),
            "Invalid sensor settings"
        );
        ensure!(
            [
                r.shadow_softness_pcf_texels,
                r.first_cascade_m,
                r.shadow_distance_m
            ]
            .iter()
            .chain(&r.directional_light)
            .all(|v| v.is_finite()),
            "Nonfinite sensor settings"
        );
        let mut camera_ids = HashSet::new();
        for camera in &init.cameras {
            validate_camera(camera)?;
            ensure!(camera_ids.insert(&camera.id), "Duplicate sensor camera id");
        }
        let mut body_ids = HashSet::new();
        let mut prepared = Vec::new();
        for body in init.bodies {
            ensure!(
                !body.id.is_empty() && body_ids.insert(body.id.clone()),
                "Duplicate or empty sensor body id"
            );
            let body_pose = pose(body.pose)?;
            let shapes = body
                .shapes
                .into_iter()
                .map(|spec| Ok((shape(&spec)?, pose(spec.pose)?, spec.rgba)))
                .collect::<Result<Vec<_>>>()?;
            prepared.push((
                body.id,
                body_pose,
                shapes,
                body.segmentation_id,
                body.casts_shadows,
            ));
        }
        *runtime_started = true;
        let mut viewer = pollster::block_on(NexusViewer::new_headless_with_size(
            Vec::new(),
            init.width,
            init.height,
        ))
        .with_backend(backend);
        viewer.set_up_axis(Vec3::Z);
        viewer.set_sensor_rendering(true);
        viewer.set_sensor_shadow_resolution(r.shadow_resolution, r.shadow_layers);
        viewer.set_sensor_shadow_softness(r.shadow_softness_pcf_texels);
        viewer.set_sensor_shadow_range(r.first_cascade_m, r.shadow_distance_m);
        viewer.set_sensor_antialiasing(r.antialiasing);
        viewer.init_backend();
        let mut state = NexusState::default();
        let mut bodies = HashMap::new();
        for (id, body_pose, shapes, segmentation_id, casts_shadows) in prepared {
            let handle = state.insert_rigid_body(
                RigidBodyBuilder::fixed().pose(body_pose).build(),
                ColliderBuilder::ball(0.0001).build(),
                RbdCoupling::None,
            );
            for (mesh, pose, rgba) in shapes {
                viewer.insert_visual_mesh(0, handle, &mesh, pose, rgba, None, None, None, None);
            }
            viewer.set_body_segmentation_id(0, handle, segmentation_id);
            viewer.set_body_casts_shadows(0, handle, casts_shadows);
            bodies.insert(id, handle);
        }
        viewer.add_directional_light(Vec3::from(r.directional_light));
        pollster::block_on(state.finalize(viewer.backend()))?;
        let mut value = Self {
            state,
            viewer,
            bodies,
            cameras: HashMap::new(),
            binary_response: None,
            grid_node:None,
            grid_style:Rc::new(RefCell::new(nexus_editor_grid::GridStyle::default())),
            recipe:r,
            corrected_surface:None,
        };
        for camera in init.cameras {
            value.camera(camera)?;
        }
        let material=nexus_editor_grid::GridMaterial::new(value.grid_style.clone());
        let mut grid=value.viewer.scene3d_mut().add_quad(12.,12.,1,1);
        grid.set_material(Rc::new(RefCell::new(Box::new(material))));
        grid.set_visible(false);grid.set_casts_shadows(false);
        value.grid_node=Some(grid);
        Ok(value)
    }
    fn camera(&mut self, camera: Camera) -> Result<usize> {
        validate_camera(&camera)?;
        if let Some((id, existing)) = self.cameras.get(&camera.id) {
            if existing == &camera {
                return Ok(*id);
            }
            self.viewer.remove_sensor_camera(*id);
        }
        ensure!(
            self.cameras.contains_key(&camera.id) || self.cameras.len() < 8,
            "Too many sensor cameras"
        );
        let id = pollster::block_on(self.viewer.add_sensor_camera(
            camera.width,
            camera.height,
            camera.vfov.to_radians(),
            camera.near,
            camera.far,
        ));
        self.cameras.insert(camera.id.clone(), (id, camera));
        Ok(id)
    }
    pub fn describe(&self) -> Value {
        // Diagnostic metadata only: never added to the frozen observation or
        // camera sampling contract. Query an existing Context, never create it.
        let diagnostics = if kiss3d::context::Context::is_initialized() {
            let context = kiss3d::context::Context::get();
            let adapter = context.adapter.get_info();
            Some(json!({
                "requested_backends":format!("{:?}",wgpu::Backends::from_env().unwrap_or(wgpu::Backends::all())),
                "backend_env":std::env::var("WGPU_BACKEND").ok(),
                "actual_backend":format!("{:?}",adapter.backend),
                "adapter_name":adapter.name,"vendor":adapter.vendor,"device":adapter.device,
                "device_type":format!("{:?}",adapter.device_type),
                "driver":adapter.driver,"driver_info":adapter.driver_info,
                "device_features":format!("{:?}",context.device.features()),
                "adapter_supported_features":format!("{:?}",context.adapter.features())
            }))
        } else { None };
        if std::env::var_os("DOROBOT_ROBOTICS_NATIVE_TRACE_ROOT").is_some() {
            eprintln!("DOROBOT_SENSOR_DIAGNOSTICS pid={} {}",std::process::id(),json!(diagnostics));
        }
        json!({"renderer":"nexus-native-sensors","version":"0.7.0","implementation":"rust-native","bodies":self.bodies.len(),"cameras":self.cameras.len(),"capabilities":{"binary_channels_v1":true,"analytic_overview_grid_v1":true,"webgpu_projection_v2":true},"diagnostics":diagnostics})
    }
    pub fn take_binary_response(&mut self) -> Option<Vec<u8>> { self.binary_response.take() }
    pub fn dispatch(&mut self, op: &str, args: Value, runtime_started: &mut bool) -> Result<Value> {
        self.binary_response = None;
        ensure!(matches!(op,"sensor_render"|"sensor_render_binary"), "Unknown sensor operation");
        let f: Frame = serde_json::from_value(args)?;
        frame_budget(f.width, f.height, f.depth, f.segmentation)?;
        let desired = desired_cameras(&self.cameras, &f)?;
        let camera_pose = pose(f.camera_pose)?;
        if let Some(grid)=&f.grid {
            ensure!(grid.distance.is_finite() && (0.15..=50.).contains(&grid.distance),"Invalid grid view distance");
            for rgba in [grid.grid_major,grid.grid_minor,grid.axis_x,grid.axis_y] {color(&rgba)?;}
        }
        color(&f.style.ambient_color)?;
        color(&f.style.background)?;
        ensure!(
            f.style.ambient.is_finite() && (0. ..=4.).contains(&f.style.ambient),
            "Invalid ambient light"
        );
        let poses = f
            .poses
            .into_iter()
            .map(|(id, p)| {
                Ok((
                    self.bodies
                        .get(&id)
                        .copied()
                        .context("Unknown sensor body")?,
                    pose(p)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let colors = f
            .colors
            .into_iter()
            .map(|(id, c)| {
                color(&c)?;
                Ok((
                    self.bodies
                        .get(&id)
                        .copied()
                        .context("Unknown colored body")?,
                    c,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        *runtime_started = true;
        if !f.live_cameras.is_empty() {
            let remove: Vec<_> = self
                .cameras
                .keys()
                .filter(|id| !desired.contains_key(*id))
                .cloned()
                .collect();
            for id in remove {
                if let Some((camera, _)) = self.cameras.remove(&id) {
                    self.viewer.remove_sensor_camera(camera);
                }
            }
            for camera in f.live_cameras {
                self.camera(camera)?;
            }
        }
        if let Some(camera) = f.camera_spec {
            self.camera(camera)?;
        }
        let (id, camera) = self
            .cameras
            .get(&f.camera)
            .context("Unknown sensor camera")?;
        let id = *id;
        let camera = camera.clone();
        ensure!(
            f.width == camera.width && f.height == camera.height,
            "Camera resolution differs from request"
        );
        let changed = !poses.is_empty();
        for (handle, p) in poses {
            self.state
                .set_rigid_body_pose(self.viewer.backend(), 0, handle, p)?;
        }
        for (handle, c) in colors {
            self.viewer.set_body_color(0, handle, c);
        }
        if changed {
            pollster::block_on(self.viewer.sync(&mut self.state, None))?;
        }
        self.viewer.set_sensor_camera_pose(id, camera_pose);
        let sensor = self
            .viewer
            .sensor_camera_mut(id)
            .context("Sensor unavailable")?;
        sensor.set_ambient(f.style.ambient);
        sensor.set_ambient_color(f.style.ambient_color);
        sensor.set_background_color(f.style.background);
        if let Some(style)=&f.grid {
            *self.grid_style.borrow_mut()=style.clone();
            if style.enabled {if let Some(grid)=&mut self.grid_node {
                grid.set_color(kiss3d::color::Color::new(1.,1.,1.,0.999));
                grid.set_alpha_mode(kiss3d::scene::AlphaMode::Blend);grid.set_visible(true);
            }}
        }
        let render_started=std::time::Instant::now();
        let corrected=self.recipe.projection_clip_space.as_deref()==Some("webgpu-zero-to-one-v2");
        let mut corrected_camera=CorrectedSensorCamera::new(&camera,camera_pose);
        if corrected {
            if self.corrected_surface.is_none() {
                let mut surface=pollster::block_on(OffscreenSurface::new(f.width,f.height));
                surface.set_samples(NumSamples::from_u32(self.recipe.antialiasing).unwrap_or(NumSamples::One));
                surface.set_shadow_atlas_layers(self.recipe.shadow_layers);
                surface.set_shadow_resolution(self.recipe.shadow_resolution);
                surface.set_shadow_softness(self.recipe.shadow_softness_pcf_texels);
                surface.set_first_cascade_far_bound(self.recipe.first_cascade_m);
                surface.set_shadow_distance(self.recipe.shadow_distance_m);
                self.corrected_surface=Some(surface);
            }
            let surface=self.corrected_surface.as_mut().unwrap();
            if surface.size().x!=f.width || surface.size().y!=f.height {surface.resize(f.width,f.height);}
            surface.set_ambient(f.style.ambient);
            surface.window_mut().set_ambient_color(kiss3d::color::Color::new(f.style.ambient_color[0],f.style.ambient_color[1],f.style.ambient_color[2],1.));
            surface.set_background_color(kiss3d::color::Color::new(f.style.background[0],f.style.background[1],f.style.background[2],f.style.background[3]));
        }
        let rendered=if corrected {
            let surface=self.corrected_surface.as_mut().unwrap();
            pollster::block_on(surface.render_3d(self.viewer.scene3d_mut(),&mut corrected_camera));
            Some(surface.snap_image().into_raw())
        } else {pollster::block_on(self.viewer.render_sensor_rgb(id))};
        // Auxiliary depth/segmentation and subsequent calibrated cameras never
        // include the editor overlay or pay its transparent-pass cost.
        if let Some(grid)=&mut self.grid_node {
            grid.set_visible(false);grid.set_color(kiss3d::color::Color::new(1.,1.,1.,1.));
            grid.set_alpha_mode(kiss3d::scene::AlphaMode::Opaque);
        }
        let rgb=rendered.context("RGB readback failed")?;
        let rgb_render_readback_ms=render_started.elapsed().as_secs_f64()*1000.;
        let depth = if f.depth {
            Some(
                if corrected {self.corrected_surface.as_mut().unwrap().snap_depth_raw(self.viewer.scene3d_mut(),&mut corrected_camera)}
                else {self.viewer.render_sensor_depth(id).context("Depth readback failed")?},
            )
        } else {
            None
        };
        let labels = if f.segmentation {
            Some(
                if corrected {self.corrected_surface.as_mut().unwrap().snap_segmentation(self.viewer.scene3d_mut(),&mut corrected_camera)}
                else {self.viewer.render_sensor_segmentation(id).context("Segmentation readback failed")?},
            )
        } else {
            None
        };
        ensure!(
            rgb.len() == f.width as usize * f.height as usize * 3,
            "Invalid RGB readback size"
        );
        if let Some(v) = &depth {
            ensure!(
                v.len() == f.width as usize * f.height as usize
                    && v.iter().all(|x| x.is_finite() && *x >= 0.),
                "Invalid depth readback"
            );
        }
        if let Some(v) = &labels {
            ensure!(
                v.len() == f.width as usize * f.height as usize,
                "Invalid segmentation readback size"
            );
        }
        let encode_started=std::time::Instant::now();
        if op=="sensor_render_binary" {
            let lengths=[rgb.len(),depth.as_ref().map_or(0,|v|v.len()*4),labels.as_ref().map_or(0,|v|v.len()*4)];
            ensure!(lengths.iter().sum::<usize>()<=crate::MAX_RESPONSE,"Binary channels exceed response budget");
            let mut bytes=rgb;
            bytes.reserve(lengths[1]+lengths[2]);
            if let Some(values)=depth { for value in values {bytes.extend_from_slice(&value.to_le_bytes());} }
            if let Some(values)=labels { for value in values {bytes.extend_from_slice(&value.to_le_bytes());} }
            self.binary_response=Some(bytes);
            return Ok(json!({"width":f.width,"height":f.height,"binary_channels":{"schema":"dorobot.sensor-channels.v1","rgb":lengths[0],"depth":lengths[1],"segmentation":lengths[2]},"timing":{"rgb_render_readback_ms":rgb_render_readback_ms,"channel_pack_ms":encode_started.elapsed().as_secs_f64()*1000.}}));
        }
        let mut result =
            json!({"width":f.width,"height":f.height,"rgb_base64":STANDARD.encode(rgb),
            "depth_base64":depth.map(|v|STANDARD.encode(v.iter().flat_map(|x|x.to_le_bytes()).collect::<Vec<_>>())),
            "segmentation_base64":labels.map(|v|STANDARD.encode(v.iter().flat_map(|x|x.to_le_bytes()).collect::<Vec<_>>()))});
        result["timing"]=json!({"rgb_render_readback_ms":rgb_render_readback_ms,"channel_pack_ms":encode_started.elapsed().as_secs_f64()*1000.});
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(id: &str) -> Camera {
        Camera {
            id: id.into(),
            width: 640,
            height: 480,
            vfov: 45.,
            near: 0.01,
            far: 100.,
        }
    }

    fn frame() -> Frame {
        Frame {
            camera: "first".into(),
            poses: HashMap::new(),
            colors: HashMap::new(),
            camera_pose: [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [0., 0., 0., 1.],
            ],
            style: Style {
                ambient: 1.,
                ambient_color: [1.; 3],
                background: [0.; 4],
            },
            width: 640,
            height: 480,
            depth: true,
            segmentation: true,
            live_cameras: Vec::new(),
            camera_spec: None,
            grid: None,
        }
    }

    #[test]
    fn channel_budget_rejects_large_rgbd_before_rendering() {
        assert!(frame_budget(1920, 1080, true, true).is_ok());
        assert!(frame_budget(4096, 2048, false, false).is_ok());
        assert!(frame_budget(4096, 2048, true, true).is_err());
    }

    #[test]
    fn bad_camera_update_preserves_the_live_camera_map() {
        let original = camera("first");
        let current = HashMap::from([("first".into(), (7, original.clone()))]);
        let mut request = frame();
        let mut invalid = camera("second");
        invalid.near = -1.;
        request.live_cameras = vec![camera("first"), invalid];
        assert!(desired_cameras(&current, &request).is_err());
        assert_eq!(current.len(), 1);
        assert!(current["first"].1 == original);
        request.live_cameras = vec![camera("first"), camera("first")];
        assert!(desired_cameras(&current, &request).is_err());
        request.live_cameras = vec![camera("first")];
        request.width = 641;
        assert!(desired_cameras(&current, &request).is_err());
    }

    #[test]
    fn corrected_sensor_preserves_physical_clip_planes_for_all_camera_roles() {
        for (name,near,far) in [("head",0.1,10.),("left_wrist",0.07,0.5),("right_wrist",0.07,0.5)] {
            let mut spec=camera(name);spec.near=near;spec.far=far;
            let sensor=CorrectedSensorCamera::new(&spec,Pose3::IDENTITY);
            let ndc=|distance:f32| {let point=sensor.projection*glamx::Vec4::new(0.,0.,-distance,1.);point.z/point.w};
            assert!(ndc(near).abs()<1e-6,"{name} near");
            assert!((ndc(far)-1.).abs()<1e-6,"{name} far");
            assert!(ndc(near*0.99)<0. && ndc(near*1.01)>0.);
            assert!(ndc(far*1.01)>1.);
            let historical_cutoff=2.*near*far/(near+far);
            assert!(ndc((near+historical_cutoff)*0.5)>0.,"{name} formerly overclipped range");
            assert_eq!(sensor.clip_planes(),(near,far));
        }
    }
}
