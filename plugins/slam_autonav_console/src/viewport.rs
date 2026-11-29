//! Native Z-up LiDAR view. Each layer owns an immutable instance publication
//! so a camera change or a fresh scan can reuse an unchanged map on the GPU.

mod camera;

use self::camera::{Bounds, Camera};
use dorobot_studio_plugin::{
    makepad_platform::{event::finger::DigitId, retained_instances::RetainedInstances},
    *,
};
use std::sync::Arc;

pub(crate) use self::camera::CameraMode;

script_mod! {
    use mod.prelude.widgets.*
    use mod.shader.*
    use mod.draw
    use mod.geom

    mod.draw.DrawSlamCloudComposite = mod.std.set_type_default() do #(DrawSlamCloudComposite::script_shader(vm)){
        ..mod.draw.DrawQuad
        scene: texture_2d(float)

        pixel: fn() {
            return self.scene.sample(self.pos)
        }
    }

    mod.draw.DrawSlamCloudPoints = mod.std.set_type_default() do #(DrawSlamCloudPoints::script_shader(vm)){
        backface_culling: false
        depth_write: true
        vertex_pos: vertex_position(vec4f)
        fb0: fragment_output(0, vec4f)
        draw_pass: uniform_buffer(draw.DrawPassUniforms)
        geom: vertex_buffer(geom.QuadVertex, geom.QuadGeom)
        sprite: uniform(vec4f)
        height_style: uniform(vec4f)
        color: uniform(vec4f)
        corner: varying(vec2f)
        tint: varying(vec4f)

        vertex: fn() {
            let p = self.position
            let clip = self.draw_pass.camera_projection * (self.draw_pass.camera_view * vec4(p.x, p.y, p.z, 1.0))
            self.corner = self.geom.pos * 2.0 - vec2(1.0, 1.0)
            let offset = self.corner * self.sprite.xy * (0.5 * self.sprite.z * clip.w)
            self.vertex_pos = vec4(clip.x + offset.x, clip.y + offset.y, clip.z - self.sprite.w * clip.w, clip.w)

            let height = clamp((p.z - self.height_style.x) * self.height_style.y, 0.0, 1.0)
            let low = mix(#x596bca, #x9ea8ed, min(height * 2.0, 1.0))
            let ramp = mix(low, #xf2bd88, max(height * 2.0 - 1.0, 0.0))
            self.tint = mix(self.color, ramp, self.height_style.z)
        }

        fragment: fn() {
            let radius = length(self.corner)
            if radius >= 1.0 || (self.height_style.w > 0.5 && radius < 0.55) {
                discard()
            }
            let opacity = 1.0 - smoothstep(0.65, 1.0, radius)
            self.fb0 = vec4(self.tint.xyz * opacity, opacity)
        }
    }

    mod.draw.DrawSlamCloudLines = mod.std.set_type_default() do #(DrawSlamCloudLines::script_shader(vm)){
        backface_culling: false
        depth_write: false
        vertex_pos: vertex_position(vec4f)
        fb0: fragment_output(0, vec4f)
        draw_pass: uniform_buffer(draw.DrawPassUniforms)
        geom: vertex_buffer(geom.QuadVertex, geom.QuadGeom)
        stroke: uniform(vec4f)
        color: uniform(vec4f)
        across: varying(f32)

        vertex: fn() {
            let a = self.start_point
            let b = self.end_point
            let camera = self.draw_pass.camera_projection * self.draw_pass.camera_view
            var clip_a = camera * vec4(a.x, a.y, a.z, 1.0)
            var clip_b = camera * vec4(b.x, b.y, b.z, 1.0)
            if clip_a.z < 0.0 && clip_b.z < 0.0 {
                self.vertex_pos = vec4(2.0, 2.0, 0.0, 1.0)
                return
            }
            // Clip segments that cross the near plane before going to screen space.
            if clip_a.z < 0.0 {
                clip_a = mix(clip_a, clip_b, -clip_a.z / (clip_b.z - clip_a.z))
            }
            if clip_b.z < 0.0 {
                clip_b = mix(clip_b, clip_a, -clip_b.z / (clip_a.z - clip_b.z))
            }
            let direction = (clip_b.xy / clip_b.w - clip_a.xy / clip_a.w) / self.stroke.xy
            let normal = vec2(-direction.y, direction.x) / max(length(direction), 0.001)
            let p = mix(clip_a, clip_b, self.geom.pos.x)
            self.across = self.geom.pos.y * 2.0 - 1.0
            let offset = normal * self.stroke.xy * (self.across * self.stroke.z * p.w * 0.5)
            self.vertex_pos = vec4(p.x + offset.x, p.y + offset.y, p.z - self.stroke.w * p.w, p.w)
        }

        fragment: fn() {
            let opacity = (1.0 - smoothstep(0.40, 1.0, abs(self.across))) * self.color.w
            self.fb0 = vec4(self.color.xyz * opacity, opacity)
        }
    }

    mod.widgets.SlamCloudViewBase = #(SlamCloudView::register_widget(vm))
    mod.widgets.SlamCloudView = set_type_default() do mod.widgets.SlamCloudViewBase{
        width: Fill
        height: Fill
        background: #x111923
        grid_color: #x3b4f63
        draw_composite: mod.draw.DrawSlamCloudComposite{}
        draw_points: mod.draw.DrawSlamCloudPoints{}
        draw_lines: mod.draw.DrawSlamCloudLines{}
    }
}

#[derive(Script, ScriptHook, Debug)]
#[repr(C)]
struct DrawSlamCloudComposite {
    #[deref]
    quad: DrawQuad,
}

#[derive(Script, ScriptHook, Debug)]
#[repr(C)]
struct DrawSlamCloudPoints {
    #[deref]
    vars: DrawVars,
    #[live]
    position: Vec3f,
}

#[derive(Script, ScriptHook, Debug)]
#[repr(C)]
struct DrawSlamCloudLines {
    #[deref]
    vars: DrawVars,
    #[live]
    start_point: Vec3f,
    #[live]
    end_point: Vec3f,
}

#[derive(Clone, Default)]
pub(crate) struct CloudScene {
    pub map: Arc<[[f32; 3]]>,
    pub scan: Arc<[[f32; 3]]>,
    pub trajectory: Arc<[[f32; 3]]>,
    pub plan: Arc<[[f32; 3]]>,
    pub pose: Option<[f32; 3]>,
    pub goal: Option<[f32; 3]>,
}

impl CloudScene {
    fn is_empty(&self) -> bool {
        self.map.is_empty()
            && self.scan.is_empty()
            && self.trajectory.is_empty()
            && self.plan.is_empty()
            && self.pose.is_none()
            && self.goal.is_none()
    }

    fn same_buffers(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.map, &other.map)
            && Arc::ptr_eq(&self.scan, &other.scan)
            && Arc::ptr_eq(&self.trajectory, &other.trajectory)
            && Arc::ptr_eq(&self.plan, &other.plan)
            && self.pose == other.pose
            && self.goal == other.goal
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CloudLayers {
    pub map: bool,
    pub scan: bool,
    pub trajectory: bool,
    pub plan: bool,
    pub grid: bool,
}

impl Default for CloudLayers {
    fn default() -> Self {
        Self {
            map: true,
            scan: true,
            trajectory: true,
            plan: true,
            grid: true,
        }
    }
}

fn usable(point: [f32; 3]) -> bool {
    // Exclude out-of-range XYZ as well as NaNs before computing f32 matrices.
    point.iter().all(|value| value.abs() < 100_000_000.0)
}

fn xyz(point: [f32; 3]) -> Vec3f {
    vec3(point[0], point[1], point[2])
}

fn include(bounds: &mut Option<Bounds>, point: Vec3f) {
    bounds
        .get_or_insert_with(|| Bounds::at(point))
        .include(point);
}

fn publication(slots: usize, data: Vec<f32>) -> RetainedInstances {
    RetainedInstances::new(slots, data.into()).expect("complete instances")
}

#[derive(Default)]
struct CloudBatch {
    source: Arc<[[f32; 3]]>,
    instances: Option<RetainedInstances>,
    bounds: Option<Bounds>,
}

impl CloudBatch {
    fn update(&mut self, source: &Arc<[[f32; 3]]>, segments: bool) {
        if Arc::ptr_eq(&self.source, source) {
            return;
        }
        self.source = source.clone();
        self.bounds = None;
        let stride = if segments { 6 } else { 3 };
        let mut values = Vec::with_capacity(source.len() * stride);
        let mut previous = None;
        for &point in source.iter() {
            if !usable(point) {
                previous = None;
                continue;
            }
            include(&mut self.bounds, xyz(point));
            if segments {
                if let Some(start) = previous.filter(|start| *start != point) {
                    values.extend(start);
                    values.extend(point);
                }
                previous = Some(point);
            } else {
                values.extend(point);
            }
        }
        self.instances = (!values.is_empty()).then(|| publication(stride, values));
    }
}

#[derive(Default)]
struct CloudMarker {
    position: Option<[f32; 3]>,
    instances: Option<RetainedInstances>,
}

impl CloudMarker {
    fn update(&mut self, position: Option<[f32; 3]>) {
        let position = position.filter(|point| usable(*point));
        if self.position != position {
            self.position = position;
            self.instances = position.map(|point| publication(3, point.to_vec()));
        }
    }
}

#[derive(Default)]
struct CloudGeometry {
    map: CloudBatch,
    scan: CloudBatch,
    trajectory: CloudBatch,
    plan: CloudBatch,
    pose: CloudMarker,
    goal: CloudMarker,
}

impl CloudGeometry {
    fn update(&mut self, scene: &CloudScene) {
        self.map.update(&scene.map, false);
        self.scan.update(&scene.scan, false);
        self.trajectory.update(&scene.trajectory, true);
        self.plan.update(&scene.plan, true);
        self.pose.update(scene.pose);
        self.goal.update(scene.goal);
    }

    fn bounds(&self, layers: CloudLayers) -> Option<Bounds> {
        let mut result = None;
        for (visible, batch) in [
            (layers.map, &self.map),
            (layers.scan, &self.scan),
            (layers.trajectory, &self.trajectory),
            (layers.plan, &self.plan),
        ] {
            if visible {
                if let Some(bounds) = batch.bounds {
                    include(&mut result, bounds.min);
                    include(&mut result, bounds.max);
                }
            }
        }
        for point in [self.pose.position, self.goal.position]
            .into_iter()
            .flatten()
        {
            include(&mut result, xyz(point));
        }
        result
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Grid {
    center: Vec2f,
    spacing: f32,
    elevation: f32,
}

impl Grid {
    fn covering(bounds: Option<Bounds>) -> Self {
        let default = Bounds::at(vec3(0.0, 0.0, 0.0));
        let bounds = bounds.unwrap_or(default);
        let center = bounds.center();
        let diameter = (bounds.max.x - bounds.min.x).max(bounds.max.y - bounds.min.y);
        let step = (diameter / 18.0).max(0.5);
        let spacing = 2.0f32.powf(step.log2().ceil());
        Self {
            center: vec2(
                (center.x / spacing).round() * spacing,
                (center.y / spacing).round() * spacing,
            ),
            spacing,
            elevation: 0.0f32.clamp(bounds.min.z, bounds.max.z),
        }
    }

    fn instances(self) -> RetainedInstances {
        let mut data = Vec::with_capacity(42 * 6);
        let extent = 10.0 * self.spacing;
        let (x, y, z) = (self.center.x, self.center.y, self.elevation);
        for index in -10..=10 {
            let shift = index as f32 * self.spacing;
            data.extend([x + shift, y - extent, z, x + shift, y + extent, z]);
            data.extend([x - extent, y + shift, z, x + extent, y + shift, z]);
        }
        publication(6, data)
    }
}

struct CloudTarget {
    pass: DrawPass,
    list: DrawList,
    color: Texture,
    depth: Texture,
    size: Vec2d,
    dpi: f64,
    background: Vec4f,
    grid: Option<(Grid, RetainedInstances)>,
}

impl CloudTarget {
    fn new(cx: &mut Cx) -> Self {
        let pass = DrawPass::new(cx);
        pass.set_pass_name(cx, "SLAM LiDAR");
        pass.set_keep_camera_matrix(cx, true);
        Self {
            pass,
            list: DrawList::new(cx),
            color: Texture::new_with_format(
                cx,
                TextureFormat::RenderBGRAu8 {
                    size: TextureSize::Auto,
                    initial: true,
                },
            ),
            depth: Texture::new_with_format(
                cx,
                TextureFormat::DepthD32 {
                    size: TextureSize::Auto,
                    initial: true,
                },
            ),
            size: Vec2d::default(),
            dpi: 0.0,
            background: Vec4f::default(),
            grid: None,
        }
    }

    fn begin(&mut self, cx: &mut Cx2d, viewport: Vec2d, dpi: f64, background: Vec4f) {
        self.size = viewport;
        self.dpi = dpi;
        self.background = background;
        cx.begin_pass(&self.pass, Some(dpi));
        self.pass.set_size(cx, viewport);
        self.pass
            .set_color_texture(cx, &self.color, DrawPassClearColor::ClearWith(background));
        self.pass
            .set_depth_texture(cx, &self.depth, DrawPassClearDepth::ClearWith(1.0));
        self.list.begin_always(cx);
    }

    fn end(&mut self, cx: &mut Cx2d) {
        self.list.end(cx);
        cx.end_pass(&self.pass);
    }
}

struct CloudDrag {
    digit: DigitId,
    last: Vec2d,
    pan: bool,
}

#[derive(Script, ScriptHook, WidgetRef, WidgetRegister)]
pub struct SlamCloudView {
    #[uid]
    uid: WidgetUid,
    #[source]
    source: ScriptObjectRef,
    #[walk]
    walk: Walk,
    #[live(true)]
    visible: bool,
    #[live]
    background: Vec4f,
    #[live]
    grid_color: Vec4f,
    #[live]
    draw_composite: DrawSlamCloudComposite,
    #[live]
    draw_points: DrawSlamCloudPoints,
    #[live]
    draw_lines: DrawSlamCloudLines,
    #[rust]
    area: Area,
    #[rust]
    scene: CloudScene,
    #[rust]
    geometry: CloudGeometry,
    #[rust]
    camera: Camera,
    #[rust]
    layers: CloudLayers,
    #[rust(2.5)]
    point_size: f32,
    #[rust(true)]
    fit_pending: bool,
    #[rust]
    dirty: bool,
    #[rust]
    target: Option<CloudTarget>,
    #[rust]
    drag: Option<CloudDrag>,
}

impl SlamCloudView {
    pub(crate) fn set_scene(&mut self, cx: &mut Cx, scene: CloudScene) {
        if self.scene.same_buffers(&scene) || (self.scene.is_empty() && scene.is_empty()) {
            return;
        }
        if scene.is_empty() {
            self.fit_pending = true;
        }
        self.scene = scene;
        self.invalidate(cx);
    }

    pub(crate) fn fit(&mut self, cx: &mut Cx) {
        self.fit_pending = true;
        self.invalidate(cx);
    }

    pub(crate) fn set_camera_mode(&mut self, cx: &mut Cx, mode: CameraMode) {
        if self.camera.mode != mode {
            self.camera.set_mode(mode);
            self.invalidate(cx);
        }
    }

    pub(crate) fn set_point_size(&mut self, cx: &mut Cx, size: f32) {
        if size.is_finite() {
            let size = size.clamp(1.0, 12.0);
            if size != self.point_size {
                self.point_size = size;
                self.invalidate(cx);
            }
        }
    }

    pub(crate) fn set_layers(&mut self, cx: &mut Cx, layers: CloudLayers) {
        if self.layers != layers {
            self.layers = layers;
            self.invalidate(cx);
        }
    }

    pub(crate) fn suspend(&mut self, cx: &mut Cx) {
        self.drag = None;
        self.area.redraw(cx);
        self.area = Area::Empty;
        self.geometry = CloudGeometry::default();
        self.draw_composite.quad.draw_vars.empty_texture(0);
        if let Some(target) = self.target.take() {
            target.pass.withdraw(cx);
            target.pass.clear_depth_texture(cx);
            target.pass.clear_color_textures(cx);
        }
    }

    fn invalidate(&mut self, cx: &mut Cx) {
        self.dirty = true;
        self.area.redraw(cx);
    }
}

impl WidgetNode for SlamCloudView {
    fn widget_uid(&self) -> WidgetUid {
        self.uid
    }

    fn walk(&mut self, _cx: &mut Cx) -> Walk {
        self.walk
    }

    fn area(&self) -> Area {
        self.area
    }

    fn redraw(&mut self, cx: &mut Cx) {
        self.area.redraw(cx);
    }

    fn visible(&self) -> bool {
        self.visible
    }

    fn set_visible(&mut self, cx: &mut Cx, visible: bool) {
        if self.visible && !visible {
            self.suspend(cx);
        }
        if !self.visible && visible {
            cx.redraw_all();
        }
        self.visible = visible;
    }
}

impl Widget for SlamCloudView {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, _scope: &mut Scope) {
        if !self.visible {
            return;
        }
        match event.hits(cx, self.area) {
            Hit::FingerDown(hit) if self.drag.is_none() => {
                self.drag = Some(CloudDrag {
                    digit: hit.digit_id,
                    last: hit.abs,
                    pan: self.camera.mode == CameraMode::Top
                        || hit.mod_shift()
                        || !hit.is_primary_hit(),
                });
            }
            Hit::FingerMove(hit) => {
                if let Some(drag) = self.drag.as_mut().filter(|drag| drag.digit == hit.digit_id) {
                    let delta = hit.abs - drag.last;
                    drag.last = hit.abs;
                    if drag.pan {
                        let size = hit.rect.size;
                        self.camera.pan(
                            delta.x as f32,
                            delta.y as f32,
                            size.y.max(1.0) as f32,
                            aspect(size),
                        );
                    } else {
                        self.camera.rotate(delta.x as f32, delta.y as f32);
                    }
                    self.invalidate(cx);
                }
            }
            Hit::FingerUp(hit)
                if self
                    .drag
                    .as_ref()
                    .is_some_and(|drag| drag.digit == hit.digit_id) =>
            {
                self.drag = None;
            }
            Hit::FingerScroll(hit) => {
                self.camera
                    .zoom((hit.scroll.y as f32 * 0.008).clamp(-1.0, 1.0).exp());
                self.invalidate(cx);
            }
            Hit::FingerPinch(hit) if hit.scale.is_finite() && hit.scale > 0.0 => {
                self.camera.zoom(1.0 / hit.scale as f32);
                self.invalidate(cx);
            }
            _ => {}
        }
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, _scope: &mut Scope, walk: Walk) -> DrawStep {
        if !self.visible {
            return DrawStep::done();
        }
        let rect = cx.walk_turtle_with_area(&mut self.area, walk);
        if rect.size.x < 2.0 || rect.size.y < 2.0 {
            return DrawStep::done();
        }
        let dpi = cx.current_dpi_factor();
        let target = self.target.get_or_insert_with(|| CloudTarget::new(cx));
        cx.make_child_pass(&target.pass);
        if self.dirty
            || target.size != rect.size
            || target.dpi != dpi
            || target.background != self.background
        {
            self.geometry.update(&self.scene);
            let bounds = self.geometry.bounds(self.layers);
            if self.fit_pending {
                if let Some(bounds) = bounds {
                    self.camera.fit(bounds);
                    self.fit_pending = false;
                }
            }
            let (view, projection) = self.camera.matrices(
                aspect(rect.size),
                bounds,
                self.geometry.pose.position.map(xyz),
            );
            target.begin(cx, rect.size, dpi, self.background);
            target.pass.set_camera(cx, view, projection);
            let pixels = vec2(2.0 / rect.size.x as f32, 2.0 / rect.size.y as f32);
            if self.layers.grid {
                let grid = Grid::covering(self.geometry.bounds(CloudLayers::default()));
                if target
                    .grid
                    .as_ref()
                    .is_none_or(|(previous, _)| *previous != grid)
                {
                    target.grid = Some((grid, grid.instances()));
                }
                if let Some((_, instances)) = &target.grid {
                    self.draw_lines
                        .draw(cx, Some(instances), pixels, 1.3, 0.0, self.grid_color);
                }
            }
            if self.layers.map {
                let heights =
                    self.geometry.map.bounds.map(|range| {
                        vec2(range.min.z, 1.0 / (range.max.z - range.min.z).max(0.25))
                    });
                self.draw_points.draw(
                    cx,
                    &self.geometry.map.instances,
                    pixels,
                    self.point_size,
                    0.0,
                    heights,
                    false,
                    [0.45, 0.56, 0.78, 1.0],
                );
            }
            if self.layers.scan {
                self.draw_points.draw(
                    cx,
                    &self.geometry.scan.instances,
                    pixels,
                    self.point_size + 0.6,
                    0.00002,
                    None,
                    false,
                    [0.33, 0.91, 0.83, 1.0],
                );
            }
            if self.layers.trajectory {
                self.draw_lines.draw(
                    cx,
                    self.geometry.trajectory.instances.as_ref(),
                    pixels,
                    2.6,
                    0.00004,
                    vec4(0.32, 0.72, 1.0, 1.0),
                );
            }
            if self.layers.plan {
                self.draw_lines.draw(
                    cx,
                    self.geometry.plan.instances.as_ref(),
                    pixels,
                    2.6,
                    0.00005,
                    vec4(1.0, 0.73, 0.35, 1.0),
                );
            }
            self.draw_points.draw(
                cx,
                &self.geometry.pose.instances,
                pixels,
                11.0,
                0.00006,
                None,
                false,
                [0.71, 0.92, 1.0, 1.0],
            );
            self.draw_points.draw(
                cx,
                &self.geometry.goal.instances,
                pixels,
                18.0,
                0.00006,
                None,
                true,
                [1.0, 0.73, 0.35, 1.0],
            );
            target.end(cx);
            self.dirty = false;
        }

        self.draw_composite
            .quad
            .draw_vars
            .set_texture(0, &target.color);
        self.draw_composite.quad.draw_abs(cx, rect);
        DrawStep::done()
    }
}

fn aspect(size: Vec2d) -> f32 {
    (size.x / size.y.max(1.0)).max(0.01) as f32
}

impl DrawSlamCloudPoints {
    fn draw(
        &mut self,
        cx: &mut CxDraw,
        instances: &Option<RetainedInstances>,
        pixels: Vec2f,
        size: f32,
        bias: f32,
        heights: Option<Vec2f>,
        ring: bool,
        color: [f32; 4],
    ) {
        let sprite = [pixels.x, pixels.y, size, bias];
        let range = heights.unwrap_or_default();
        let style = [
            range.x,
            range.y,
            f32::from(heights.is_some()),
            f32::from(ring),
        ];
        self.vars.set_uniform(cx, id!(sprite), &sprite);
        self.vars.set_uniform(cx, id!(height_style), &style);
        self.vars.set_uniform(cx, id!(color), &color);
        if let Some(instances) = instances {
            cx.add_retained_instances(&mut self.vars, instances);
        }
    }
}

impl DrawSlamCloudLines {
    fn draw(
        &mut self,
        cx: &mut CxDraw,
        instances: Option<&RetainedInstances>,
        pixels: Vec2f,
        width: f32,
        bias: f32,
        color: Vec4f,
    ) {
        self.vars
            .set_uniform(cx, id!(stroke), &[pixels.x, pixels.y, width, bias]);
        self.vars
            .set_uniform(cx, id!(color), &[color.x, color.y, color.z, color.w]);
        if let Some(instances) = instances {
            cx.add_retained_instances(&mut self.vars, instances);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_scan_reuses_map_publication_and_preserves_xyz() {
        let mut scene = CloudScene {
            map: Arc::from([[1.0, 2.0, -3.0], [1.0, 2.0, 4.0]]),
            scan: Arc::from([[0.0, -2.0, 0.5]]),
            ..CloudScene::default()
        };
        let mut geometry = CloudGeometry::default();
        geometry.update(&scene);
        let map = geometry.map.instances.as_ref().unwrap().clone();

        scene.scan = Arc::from([[0.0, -1.0, 0.5], [f32::NAN, 1.0, 2.0]]);
        geometry.update(&scene);

        assert_eq!(geometry.map.instances.as_ref().unwrap().id(), map.id());
        assert_eq!(map.count(), 2);
        assert_eq!(map.segments()[0].data(), &[1.0, 2.0, -3.0, 1.0, 2.0, 4.0]);
        let scan = geometry.scan.instances.as_ref().unwrap();
        assert_eq!(scan.count(), 1);
        assert_eq!(scan.segments()[0].data(), &[0.0, -1.0, 0.5]);

        geometry.update(&CloudScene::default());
        assert!(geometry.bounds(CloudLayers::default()).is_none());
        assert!(geometry.map.instances.is_none());
        assert!(geometry.scan.instances.is_none());
    }

    #[test]
    fn invalid_path_vertex_breaks_the_polyline() {
        let mut geometry = CloudGeometry::default();
        geometry.update(&CloudScene {
            trajectory: Arc::from([
                [1.0, 0.0, 0.5],
                [2.0, 0.0, 0.5],
                [f32::NAN, 0.0, 0.5],
                [5.0, 0.0, 0.5],
                [6.0, 0.0, 0.5],
            ]),
            ..CloudScene::default()
        });
        let segments = geometry.trajectory.instances.unwrap();
        assert_eq!(segments.count(), 2);
        assert_eq!(
            segments.segments()[0].data(),
            &[1.0, 0.0, 0.5, 2.0, 0.0, 0.5, 5.0, 0.0, 0.5, 6.0, 0.0, 0.5]
        );
    }

    #[test]
    fn viewport_shaders_compile_for_desktop_backends() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            script_mod(vm);
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
            let shaders = [
                ("composite GLSL", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.SlamCloudView.draw_composite, "glsl", false)})),
                ("composite Metal", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.SlamCloudView.draw_composite, "metal", false)})),
                ("points GLSL", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.SlamCloudView.draw_points, "glsl", false)})),
                ("points Metal", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.SlamCloudView.draw_points, "metal", false)})),
                ("lines GLSL", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.SlamCloudView.draw_lines, "glsl", false)})),
                ("lines Metal", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.SlamCloudView.draw_lines, "metal", false)})),
            ];
            for (name, value) in shaders {
                let source = vm.heap().string_with(value, |_, text| text.to_owned())
                    .unwrap_or_else(|| panic!("{name} has no source"));
                assert!(!source.is_empty() && !source.starts_with("ERRORS"), "{name}: {source}");
                if name == "points GLSL" {
                    assert!(source.contains("discard;"), "transparent point fragments must leave depth untouched");
                }
            }
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }
}
