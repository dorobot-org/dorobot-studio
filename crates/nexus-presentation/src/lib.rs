//! Physics-free presentation using the kiss3d release pinned by Nexus.
//!
//! kiss3d 0.47's device/TLS teardown can crash on Windows. Like the official
//! Nexus Python viewer, keep GPU resources alive until the owning worker exits.
//! Exactly ONE renderer may ever be constructed in a process; close is terminal.
//! The existing scene-worker boundary reclaims resources on scene replacement.
use glamx::glam::camera::rh::proj::opengl;
use glamx::Mat4;
use kiss3d::post_processing::{Fxaa, Tonemap};
use kiss3d::prelude::*;
use kiss3d::scene::AlphaMode;
use pyo3::exceptions::{PyKeyError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};
use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{Hash, Hasher},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Weak,
    },
};
mod lighting;
#[cfg(all(windows, feature = "gpu-display"))]
mod gpu_display;
#[cfg(all(target_os = "macos", feature = "gpu-display"))]
#[path = "metal_display.rs"]
mod gpu_display;
#[cfg(all(any(windows, target_os = "macos"), feature = "gpu-display"))]
mod display_blit;
use lighting::{LightingProfile, SHADOW_ATLAS_LAYERS};

static RENDERER_CREATED: AtomicBool = AtomicBool::new(false);
struct StartupTimer(Option<std::time::Instant>);
impl StartupTimer {
    fn new(first: bool) -> Self {
        Self((first && std::env::var("G1_TRACE_DISPLAY_STARTUP").as_deref() == Ok("1")).then(std::time::Instant::now))
    }
    fn mark(&mut self, label: &'static str) {
        if let Some(start) = &mut self.0 {
            let now = std::time::Instant::now();
            eprintln!("G1_DISPLAY_PHASE {{\"pid\":{},\"phase\":\"{}\",\"elapsed_ms\":{:.4}}}",
                      std::process::id(), label, (now-*start).as_secs_f64()*1000.0);
            *start = now;
        }
    }
}


struct FixedCamera {
    view: Pose3,
    projection: Mat4,
    transform: Mat4,
    inverse: Mat4,
    eye: Vec3,
    near: f32,
    far: f32,
}
impl FixedCamera {
    fn new(
        w: u32,
        h: u32,
        eye: Vec3,
        target: Vec3,
        up: Vec3,
        vfov: f32,
        near: f32,
        far: f32,
    ) -> Self {
        let view = Pose3::look_at_rh(eye, target, up);
        let projection = opengl::perspective(vfov, w as f32 / h as f32, near, far);
        let transform = projection * view.to_mat4();
        Self {
            view,
            projection,
            transform,
            inverse: transform.inverse(),
            eye,
            near,
            far,
        }
    }
}
impl Camera3d for FixedCamera {
    fn handle_event(&mut self, _: &Canvas, _: &WindowEvent) {}
    fn eye(&self) -> Vec3 {
        self.eye
    }
    fn view_transform(&self) -> Pose3 {
        self.view
    }
    fn transformation(&self) -> Mat4 {
        self.transform
    }
    fn inverse_transformation(&self) -> Mat4 {
        self.inverse
    }
    fn clip_planes(&self) -> (f32, f32) {
        (self.near, self.far)
    }
    fn update(&mut self, _: &Canvas) {}
    fn view_transform_pair(&self, _: usize) -> (Pose3, Mat4) {
        (self.view, self.projection)
    }
}
struct Core {
    scene: SceneNode3d,
    nodes: HashMap<String, SceneNode3d>,
    surface: OffscreenSurface,
    fxaa: Fxaa,
    environment_probe: Option<usize>,
    textures: HashMap<String, Weak<Texture>>,
    scene_generation: u64,
    warmed_generation: u64,
    warmup_count: u64,
    render_pass_count: u64,
    lighting_profiles: [LightingProfile; 2],
    light_nodes: Vec<SceneNode3d>,
    active_lighting: Option<bool>,
    ssao_enabled: bool,
    ssao_radius_m: f32,
    grid_node:SceneNode3d,
    grid_style:Rc<RefCell<nexus_editor_grid::GridStyle>>,
    // Retain the queue as well as the window's device. Otherwise the queue's TLS
    // destructor can still run after wgpu's SnatchLock trace TLS was destroyed.
    _context: Context,
    #[cfg(all(any(windows, target_os = "macos"), feature = "gpu-display"))]
    display_output: Option<gpu_display::Output>,
}

#[pyclass(unsendable)]
pub struct PresentationRenderer {
    core: Option<Core>,
    width: u32,
    height: u32,
}

fn dimensions(w: u32, h: u32) -> PyResult<()> {
    if w == 0 || h == 0 || w > 3840 || h > 2160 {
        return Err(PyValueError::new_err(
            "Dimensions must be within 1..3840 by 1..2160",
        ));
    }
    Ok(())
}
fn finite(values: &[f32], name: &str) -> PyResult<()> {
    if values.iter().any(|v| !v.is_finite()) {
        Err(PyValueError::new_err(format!(
            "{name} must contain finite numbers"
        )))
    } else {
        Ok(())
    }
}
fn load_image(path: &str) -> PyResult<image::DynamicImage> {
    let image = image::open(path)
        .map_err(|e| PyValueError::new_err(format!("Cannot decode {path}: {e}")))?;
    if image.width() > 8192 || image.height() > 8192 {
        return Err(PyValueError::new_err(
            "Textures must not exceed 8192 pixels per axis",
        ));
    }
    Ok(image)
}
fn cached_texture(
    core: &mut Core,
    image: image::DynamicImage,
    key: String,
    srgb: bool,
) -> std::sync::Arc<Texture> {
    if let Some(texture) = core.textures.get(&key).and_then(Weak::upgrade) {
        return texture;
    }
    // A node owns its textures. The cache holds only weak references, so removed
    // modules release their GPU images and a reused mesh key cannot show old data.
    core.textures
        .retain(|_, texture| texture.strong_count() > 0);
    let rgba = image.to_rgba8();
    let format = if srgb {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    let texture = Texture::new(
        rgba.width(),
        rgba.height(),
        rgba.as_raw(),
        format,
        wgpu::AddressMode::Repeat,
        wgpu::FilterMode::Linear,
        true,
        8,
    );
    core.textures
        .insert(key, std::sync::Arc::downgrade(&texture));
    texture
}
impl PresentationRenderer {
    fn active(&mut self) -> PyResult<&mut Core> {
        self.core.as_mut().ok_or_else(|| {
            PyRuntimeError::new_err("Renderer is closed; create a new owning worker process")
        })
    }
    fn make(w: u32, h: u32, hdr_path: Option<&str>) -> PyResult<Self> {
        dimensions(w, h)?;
        let mut timing = StartupTimer::new(true);
        let environment_image = hdr_path.map(load_image).transpose()?;
        timing.mark("hdr_decode");
        if RENDERER_CREATED.swap(true, Ordering::AcqRel) {
            return Err(PyRuntimeError::new_err("Only one PresentationRenderer is allowed per process; scene replacement requires a new worker"));
        }
        let mut surface = pollster::block_on(OffscreenSurface::new(w, h));
        timing.mark("offscreen_surface");
        surface.set_samples(NumSamples::Four);
        surface.set_tonemap(Tonemap::AgX);
        surface.set_exposure(1.);
        surface.set_shadow_resolution(2048);
        surface.set_shadow_atlas_layers(SHADOW_ATLAS_LAYERS as u32);
        // The optimized 5x5 PCF weights assume the original adjacent bilinear
        // footprints. Dilating offsets without rederiving weights creates phase
        // discontinuities and patterned shadow edges on smooth receivers.
        surface.set_shadow_softness(1.0);
        surface.set_first_cascade_far_bound(4.);
        surface.set_shadow_distance(32.);
        let window = surface.window_mut();
        window.set_ssao_enabled(true);
        let ao = window.ssao_settings_mut();
        ao.radius = lighting::DEFAULT_SSAO_RADIUS_M;
        ao.bias = 0.008;
        ao.intensity = 1.;
        ao.power = 1.25;
        // A baked HDR supplies image-based lighting without drawing the
        // photographic studio softboxes behind the actual application scene.
        // The influence box encloses our entire room; the small boundary fade
        // stays outside its navigable workspace. No runtime capture is queued.
        timing.mark("surface_configuration");
        let environment_probe = environment_image.as_ref().map(|image| {
            let id = window
                .add_reflection_probe(ReflectionProbe {
                    center: Vec3::ZERO,
                    half_extents: Vec3::splat(100.0),
                    falloff: 0.1,
                    intensity: 0.65,
                    rotation: 0.4,
                })
                .expect("The first environment probe always fits the eight-slot atlas");
            window.set_reflection_probe_image(id, image);
            id
        });
        timing.mark("reflection_probe");
        window.clear_skybox();
        let mut scene = SceneNode3d::empty();
        let grid_style=Rc::new(RefCell::new(nexus_editor_grid::GridStyle::default()));
        let mut grid_node=scene.add_quad(12.,12.,1,1);
        grid_node.set_material(Rc::new(RefCell::new(Box::new(nexus_editor_grid::GridMaterial::new(grid_style.clone())))));
        grid_node.set_rotation(glamx::Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2));
        grid_node.set_visible(false);grid_node.set_casts_shadows(false);
        // The adapter supplies a Y-up presentation world (including its camera).
        let light_nodes = vec![
            scene.add_light(Light::directional(Vec3::new(-0.6, -1., -0.4)).with_intensity(2.))
        ];
        let mut fxaa = Fxaa::new();
        fxaa.set_thresholds(0.125, 0.0312);
        Ok(Self {
            core: Some(Core {
                scene,
                nodes: HashMap::new(),
                surface,
                fxaa,
                environment_probe,
                textures: HashMap::new(),
                scene_generation: 1,
                warmed_generation: 0,
                warmup_count: 0,
                render_pass_count: 0,
                lighting_profiles: [
                    LightingProfile::fallback(false),
                    LightingProfile::fallback(true),
                ],
                light_nodes,
                active_lighting: None,
                ssao_enabled: true,
                ssao_radius_m: lighting::DEFAULT_SSAO_RADIUS_M,
                grid_node,grid_style,
                _context: Context::get(),
                #[cfg(all(any(windows, target_os = "macos"), feature = "gpu-display"))]
                display_output: None,
            }),
            width: w,
            height: h,
        })
    }
    pub fn headless_cube(w: u32, h: u32) -> Self {
        let mut result = Self::make(w, h, None).expect("headless renderer");
        result
            .core
            .as_mut()
            .unwrap()
            .scene
            .add_cube(1., 1., 1.)
            .set_color(Color::new(0.22, 0.45, 0.7, 1.))
            .set_roughness(0.4)
            .set_metallic(0.15);
        result
    }
    pub fn render_bytes(&mut self) -> Vec<u8> {
        let mut camera = FixedCamera::new(
            self.width,
            self.height,
            Vec3::new(2., 1.6, 2.5),
            Vec3::ZERO,
            Vec3::Y,
            0.7,
            0.01,
            100.,
        );
        let core = self.core.as_mut().unwrap();
        pollster::block_on(core.surface.render_3d(&mut core.scene, &mut camera));
        core.surface.snap_image().into_raw()
    }
}
impl Drop for PresentationRenderer {
    fn drop(&mut self) {
        self.close();
    }
}

#[pymethods]
impl PresentationRenderer {
    #[new]
    #[pyo3(signature=(width,height,environment_hdr_path=None))]
    fn new(width: u32, height: u32, environment_hdr_path: Option<&str>) -> PyResult<Self> {
        Self::make(width, height, environment_hdr_path)
    }

    #[pyo3(signature=(key,vertices,triangles,uvs=None,normals=None,rgba=None,texture_path=None,texture_bytes=None,
        metallic=0.0,roughness=0.5,reflectance=0.5,normal_path=None,roughness_path=None,emissive=None,segmentation_id=1,casts_shadows=true,normal_strength=1.0,roughness_scale=1.0))]
    #[allow(clippy::too_many_arguments)]
    fn add_mesh(
        &mut self,
        key: String,
        vertices: Vec<[f32; 3]>,
        triangles: Vec<[u32; 3]>,
        uvs: Option<Vec<[f32; 2]>>,
        normals: Option<Vec<[f32; 3]>>,
        rgba: Option<[f32; 4]>,
        texture_path: Option<&str>,
        texture_bytes: Option<Vec<u8>>,
        metallic: f32,
        roughness: f32,
        reflectance: f32,
        normal_path: Option<&str>,
        roughness_path: Option<&str>,
        emissive: Option<[f32; 3]>,
        segmentation_id: u32,
        casts_shadows: bool,
        normal_strength: f32,
        roughness_scale: f32,
    ) -> PyResult<()> {
        if vertices.is_empty()
            || vertices.len() > 2_000_000
            || triangles.is_empty()
            || triangles.len() > 4_000_000
        {
            return Err(PyValueError::new_err(
                "Mesh must contain finite, bounded vertex and triangle arrays",
            ));
        }
        for vertex in &vertices {
            finite(vertex, "vertices")?;
        }
        if triangles
            .iter()
            .flatten()
            .any(|i| *i as usize >= vertices.len())
        {
            return Err(PyValueError::new_err("Triangle index is out of bounds"));
        }
        if uvs.as_ref().is_some_and(|v| v.len() != vertices.len())
            || normals.as_ref().is_some_and(|v| v.len() != vertices.len())
        {
            return Err(PyValueError::new_err(
                "UVs and normals must have one entry per vertex",
            ));
        }
        if let Some(v) = &uvs {
            for uv in v {
                finite(uv, "uvs")?;
            }
        }
        if let Some(v) = &normals {
            for n in v {
                finite(n, "normals")?;
            }
        }
        let rgba = rgba.unwrap_or([1.; 4]);
        let emissive = emissive.unwrap_or([0.; 3]);
        finite(&rgba, "rgba")?;
        finite(&emissive, "emissive")?;
        finite(
            &[
                metallic,
                roughness,
                reflectance,
                normal_strength,
                roughness_scale,
            ],
            "material",
        )?;
        if [metallic, roughness, reflectance]
            .iter()
            .any(|v| !(0.0..=1.0).contains(v))
        {
            return Err(PyValueError::new_err("Material factors must be in [0,1]"));
        }
        if !(0.0..=2.0).contains(&normal_strength) {
            return Err(PyValueError::new_err("Normal strength must be in [0,2]"));
        }
        if !(0.1..=2.0).contains(&roughness_scale) {
            return Err(PyValueError::new_err("Roughness scale must be in [0.1,2]"));
        }
        if texture_path.is_some() && texture_bytes.is_some() {
            return Err(PyValueError::new_err(
                "Supply texture_path or texture_bytes, not both",
            ));
        }
        if self.active()?.nodes.contains_key(&key) {
            return Err(PyValueError::new_err("Mesh key already exists"));
        }
        // Decode before adding a node: errors cannot leave a partial mesh.
        let albedo_key = if let Some(path) = texture_path {
            format!("albedo:{path}")
        } else {
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            texture_bytes.hash(&mut hash);
            format!("albedo-bytes:{:x}", hash.finish())
        };
        let albedo = if let Some(path) = texture_path {
            Some(load_image(path)?)
        } else if let Some(bytes) = texture_bytes {
            Some(
                image::load_from_memory(&bytes)
                    .map_err(|e| PyValueError::new_err(e.to_string()))?,
            )
        } else {
            None
        };
        let normal = if normal_strength > 0.0 {
            normal_path.map(load_image).transpose()?
        } else {
            None
        };
        let roughness_map = roughness_path.map(load_image).transpose()?;
        let mesh = GpuMesh3d::new(
            vertices.into_iter().map(Vec3::from_array).collect(),
            triangles,
            normals.map(|v| v.into_iter().map(Vec3::from_array).collect()),
            uvs.map(|v| v.into_iter().map(Vec2::from_array).collect()),
            false,
        );
        let core = self.active()?;
        let mut node = core.scene.add_mesh(Rc::new(RefCell::new(mesh)), Vec3::ONE);
        node.enable_backface_culling(false);
        node.set_casts_shadows(casts_shadows);
        node.set_color(Color::new(rgba[0], rgba[1], rgba[2], rgba[3]))
            .set_metallic(metallic)
            .set_roughness((roughness * roughness_scale).clamp(0.04, 1.0))
            .set_reflectance(reflectance)
            .set_emissive(Color::new(emissive[0], emissive[1], emissive[2], 1.));
        node.apply_to_object_mut(&mut |o| o.set_segmentation_id(segmentation_id));
        if let Some(image) = albedo {
            node.set_texture(cached_texture(core, image, albedo_key, true));
        }
        if let Some(image) = normal {
            // TBN normal strength is a linear-data operation, not a color grade.
            // Keep strength=1 bytes untouched; 0 omits the normal-map binding.
            // For other values scale tangent XY then renormalize before upload.
            // The shader's own GL green-channel convention is left unchanged.
            let image = if normal_strength == 1.0 {
                image
            } else {
                let mut pixels = image.to_rgba8();
                for pixel in pixels.pixels_mut() {
                    let normal = Vec3::new(
                        (pixel[0] as f32 / 127.5 - 1.0) * normal_strength,
                        (pixel[1] as f32 / 127.5 - 1.0) * normal_strength,
                        pixel[2] as f32 / 127.5 - 1.0,
                    )
                    .normalize_or(Vec3::Z);
                    for (channel, value) in [normal.x, normal.y, normal.z].into_iter().enumerate() {
                        pixel[channel] =
                            ((value * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
                image::DynamicImage::ImageRgba8(pixels)
            };
            node.set_normal_map(cached_texture(
                core,
                image,
                format!(
                    "normal:{}:strength={:x}",
                    normal_path.unwrap(),
                    normal_strength.to_bits()
                ),
                false,
            ));
        }
        if let Some(image) = roughness_map {
            let mut packed = image.to_rgba8();
            for pixel in packed.pixels_mut() {
                let roughness = (pixel[0] as f32 / 255.0 * roughness_scale).clamp(0.04, 1.0);
                *pixel = image::Rgba([
                    255,
                    (roughness * 255.0).round() as u8,
                    (metallic * 255.).round() as u8,
                    255,
                ]);
            }
            node.set_metallic_roughness_map(cached_texture(
                core,
                image::DynamicImage::ImageRgba8(packed),
                format!(
                    "roughness:{}:metallic={:x}:scale={:x}",
                    roughness_path.unwrap(),
                    metallic.to_bits(),
                    roughness_scale.to_bits()
                ),
                false,
            ));
        }
        core.nodes.insert(key, node);
        core.scene_generation = core.scene_generation.wrapping_add(1);
        Ok(())
    }

    fn set_transform(&mut self, key: &str, matrix: Vec<f32>) -> PyResult<()> {
        if matrix.len() != 16 {
            return Err(PyValueError::new_err(
                "Transform must be a flat row-major 4x4 matrix",
            ));
        }
        finite(&matrix, "transform")?;
        let array: [f32; 16] = matrix.try_into().unwrap();
        if array[12].abs() > 1e-5
            || array[13].abs() > 1e-5
            || array[14].abs() > 1e-5
            || (array[15] - 1.).abs() > 1e-5
        {
            return Err(PyValueError::new_err("Transform must be affine"));
        }
        let transform = Mat4::from_cols_array(&array).transpose();
        let (scale, rotation, translation) = transform.to_scale_rotation_translation();
        if scale.abs().min_element() < 1e-8 {
            return Err(PyValueError::new_err("Transform scale must be nonzero"));
        }
        let reconstructed = Mat4::from_scale_rotation_translation(scale, rotation, translation);
        if reconstructed
            .to_cols_array()
            .iter()
            .zip(transform.to_cols_array())
            .any(|(a, b)| (a - b).abs() > 1e-3)
        {
            return Err(PyValueError::new_err("Sheared transforms are unsupported"));
        }
        let node = self
            .active()?
            .nodes
            .get_mut(key)
            .ok_or_else(|| PyKeyError::new_err(key.to_owned()))?;
        node.set_position(translation)
            .set_rotation(rotation)
            .set_local_scale(scale.x, scale.y, scale.z);
        Ok(())
    }
    fn remove_mesh(&mut self, key: &str) -> PyResult<bool> {
        let core = self.active()?;
        if let Some(mut node) = core.nodes.remove(key) {
            node.remove();
            core.scene_generation = core.scene_generation.wrapping_add(1);
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn set_visible(&mut self, key: &str, visible: bool) -> PyResult<()> {
        let core = self.active()?;
        let node = core
            .nodes
            .get_mut(key)
            .ok_or_else(|| PyKeyError::new_err(key.to_owned()))?;
        if node.is_visible() != visible {
            node.set_visible(visible);
            core.scene_generation = core.scene_generation.wrapping_add(1);
        }
        Ok(())
    }

    /// Scene-authored day/night rigs. Values are linear artistic multipliers,
    /// not physical lux/lumens: kiss3d uses bounded polynomial range falloff.
    fn configure_lighting(
        &mut self,
        day: &Bound<'_, PyDict>,
        night: &Bound<'_, PyDict>,
    ) -> PyResult<()> {
        // Parse both profiles before mutating any live node: invalid config must
        // leave the previously usable rig intact.
        let profiles = [
            LightingProfile::parse(day, false)?,
            LightingProfile::parse(night, true)?,
        ];
        let slots = profiles.iter().map(|p| p.lights.len()).max().unwrap_or(0);
        let core = self.active()?;
        while core.light_nodes.len() > slots {
            if let Some(mut node) = core.light_nodes.pop() {
                node.set_light(None);
                node.remove();
            }
        }
        while core.light_nodes.len() < slots {
            core.light_nodes.push(core.scene.add_group());
        }
        for node in &mut core.light_nodes {
            node.set_light(None);
        }
        core.lighting_profiles = profiles;
        core.active_lighting = None;
        core.scene_generation = core.scene_generation.wrapping_add(1);
        Ok(())
    }

    /// Explicit quality/diagnostic switch. Ambient occlusion remains on by
    /// default; turning it off never substitutes a fabricated contact shadow.
    fn set_ssao_enabled(&mut self, enabled: bool) -> PyResult<()> {
        let core = self.active()?;
        if core.ssao_enabled != enabled {
            core.surface.window_mut().set_ssao_enabled(enabled);
            core.ssao_enabled = enabled;
            core.scene_generation = core.scene_generation.wrapping_add(1);
        }
        Ok(())
    }

    fn set_editor_grid(&mut self,enabled:bool,distance:f32,colors:Vec<[f32;4]>)->PyResult<()> {
        if !distance.is_finite() || !(0.15..=50.).contains(&distance) || colors.len()!=4
            || colors.iter().flatten().any(|v|!v.is_finite() || !(0. ..=1.).contains(v)) {
            return Err(PyValueError::new_err("Invalid editor grid style"));
        }
        let core=self.core.as_mut().ok_or_else(||PyRuntimeError::new_err("Renderer is closed"))?;
        *core.grid_style.borrow_mut()=nexus_editor_grid::GridStyle{enabled,distance,grid_major:colors[0],grid_minor:colors[1],axis_x:colors[2],axis_y:colors[3]};
        Ok(())
    }
    #[pyo3(signature=(width,height,eye,target,up,vfov,near,far,appearance="day",depth=false,segmentation=false,gpu_output=false,gpu_slot=None))]
    #[allow(clippy::too_many_arguments)]
    fn render<'py>(
        &mut self,
        py: Python<'py>,
        width: u32,
        height: u32,
        eye: [f32; 3],
        target: [f32; 3],
        up: [f32; 3],
        vfov: f32,
        near: f32,
        far: f32,
        appearance: &str,
        depth: bool,
        segmentation: bool,
        gpu_output: bool,
        gpu_slot: Option<u64>,
    ) -> PyResult<Bound<'py, PyDict>> {
        if gpu_output {
            #[cfg(not(all(any(windows, target_os = "macos"), feature = "gpu-display")))]
            return Err(PyRuntimeError::new_err("GPU display requires the native Windows or macOS gpu-display build"));
            #[cfg(all(any(windows, target_os = "macos"), feature = "gpu-display"))]
            {
                if depth || segmentation {
                    return Err(PyValueError::new_err("GPU display cannot supply sensor depth or segmentation"));
                }
                gpu_display::validate_slot(gpu_slot.unwrap_or(0))
                    .map_err(|e| PyValueError::new_err(e.to_string()))?;
                gpu_display::ensure_prepared().map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
            }
        } else if gpu_slot.is_some() {
            return Err(PyValueError::new_err("gpu_slot requires gpu_output=True"));
        }
        dimensions(width, height)?;
        finite(&eye, "eye")?;
        finite(&target, "target")?;
        finite(&up, "up")?;
        finite(&[vfov, near, far], "intrinsics")?;
        if !(0.01..3.13).contains(&vfov) || near <= 0. || far <= near {
            return Err(PyValueError::new_err(
                "Invalid perspective intrinsics; vfov uses radians",
            ));
        }
        let eye = Vec3::from_array(eye);
        let target = Vec3::from_array(target);
        let up = Vec3::from_array(up);
        if (eye - target).length_squared() < 1e-12
            || up.length_squared() < 1e-12
            || (eye - target).cross(up).length_squared() < 1e-12
        {
            return Err(PyValueError::new_err("Invalid camera view"));
        }
        let night = match appearance {
            "day" => false,
            "night" => true,
            _ => return Err(PyValueError::new_err("Appearance must be day or night")),
        };
        self.width = width;
        self.height = height;
        let core = self.active()?;
        #[cfg(all(any(windows, target_os = "macos"), feature = "gpu-display"))]
        if gpu_output {
            let slot = gpu_slot.unwrap();
            if core.display_output.as_ref().is_none_or(|o| o.width != width || o.height != height || o.key != slot) {
                // Release the old UI slot before opening a replacement: no accumulating ring.
                core.display_output.take();
                core.display_output = Some(gpu_display::Output::new(&core._context, width, height, slot)
                    .map_err(|e| PyRuntimeError::new_err(e.to_string()))?);
            }
        } else {
            core.display_output.take();
        }
        if core.surface.width() != width || core.surface.height() != height {
            core.surface.resize(width, height);
            core.scene_generation = core.scene_generation.wrapping_add(1);
        }
        if core.active_lighting != Some(night) {
            let profile = &core.lighting_profiles[usize::from(night)];
            for (index, node) in core.light_nodes.iter_mut().enumerate() {
                if let Some(spec) = profile.lights.get(index) {
                    node.set_light(Some(spec.light()));
                    node.set_position(spec.position)
                        .set_rotation(spec.rotation());
                } else {
                    node.set_light(None);
                }
            }
            core.surface.set_background_color(Color::new(
                profile.background[0],
                profile.background[1],
                profile.background[2],
                1.,
            ));
            core.surface.set_ambient(profile.ambient);
            core.surface.set_exposure(profile.exposure);
            core.surface.set_shadow_softness(profile.shadow_softness);
            core.surface.window_mut().ssao_settings_mut().radius = profile.ssao_radius_m;
            core.ssao_radius_m = profile.ssao_radius_m;
            let grading = &mut core.surface.window_mut().hdr_settings_mut().color_grading;
            grading.contrast = profile.contrast;
            grading.saturation = profile.saturation;
            if let Some(id) = core.environment_probe {
                if let Some(probe) = core.surface.window_mut().reflection_probe_mut(id) {
                    probe.intensity = profile.environment;
                    probe.rotation = profile.environment_rotation;
                }
            }
            core.active_lighting = Some(night);
            core.scene_generation = core.scene_generation.wrapping_add(1);
        }
        let mut camera =
            FixedCamera::new(width, height, eye, target, up.normalize(), vfov, near, far);
        let show_grid=core.grid_style.borrow().enabled;
        if show_grid {
            core.grid_node.set_color(Color::new(1.,1.,1.,0.999));
            core.grid_node.set_alpha_mode(AlphaMode::Blend);core.grid_node.set_visible(true);
        }
        // A new complex material/target generation can otherwise return a clear
        // color-only first RGB frame while its AOV already contains geometry.
        // Prepare once before the frame exposed to callers; transforms and steady
        // renders do not invalidate this generation or pay another warm pass.
        let mut timing = StartupTimer::new(gpu_output && core.render_pass_count == 0);
        if core.warmed_generation != core.scene_generation {
            pollster::block_on(core.surface.render(
                Some(&mut core.scene),
                None,
                Some(&mut camera),
                None,
                None,
                Some(&mut core.fxaa),
            ));
            core.render_pass_count += 1;
            timing.mark("first_pbr_warm_pass");
            core.warmup_count += 1;
            core.warmed_generation = core.scene_generation;
        }
        pollster::block_on(core.surface.render(
            Some(&mut core.scene),
            None,
            Some(&mut camera),
            None,
            None,
            Some(&mut core.fxaa),
        ));
        core.render_pass_count += 1;
        timing.mark("first_pbr_render_pass");
        core.grid_node.set_visible(false);core.grid_node.set_color(Color::new(1.,1.,1.,1.));
        core.grid_node.set_alpha_mode(AlphaMode::Opaque);
        let result = PyDict::new(py);
        #[cfg(all(any(windows, target_os = "macos"), feature = "gpu-display"))]
        if gpu_output {
            let view = core.surface.output_view();
            let copied = core.display_output.as_ref().unwrap().blit(&core._context, &view);
            let elapsed = match copied {
                Ok(elapsed) => elapsed,
                Err(error) => {
                    // No completed-frame acknowledgement is returned after a failed lease.
                    core.display_output.take();
                    return Err(PyRuntimeError::new_err(error.to_string()));
                }
            };
            let output = core.display_output.as_ref().unwrap();
            result.set_item("width", width)?;
            result.set_item("height", height)?;
            result.set_item("gpu_slot", output.key)?;
            result.set_item("gpu_key", output.key)?;
            result.set_item("adapter_id", output.luid)?;
            result.set_item("adapter_id_kind", if cfg!(windows) { "dxgi-luid" } else { "metal-registry-id" })?;
            if cfg!(windows) { result.set_item("luid", output.luid)?; }
            result.set_item("gpu_export_ms", elapsed)?;
            result.set_item("display_cpu_readback_bytes", 0)?;
            result.set_item("transport", if cfg!(windows) { "makepad-d3d11-slot.v1" } else { "makepad-iosurface.v1" })?;
            return Ok(result);
        }
        let rgb = core.surface.snap_image().into_raw();
        result.set_item("rgb", PyBytes::new(py, &rgb))?;
        result.set_item("width", width)?;
        result.set_item("height", height)?;
        if depth {
            let values = core.surface.snap_depth_raw(&mut core.scene, &mut camera);
            result.set_item("depth", PyBytes::new(py, bytemuck::cast_slice(&values)))?;
        } else {
            result.set_item("depth", py.None())?;
        }
        if segmentation {
            let values = core.surface.snap_segmentation(&mut core.scene, &mut camera);
            result.set_item(
                "segmentation",
                PyBytes::new(py, bytemuck::cast_slice(&values)),
            )?;
        } else {
            result.set_item("segmentation", py.None())?;
        }
        Ok(result)
    }
    fn info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let result = PyDict::new(py);
        result.set_item("renderer", "kiss3d-0.47.0-native-pbr")?;
        result.set_item("gpu_display_supported", cfg!(all(any(windows, target_os = "macos"), feature = "gpu-display")))?;
        result.set_item("closed", self.core.is_none())?;
        result.set_item("msaa", 4)?;
        result.set_item("fxaa", true)?;
        result.set_item(
            "ssao",
            self.core.as_ref().is_some_and(|core| core.ssao_enabled),
        )?;
        result.set_item(
            "ssao_radius_m",
            self.core.as_ref().map(|core| core.ssao_radius_m),
        )?;
        result.set_item(
            "ssao_normal_source",
            "geometry G-buffer transformed to view space",
        )?;
        result.set_item("tonemap", "AgX")?;
        result.set_item("shadow_atlas_layers", SHADOW_ATLAS_LAYERS)?;
        result.set_item("shadow_resolution", 2048)?;
        result.set_item(
            "shadow_softness_pcf",
            self.core
                .as_ref()
                .and_then(|core| {
                    core.active_lighting
                        .map(|night| core.lighting_profiles[usize::from(night)].shadow_softness)
                })
                .unwrap_or(1.0),
        )?;
        result.set_item(
            "soft_shadow_filter",
            "continuous 25-tap binomial PCF for softness > 1; original 9-tap tent at 1",
        )?;
        result.set_item(
            "environment_lighting",
            "baked-HDR reflection probe; solid background",
        )?;
        result.set_item("gpu_lifetime", "one-renderer-per-owning-worker-process")?;
        result.set_item(
            "depth",
            "top-left optical-z float32 native-endian meters; background zero",
        )?;
        result.set_item(
            "segmentation",
            "top-left uint32 native-endian; background zero",
        )?;
        if let Some(core) = &self.core {
            result.set_item(
                "lighting_profile",
                core.active_lighting
                    .map(|night| if night { "night" } else { "day" }),
            )?;
            result.set_item("day_light_count", core.lighting_profiles[0].lights.len())?;
            result.set_item("night_light_count", core.lighting_profiles[1].lights.len())?;
            result.set_item(
                "day_shadow_requested_layers",
                core.lighting_profiles[0].shadow_layers(),
            )?;
            result.set_item(
                "night_shadow_requested_layers",
                core.lighting_profiles[1].shadow_layers(),
            )?;
            result.set_item(
                "day_shadow_casters",
                core.lighting_profiles[0]
                    .lights
                    .iter()
                    .filter(|l| l.shadows && l.intensity > 0.)
                    .count(),
            )?;
            result.set_item(
                "night_shadow_casters",
                core.lighting_profiles[1]
                    .lights
                    .iter()
                    .filter(|l| l.shadows && l.intensity > 0.)
                    .count(),
            )?;
            result.set_item(
                "lighting_units",
                "linear artistic intensity; finite polynomial range falloff",
            )?;
            result.set_item("raster_area_lights", false)?;
            result.set_item("scene_generation", core.scene_generation)?;
            result.set_item("warmed_generation", core.warmed_generation)?;
            result.set_item("warmup_count", core.warmup_count)?;
            result.set_item("render_pass_count", core.render_pass_count)?;
            result.set_item(
                "adapter",
                format!("{:?}", Context::get().adapter.get_info()),
            )?;
            result.set_item("mesh_count", core.nodes.len())?;
            result.set_item(
                "live_cached_textures",
                core.textures
                    .values()
                    .filter(|t| t.strong_count() > 0)
                    .count(),
            )?;
        }
        Ok(result)
    }
    /// Prepare only in the owning display worker, before constructing its renderer.
    #[staticmethod]
    #[pyo3(signature=(adapter_luid=None,gpu_slot=None))]
    fn prepare_gpu_display<'py>(py: Python<'py>, adapter_luid: Option<[i64; 2]>, gpu_slot: Option<u64>) -> PyResult<Bound<'py, PyDict>> {
        #[cfg(all(any(windows, target_os = "macos"), feature = "gpu-display"))]
        {
            let mut timing=StartupTimer::new(true);
            let owner = gpu_slot.map(gpu_display::window_luid).transpose()
                .map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
            timing.mark("window_adapter_lookup");
            if adapter_luid.is_some() && owner.is_some() && adapter_luid != owner {
                return Err(PyValueError::new_err("Display slot belongs to a different adapter"));
            }
            let info = gpu_display::prepare(owner.or(adapter_luid)).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
            timing.mark("device_create");
            let result = PyDict::new(py);
            result.set_item("backend", if cfg!(windows) { "Dx12" } else { "Metal" })?;
            result.set_item("adapter", info.adapter)?;
            result.set_item("adapter_id", info.luid)?;
            result.set_item("adapter_id_kind", if cfg!(windows) { "dxgi-luid" } else { "metal-registry-id" })?;
            if cfg!(windows) { result.set_item("luid", info.luid)?; }
            result.set_item("transport", if cfg!(windows) { "makepad-d3d11-slot.v1" } else { "makepad-iosurface.v1" })?;
            Ok(result)
        }
        #[cfg(not(all(any(windows, target_os = "macos"), feature = "gpu-display")))]
        {
            let _ = (py, adapter_luid, gpu_slot);
            Err(PyRuntimeError::new_err("GPU display requires the native Windows or macOS gpu-display build"))
        }
    }
    /// Acknowledge retirement only after the old imported window resource
    /// has been dropped. Keep the scene, materials and adapter for resize.
    fn retire_gpu_slot(&mut self, slot:u64)->PyResult<()> {
        #[cfg(all(any(windows,target_os="macos"),feature="gpu-display"))]
        {
            let core=self.active()?;
            if core.display_output.as_ref().is_some_and(|out|out.key!=slot) {
                return Err(PyValueError::new_err("Cannot retire another window slot"));
            }
            core.display_output.take();
        }
        let _=slot;
        Ok(())
    }
    /// Explicit diagnostics, never invoked by render or its GPU timing path.
    fn debug_gpu_frame<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        #[cfg(all(windows, feature = "gpu-display"))]
        {
            let core = self.active()?;
            let output = core.display_output.as_ref().ok_or_else(|| PyRuntimeError::new_err("No completed GPU output"))?;
            let original = core.surface.snap_image().into_raw();
            let exported = output.debug_rgb().map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
            let result = PyDict::new(py);
            result.set_item("original", PyBytes::new(py, &original))?;
            result.set_item("exported", PyBytes::new(py, &exported))?;
            result.set_item("gpu_slot", output.key)?;
            Ok(result)
        }
        #[cfg(not(all(windows, feature = "gpu-display")))]
        {
            let _ = py;
            Err(PyRuntimeError::new_err("GPU display diagnostics are unsupported by this build"))
        }
    }
    fn close(&mut self) {
        if let Some(core) = self.core.take() {
            #[cfg(all(any(windows, target_os = "macos"), feature = "gpu-display"))]
            let core = {
                let mut core = core;
                core.display_output.take();
                core
            };
            std::mem::forget(core);
        }
    }
}
#[pymodule]
fn nexus_presentation(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PresentationRenderer>()
}
