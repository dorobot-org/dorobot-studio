//! Studio-local overview camera over the renderer-only shared-texture adapter.
//! Orbit and analytic zoom behavior derive from the Nexus viewport component.
use crate::{
    display_adapter::DisplayAdapter, unified_orchestration::DsimOrbitState, workspace::Lab,
};
use dorobot_studio_core::api::{nexus::NexusPreview, robotics::RoboticsSnapshot};
use makepad_widgets::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub(crate) fn trace_enabled() -> bool {
    std::env::var("G1_TRACE_FRAME_UPLOAD").as_deref() == Ok("1")
}
pub(crate) fn epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.
}
fn phase_label(phase: &str, en: bool) -> &'static str {
    match (phase, en) {
        ("waiting_layout", true) => "Waiting for viewport layout",
        ("waiting_layout", false) => "等待视口布局",
        ("settling_size", true) => "Waiting for viewport size to settle",
        ("settling_size", false) => "等待视口尺寸稳定",
        ("waiting_reservation", true) => "Waiting for previous display worker to close",
        ("waiting_reservation", false) => "等待前一个显示进程关闭",
        ("reserved" | "waiting_texture_handle", true) => "Exporting window texture",
        ("reserved" | "waiting_texture_handle", false) => "正在导出窗口纹理",
        ("slot_exported" | "worker_started", true) => "Starting display process",
        ("slot_exported" | "worker_started", false) => "正在启动显示进程",
        ("command_received", true) => "Display process received the scene request",
        ("command_received", false) => "显示进程已收到场景请求",
        ("python_imports", true) => "Loading display modules",
        ("python_imports", false) => "正在加载显示模块",
        ("scene_recipe", true) => "Reading scene description",
        ("scene_recipe", false) => "正在读取场景描述",
        ("native_load", true) => "Loading native renderer",
        ("native_load", false) => "正在加载原生渲染器",
        ("prepare_display_device", true) => "Preparing the window display device",
        ("prepare_display_device", false) => "正在准备窗口显示设备",
        ("scene_construct", true) => "Building the display scene",
        ("scene_construct", false) => "正在构建显示场景",
        ("waiting_pose", true) => "Waiting for scene pose",
        ("waiting_pose", false) => "等待场景姿态",
        ("first_render_and_export", true) => "Rendering and sharing the first frame",
        ("first_render_and_export", false) => "正在渲染并共享首帧",
        (_, true) => "Waiting for display startup",
        (_, false) => "等待显示启动",
    }
}

/// Match the renderer's floor rule: the texture slot and render request must
/// use one size within both the 1920 side and 1920x1080 pixel budgets.
fn normalized_viewport_size(width: f64, height: f64) -> Option<[u32; 2]> {
    if !width.is_finite() || !height.is_finite() || width < 2. || height < 2. {
        return None;
    }
    const MAX_SIDE: f64 = 1920.;
    const PIXELS: f64 = 1920. * 1080.;
    // Normalize first so extreme finite layout values cannot overflow w*h.
    let longest = width.max(height);
    let axes = [width / longest, height / longest];
    let output_longest = longest.min(MAX_SIDE).min((PIXELS / (axes[0] * axes[1])).sqrt());
    Some(axes.map(|axis| (axis * output_longest).floor().clamp(128., MAX_SIDE) as u32))
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PresentationOwner {
    #[default]
    Training,
    Assembly,
}
impl PresentationOwner {
    pub fn index(self) -> usize {
        match self {
            Self::Training => 0,
            Self::Assembly => 1,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
struct Orbit {
    azimuth: f64,
    elevation: f64,
    distance: f64,
    lookat: [f64; 3],
}
impl Default for Orbit {
    fn default() -> Self {
        Self {
            azimuth: 135.,
            elevation: -12.,
            distance: 2.1,
            lookat: [0., 0., 0.85],
        }
    }
}
impl Orbit {
    fn read(value: &Value) -> Option<Self> {
        let target = value["lookat"].as_array()?;
        if target.len() != 3 {
            return None;
        }
        let result = Self {
            azimuth: value["azimuth"].as_f64()?,
            elevation: value["elevation"].as_f64()?,
            distance: value["distance"].as_f64()?,
            lookat: [
                target[0].as_f64()?,
                target[1].as_f64()?,
                target[2].as_f64()?,
            ],
        };
        if !result.valid() {
            return None;
        }
        Some(result)
    }
    fn valid(&self) -> bool {
        [self.azimuth, self.elevation, self.distance]
            .iter()
            .chain(self.lookat.iter())
            .all(|v| v.is_finite())
            && (-89. ..=89.).contains(&self.elevation)
            && (0.15..=50.).contains(&self.distance)
            && self.lookat.iter().map(|v| v * v).sum::<f64>() <= 10000f64.powi(2)
    }
    fn normalized(mut self) -> Self {
        if self.azimuth.is_finite() {
            self.azimuth = (self.azimuth + 180.).rem_euclid(360.) - 180.;
        }
        if self.elevation.is_finite() {
            self.elevation = self.elevation.clamp(-89., 89.);
        }
        self
    }
    fn payload(&self) -> Value {
        json!({"azimuth":self.azimuth,"elevation":self.elevation,"distance":self.distance,"lookat":self.lookat})
    }
    fn rotate(&mut self, dx: f64, dy: f64, height: f64) {
        if ![dx, dy, height].iter().all(|v| v.is_finite()) || height < 1. {
            return;
        }
        self.azimuth = (self.azimuth - dx * 180. / height + 180.).rem_euclid(360.) - 180.;
        self.elevation = (self.elevation + dy * 180. / height).clamp(-89., 89.);
    }
    fn pan(&mut self, dx: f64, dy: f64, height: f64) {
        if ![dx, dy, height].iter().all(|v| v.is_finite()) || height < 1. {
            return;
        }
        let scale = 2. * self.distance * 22.5f64.to_radians().tan() / height;
        let a = self.azimuth.to_radians();
        let e = self.elevation.to_radians();
        // MuJoCo camera forward = [cos(a)cos(e),sin(a)cos(e),sin(e)].
        let right = [a.sin(), -a.cos(), 0.];
        let up = [-a.cos() * e.sin(), -a.sin() * e.sin(), e.cos()];
        for i in 0..3 {
            self.lookat[i] += (-dx * right[i] + dy * up[i]) * scale;
        }
        let norm = self.lookat.iter().map(|v| v * v).sum::<f64>().sqrt();
        if norm > 9999. {
            for item in &mut self.lookat {
                *item *= 9999. / norm;
            }
        }
    }
    fn zoom(&mut self, delta: f64) {
        if delta.is_finite() {
            self.distance = (self.distance * (delta * 0.004).clamp(-2., 2.).exp()).clamp(0.15, 50.);
        }
    }
    fn pinch(&mut self, scale: f64) {
        if scale.is_finite() && scale > 0. {
            self.distance = (self.distance / scale.clamp(0.2, 5.)).clamp(0.15, 50.);
        }
    }
    fn fit(&mut self, center: [f64; 3], radius: f64, aspect: f64) {
        if !center.iter().all(|v| v.is_finite()) || !radius.is_finite() || radius <= 0. {
            return;
        }
        self.lookat = center;
        let half = 22.5f64.to_radians();
        let horizontal = (half.tan() * aspect.clamp(0.1, 10.)).atan();
        self.distance = (radius * 1.08 / half.min(horizontal).sin()).clamp(0.15, 50.);
        self.pan(0., 0., 480.);
    }
}

fn camera_point(value: &Value) -> Option<[f64; 3]> {
    let point: [f64; 3] = serde_json::from_value(value.clone()).ok()?;
    (point.iter().all(|v| v.is_finite()) && point.iter().map(|v| v*v).sum::<f64>() <= 10000f64.powi(2)).then_some(point)
}

/// Presentation-only state. Sensor camera poses and physics remain untouched.
#[derive(Default)]
struct CameraFollow {
    identity: Value,
    anchor: Option<[f64; 3]>,
    offset: Option<[f64; 3]>,
}
impl CameraFollow {
    fn sync(&mut self, identity: &Value, overview: &Value, orbit: &mut Orbit) {
        if self.identity != *identity {
            *self = Self { identity: identity.clone(), ..Default::default() };
        }
        let anchor = (identity["workspace"] == "rl" && overview["follow_robot"] == true
            && overview["follow_available"] == true).then(|| camera_point(&overview["follow_anchor"])).flatten();
        let Some(anchor) = anchor else { self.anchor=None; self.offset=None; return; };
        let Some(offset) = self.offset.or_else(||camera_point(&overview["follow_offset"])) else {
            self.anchor=None; return;
        };
        let target: [f64;3] = std::array::from_fn(|i|anchor[i]+offset[i]);
        if camera_point(&json!(target)).is_none() { self.anchor=None; self.offset=None; return; }
        self.anchor=Some(anchor); self.offset=Some(offset); orbit.lookat=target;
    }
    fn amend(&mut self, orbit: &Orbit, camera: &mut Value) {
        if let Some(anchor) = self.anchor {
            let offset: [f64;3] = std::array::from_fn(|i|orbit.lookat[i]-anchor[i]);
            if camera_point(&json!(offset)).is_some() {
                self.offset=Some(offset);
                camera["follow_offset"]=json!(offset);
            }
        }
    }
}

/// Smooth in log distance, so zoom speed is proportional to distance. The
/// analytic decay is independent of frame cadence; new wheel input changes
/// only the accumulated target, never restarts a duration or adds a second lag.
struct ZoomTween {
    log_distance: f64,
    target: f64,
    updated: Instant,
}
impl ZoomTween {
    fn new(distance: f64, now: Instant) -> Self {
        Self {
            log_distance: distance.ln(),
            target: distance,
            updated: now,
        }
    }
    fn retarget(&mut self, delta: f64) {
        let mut target = Orbit {
            distance: self.target,
            ..Default::default()
        };
        target.zoom(delta);
        self.target = target.distance;
    }
    fn sample(&mut self, now: Instant) -> (f64, bool) {
        let elapsed = now.saturating_duration_since(self.updated).as_secs_f64();
        self.updated = now;
        let target = self.target.ln();
        self.log_distance = target + (self.log_distance - target) * (-elapsed / 0.035).exp();
        let settled = (self.log_distance - target).abs() <= 0.0001;
        (
            if settled {
                self.target
            } else {
                self.log_distance.exp().clamp(0.15, 50.)
            },
            settled,
        )
    }
}

script_mod! {
    use mod.prelude.widgets.* use mod.widgets.*
    mod.widgets.robotics.Viewport = #(RoboticsViewport::register_widget(vm)){
        width:Fill height:Fill flow:Overlay align:Align{x:0.5 y:0.5} display_copy:mod.draw.DrawCachedQuad{}
        show_bg:true draw_bg+:{light:instance(1.0) pixel:fn(){return mix(#x181C22,#xE8ECF2,self.light)}}
        robotics_gpu_frame := Image{width:Fill height:Fill fit:ImageFit.CropToFill crop:0.0 visible:false}
        View{width:Fill height:Fill align:Align{x:0.5 y:0.5} padding:24
            robotics_gpu_hint := mod.widgets.robotics.Caption{width:Fill max_lines:6 text:"尚无已加载场景的真实观测。"}
        }
    }
}

/// Convert packed RGB8 bytes (`[r, g, b, ...]`) into Makepad `VecBGRAu8_32` pixels.
pub(crate) fn rgb8_to_bgra_u32(rgb: &[u8]) -> Vec<u32> {
    rgb.chunks_exact(3)
        .map(|chunk| {
            let r = chunk[0] as u32;
            let g = chunk[1] as u32;
            let b = chunk[2] as u32;
            (0xFFu32 << 24) | (r << 16) | (g << 8) | b
        })
        .collect()
}

/// Free-camera orbit update emitted in DSIM live mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DsimOrbitCommand {
    pub azimuth: f64,
    pub elevation: f64,
    pub distance: f64,
    pub lookat: [f64; 3],
    pub reset: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) enum RoboticsViewportAction {
    #[default]
    None,
    DsimOrbit(DsimOrbitCommand),
}

#[derive(Script, ScriptHook, Widget)]
pub struct RoboticsViewport {
    #[deref]
    view: View,
    #[live]
    display_copy: DrawCachedQuad,
    #[rust]
    display: DisplayAdapter,
    #[rust]
    identity: Value,
    #[rust]
    owner: PresentationOwner,
    #[rust]
    ready: bool,
    #[rust]
    active: bool,
    #[rust]
    light: bool,
    #[rust]
    en: bool,
    #[rust]
    grid: bool,
    #[rust]
    orbit: Orbit,
    #[rust]
    follow: CameraFollow,
    #[rust]
    bounds: Option<([f64; 3], f64)>,
    #[rust]
    drag: Option<(LiveId, Vec2d, bool)>,
    #[rust]
    zoom: Option<ZoomTween>,
    #[rust]
    zoom_frame: NextFrame,
    #[rust]
    observed_size: Option<[u32; 2]>,
    #[rust]
    sent_size: Option<[u32; 2]>,
    #[rust]
    size_changed: Option<Instant>,
    #[rust]
    dsim_mode: bool,
    #[rust]
    dsim_orbit_supported: bool,
    #[rust]
    dsim_backend_key: String,
    #[rust]
    dsim_default_orbit: Option<Orbit>,
    #[rust]
    dsim_seq: u64,
    #[rust]
    dsim_orbit_dirty: bool,
    #[rust]
    dsim_orbit_flush_frame: NextFrame,
    #[rust]
    last_dsim_orbit_emit: Option<Instant>,
    #[rust]
    pending_dsim_command: Option<DsimOrbitCommand>,
}
impl RoboticsViewport {
    fn orbit_interactive(&self) -> bool {
        self.ready && self.active && (!self.dsim_mode || self.dsim_orbit_supported)
    }
    fn cancel_zoom(&mut self) {
        self.zoom = None;
        self.zoom_frame = NextFrame::default();
    }
    fn camera(&mut self) -> Value {
        let mut camera = self.orbit.payload();
        self.follow.amend(&self.orbit, &mut camera);
        camera["appearance"] = json!(if self.light { "day" } else { "night" });
        camera["show_grid"] = json!(self.grid);
        camera
    }
    fn emit_dsim_orbit(&mut self, cx: &mut Cx, force: bool, reset: bool) {
        if !self.dsim_mode || !self.dsim_orbit_supported || !self.ready || !self.active {
            return;
        }
        if !reset
            && !force
            && self
                .last_dsim_orbit_emit
                .is_some_and(|at| at.elapsed() < Duration::from_millis(50))
        {
            self.dsim_orbit_dirty = true;
            if self.dsim_orbit_flush_frame == NextFrame::default() {
                self.dsim_orbit_flush_frame = cx.new_next_frame();
            }
            return;
        }
        let norm = self.orbit.clone().normalized();
        let cmd = DsimOrbitCommand {
            azimuth: norm.azimuth,
            elevation: norm.elevation,
            distance: norm.distance,
            lookat: norm.lookat,
            reset,
        };
        self.dsim_orbit_dirty = false;
        self.dsim_orbit_flush_frame = NextFrame::default();
        self.last_dsim_orbit_emit = Some(Instant::now());
        self.pending_dsim_command = Some(cmd);
        cx.widget_action(self.widget_uid(), RoboticsViewportAction::DsimOrbit(cmd));
    }
    fn flush_dirty_orbit(&mut self, cx: &mut Cx, force: bool) {
        if !self.dsim_mode || !self.dsim_orbit_dirty {
            self.dsim_orbit_flush_frame = NextFrame::default();
            return;
        }
        if force
            || self
                .last_dsim_orbit_emit
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(50))
        {
            self.emit_dsim_orbit(cx, true, false);
        } else if self.dsim_orbit_flush_frame == NextFrame::default() {
            self.dsim_orbit_flush_frame = cx.new_next_frame();
        }
    }
    fn submit(&mut self, cx: &mut Cx) {
        if !self.ready || !self.active {
            return;
        }
        if self.dsim_mode {
            if self.dsim_orbit_supported {
                self.emit_dsim_orbit(cx, false, false);
            }
            self.view.redraw(cx);
            return;
        }
        let camera = self.camera();
        self.display.camera(camera);
        self.view.redraw(cx);
    }
    fn fit(&mut self, cx: &mut Cx) {
        if self.dsim_mode && !self.dsim_orbit_supported {
            return;
        }
        self.cancel_zoom();
        let (center, radius) = self.bounds.unwrap_or(([0., 0., 0.85], 1.0));
        let rect = self.view.area().clipped_rect(cx);
        self.orbit
            .fit(center, radius, (rect.size.x / rect.size.y.max(1.)).max(0.1));
        if self.dsim_mode {
            self.emit_dsim_orbit(cx, true, false);
            self.view.redraw(cx);
        } else {
            self.submit(cx);
        }
    }
    fn reset(&mut self, cx: &mut Cx) {
        if self.dsim_mode && !self.dsim_orbit_supported {
            return;
        }
        self.cancel_zoom();
        if self.dsim_mode {
            self.orbit = self.dsim_default_orbit.clone().unwrap_or_default();
            self.emit_dsim_orbit(cx, true, true);
            self.view.redraw(cx);
            return;
        }
        self.orbit = Orbit::default();
        if let Some(anchor)=self.follow.anchor {
            self.orbit.lookat=std::array::from_fn(|i|anchor[i]+self.orbit.lookat[i]);
        }
        self.submit(cx);
    }
    fn retire(&mut self, cx: &mut Cx) {
        self.display.retire(cx);
        self.view
            .image(cx, ids!(robotics_gpu_frame))
            .set_texture(cx, None);
        self.drag = None;
        self.cancel_zoom();
        self.sent_size = None;
        self.observed_size = None;
        self.size_changed = None;
        self.follow=CameraFollow::default();
        self.bounds=None;
    }
    fn sync_hint(&mut self, cx: &mut Cx) {
        let visible = if self.dsim_mode {
            self.ready && self.dsim_seq > 0
        } else {
            self.ready && self.display.visible && self.display.identity() == Some(&self.identity)
        };
        self.view
            .widget(cx, ids!(robotics_gpu_frame))
            .set_visible(cx, visible);
        let message = if visible {
            String::new()
        } else if let Some(error) = &self.display.error {
            format!(
                "{}: {error}",
                if self.en {
                    "Renderer unavailable"
                } else {
                    "视口不可用"
                }
            )
        } else if !self.ready {
            if self.en {
                "No live loaded-scene observation. Load a scene explicitly."
            } else {
                "尚无已加载场景的真实观测。请先显式加载场景。"
            }
            .into()
        } else {
            format!("{}\n{}", phase_label(&self.display.phase, self.en), if self.en {
                "Sensor observations remain independent."
            } else { "传感器观测独立显示。" })
        };
        self.view
            .label(cx, ids!(robotics_gpu_hint))
            .set_text(cx, &message);
    }
    fn tick(&mut self, cx: &mut Cx) {
        if self.dsim_mode {
            self.flush_dirty_orbit(cx, false);
            self.sync_hint(cx);
            return;
        }
        if !self.active || !self.ready || !self.identity.is_object() {
            if self.display.identity().is_some() {
                self.retire(cx);
            }
            self.sync_hint(cx);
            return;
        }
        let rect = self.view.area().clipped_rect(cx);
        let Some(size) = normalized_viewport_size(rect.size.x, rect.size.y) else {
            self.display.set_phase(&self.identity, "waiting_layout");
            self.sync_hint(cx);
            return;
        };
        if self.observed_size != Some(size) {
            self.observed_size = Some(size);
            self.size_changed = Some(Instant::now());
        }
        let stable = self
            .size_changed
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(200));
        if !stable && self.sent_size.is_none() {
            if self.display.identity().is_none() {
                self.display.set_phase(&self.identity, "settling_size");
                self.sync_hint(cx);
            }
            return;
        }
        let size = if stable {
            size
        } else {
            self.sent_size.unwrap_or(size)
        };
        let camera = self.camera();
        if let Some(texture) = self
            .display
            .update(cx, &self.identity, size, camera, self.owner)
        {
            self.sent_size = Some(size);
            self.view
                .image(cx, ids!(robotics_gpu_frame))
                .set_texture(cx, Some(texture));
            self.view.redraw(cx);
        }
        self.sync_hint(cx);
    }
    fn advance_zoom(&mut self, cx: &mut Cx) {
        self.zoom_frame = NextFrame::default();
        if !self.ready || !self.active {
            self.cancel_zoom();
            return;
        }
        let Some(tween) = &mut self.zoom else { return };
        let (distance, settled) = tween.sample(Instant::now());
        self.orbit.distance = distance;
        if settled {
            self.zoom = None;
            if self.dsim_mode {
                self.emit_dsim_orbit(cx, true, false);
                self.view.redraw(cx);
                return;
            }
        } else {
            self.zoom_frame = cx.new_next_frame();
        }
        self.submit(cx);
    }
}
impl Widget for RoboticsViewport {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if matches!(event, Event::Signal | Event::Timer(_)) {
            self.tick(cx);
        }
        if self.zoom_frame.is_event(event).is_some() {
            self.advance_zoom(cx);
        }
        if self.dsim_orbit_flush_frame.is_event(event).is_some() {
            self.dsim_orbit_flush_frame = NextFrame::default();
            self.flush_dirty_orbit(cx, false);
        }
        if matches!(event, Event::WindowLostFocus(_) | Event::FingerCancel(_)) {
            self.drag = None;
            self.cancel_zoom();
            self.flush_dirty_orbit(cx, true);
        }
        let area = self.view.area();
        let height = area.rect(cx).size.y.max(1.);
        let can_orbit = self.orbit_interactive();
        match event.hits(cx, area) {
            Hit::FingerDown(fe) if can_orbit => {
                self.cancel_zoom();
                cx.set_key_focus(area);
                if fe.tap_count == 2 && fe.is_primary_hit() {
                    self.fit(cx);
                } else {
                    let pan = fe.modifiers.shift
                        || fe.modifiers.control
                        || fe.modifiers.logo
                        || fe.mouse_button().is_some_and(|b| b.is_secondary());
                    self.drag = Some((fe.digit_id.0, fe.abs, pan));
                }
            }
            Hit::FingerMove(fe) => {
                if let Some((digit, previous, pan)) = self.drag {
                    if digit == fe.digit_id.0 {
                        let delta = fe.abs - previous;
                        self.drag = Some((digit, fe.abs, pan));
                        if pan {
                            self.orbit.pan(delta.x, delta.y, height);
                        } else {
                            self.orbit.rotate(delta.x, delta.y, height);
                        }
                        self.submit(cx);
                    }
                }
            }
            Hit::FingerUp(fe) => {
                if self
                    .drag
                    .as_ref()
                    .is_some_and(|(digit, _, _)| *digit == fe.digit_id.0)
                {
                    self.drag = None;
                    self.flush_dirty_orbit(cx, true);
                }
            }
            Hit::FingerScroll(fe) if can_orbit => {
                if let Event::Scroll(scroll) = event {
                    scroll.handled_x.set(true);
                    scroll.handled_y.set(true);
                }
                if fe.modifiers.shift {
                    self.cancel_zoom();
                    self.orbit.pan(fe.scroll.x, fe.scroll.y, height);
                    self.submit(cx);
                } else if fe.scroll.y.is_finite() && fe.scroll.y != 0. {
                    let now = Instant::now();
                    if let Some(tween) = &mut self.zoom {
                        tween.sample(now);
                    }
                    self.zoom
                        .get_or_insert_with(|| ZoomTween::new(self.orbit.distance, now))
                        .retarget(fe.scroll.y);
                    if self.zoom_frame == NextFrame::default() {
                        self.zoom_frame = cx.new_next_frame();
                    }
                }
            }
            Hit::FingerPinch(fe) if can_orbit => {
                self.cancel_zoom();
                self.orbit.pinch(fe.scale);
                self.submit(cx);
            }
            Hit::FingerHoverIn(_) | Hit::FingerHoverOver(_) => cx.set_cursor(if can_orbit {
                MouseCursor::Grab
            } else {
                MouseCursor::Default
            }),
            Hit::KeyDown(key) if can_orbit => match key.key_code {
                KeyCode::KeyF => self.fit(cx),
                KeyCode::KeyR => self.reset(cx),
                KeyCode::Escape => {
                    self.drag = None;
                    self.cancel_zoom();
                    self.flush_dirty_orbit(cx, true);
                }
                _ => {}
            },
            _ => {}
        }
        self.view.handle_event(cx, event, scope);
    }
    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.display.draw(cx, &mut self.display_copy);
        self.view.draw_walk(cx, scope, walk)
    }
}
impl RoboticsViewportRef {
    pub fn sync_snapshot(
        &self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        lab: Lab,
        light: bool,
        en: bool,
    ) {
        let Some(mut viewport) = self.borrow_mut() else {
            return;
        };
        let was_dsim_mode = viewport.dsim_mode;
        if was_dsim_mode {
            viewport.retire(cx);
            viewport.identity = Value::Null;
        }
        viewport.dsim_mode = false;
        viewport.dsim_orbit_supported = false;
        viewport.dsim_seq = 0;
        viewport.dsim_backend_key.clear();
        viewport.dsim_default_orbit = None;
        viewport.dsim_orbit_dirty = false;
        viewport.dsim_orbit_flush_frame = NextFrame::default();
        viewport.pending_dsim_command = None;
        let identity = s
            .latest_frame
            .as_ref()
            .map(|f| f.scene["gpu_identity"].clone())
            .unwrap_or(Value::Null);
        let ready = s.loaded_scene.is_some() && identity.is_object();
        if identity != viewport.identity {
            viewport.retire(cx);
            viewport.identity = identity;
            viewport.orbit = s
                .latest_frame
                .as_ref()
                .and_then(|frame| {
                    Orbit::read(&frame.scene["snapshot"]["renderer"]["overview_default_view"])
                })
                .unwrap_or_default();
        }
        viewport.ready = ready;
        viewport.active = true;
        viewport.owner = match lab {
            Lab::Training | Lab::Scene => PresentationOwner::Training,
            Lab::Assembly => PresentationOwner::Assembly,
        };
        if viewport.light != light {
            viewport.light = light;
            let value = if light { 1.0 } else { 0.0 };
            script_apply_eval!(cx,viewport.view,{draw_bg+:{light:#(value)}});
        }
        viewport.en = en;
        let overview=s.latest_frame.as_ref().map(|frame|frame.scene["snapshot"]["overview_view"].clone()).unwrap_or(Value::Null);
        let identity=viewport.identity.clone();
        let RoboticsViewport {follow,orbit,..}=&mut *viewport;
        follow.sync(&identity,&overview,orbit);
        if let Some(frame) = &s.latest_frame {
            let center = frame.scene["snapshot"]["overview_bounds"]["center"].as_array();
            let radius = frame.scene["snapshot"]["overview_bounds"]["radius"].as_f64();
            if let (Some(center), Some(radius)) = (center, radius) {
                if center.len() == 3 {
                    if let (Some(x), Some(y), Some(z)) =
                        (center[0].as_f64(), center[1].as_f64(), center[2].as_f64())
                    {
                        if radius.is_finite() && radius > 0. {
                            viewport.bounds = Some(([x, y, z], radius));
                        }
                    }
                }
            }
        }
        viewport.tick(cx);
    }
    #[allow(clippy::too_many_arguments)]
    pub fn sync_dsim_preview(
        &self,
        cx: &mut Cx,
        preview: Option<&NexusPreview>,
        default_orbit: Option<DsimOrbitState>,
        active_orbit: Option<DsimOrbitState>,
        orbit_supported: bool,
        light: bool,
        en: bool,
        backend_id: &str,
    ) {
        let Some(mut viewport) = self.borrow_mut() else {
            return;
        };
        let was_dsim_mode = viewport.dsim_mode;
        if viewport.display.identity().is_some() || !was_dsim_mode {
            viewport.retire(cx);
            viewport.identity = Value::Null;
        }
        if viewport.light != light {
            viewport.light = light;
            let value = if light { 1.0 } else { 0.0 };
            script_apply_eval!(cx,viewport.view,{draw_bg+:{light:#(value)}});
        }
        viewport.en = en;
        viewport.dsim_mode = true;
        viewport.dsim_orbit_supported = orbit_supported;
        viewport.active = true;
        let backend_changed = viewport.dsim_backend_key != backend_id;
        if !was_dsim_mode
            || backend_changed
            || (viewport.dsim_default_orbit.is_none() && default_orbit.is_some())
        {
            viewport.dsim_backend_key = backend_id.to_string();
            if let Some(d) = default_orbit {
                let def_candidate = Orbit {
                    azimuth: d.azimuth,
                    elevation: d.elevation,
                    distance: d.distance,
                    lookat: d.lookat,
                }
                .normalized();
                if def_candidate.valid() {
                    viewport.dsim_default_orbit = Some(def_candidate.clone());
                    let act_candidate = active_orbit
                        .map(|a| {
                            Orbit {
                                azimuth: a.azimuth,
                                elevation: a.elevation,
                                distance: a.distance,
                                lookat: a.lookat,
                            }
                            .normalized()
                        })
                        .filter(|o| o.valid())
                        .unwrap_or(def_candidate);
                    viewport.orbit = act_candidate;
                    viewport.bounds = Some((d.lookat, 0.9));
                } else {
                    viewport.dsim_default_orbit = None;
                    viewport.orbit = Orbit::default();
                    viewport.bounds = Some(([0.0, 0.0, 0.85], 0.9));
                }
            } else {
                viewport.dsim_default_orbit = None;
                viewport.orbit = Orbit::default();
                viewport.bounds = Some(([0.0, 0.0, 0.85], 0.9));
            }
        }
        let valid_preview = preview.filter(|p| {
            p.width > 0
                && p.height > 0
                && (p.width as usize)
                    .checked_mul(p.height as usize)
                    .and_then(|px| px.checked_mul(3))
                    == Some(p.rgb.len())
        });
        if let Some(p) = valid_preview {
            viewport.ready = true;
            if viewport.dsim_seq != p.sequence {
                let bgra = rgb8_to_bgra_u32(&p.rgb);
                let texture = Texture::new_with_format(
                    cx,
                    TextureFormat::VecBGRAu8_32 {
                        data: Some(bgra),
                        width: p.width as usize,
                        height: p.height as usize,
                        updated: TextureUpdated::Full,
                    },
                );
                viewport
                    .view
                    .image(cx, ids!(robotics_gpu_frame))
                    .set_texture(cx, Some(texture));
                viewport.dsim_seq = p.sequence;
                viewport.view.redraw(cx);
            }
        } else {
            viewport.ready = false;
            viewport.dsim_seq = 0;
            viewport
                .view
                .image(cx, ids!(robotics_gpu_frame))
                .set_texture(cx, None);
        }
        viewport.sync_hint(cx);
    }
    /// Release GPU texture while preserving DSIM orbit state across layout toggles (e.g. compare/single view).
    pub fn pause_dsim_preview(&self, cx: &mut Cx) {
        if let Some(mut viewport) = self.borrow_mut() {
            viewport.active = false;
            viewport.ready = false;
            viewport.dsim_seq = 0;
            viewport.drag = None;
            viewport.cancel_zoom();
            viewport
                .view
                .image(cx, ids!(robotics_gpu_frame))
                .set_texture(cx, None);
        }
    }
    pub fn take_pending_dsim_orbit(&self) -> Option<DsimOrbitCommand> {
        self.borrow_mut()?.pending_dsim_command.take()
    }
    pub fn release(&self, cx: &mut Cx) {
        if let Some(mut viewport) = self.borrow_mut() {
            viewport.active = false;
            viewport.retire(cx);
            viewport.identity = Value::Null;
            viewport.ready = false;
            viewport.dsim_mode = false;
            viewport.dsim_orbit_supported = false;
            viewport.dsim_seq = 0;
            viewport.dsim_backend_key.clear();
            viewport.dsim_default_orbit = None;
            viewport.dsim_orbit_dirty = false;
            viewport.dsim_orbit_flush_frame = NextFrame::default();
            viewport.pending_dsim_command = None;
        }
    }
    pub fn fit(&self, cx: &mut Cx) {
        if let Some(mut viewport) = self.borrow_mut() {
            viewport.fit(cx);
        }
    }
    pub fn reset(&self, cx: &mut Cx) {
        if let Some(mut viewport) = self.borrow_mut() {
            viewport.reset(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn follow_view(anchor:[f64;3])->Value {
        json!({"follow_available":true,"follow_robot":true,"follow_anchor":anchor,"follow_offset":[0.,0.,0.85]})
    }
    fn near(actual:[f64;3],expected:[f64;3]) {
        for i in 0..3 {assert!((actual[i]-expected[i]).abs()<1e-10,"{actual:?} != {expected:?}");}
    }
    #[test]
    fn rl_fit_emits_offset_and_follows_moving_anchor_without_another_fit() {
        let identity=json!({"workspace":"rl","epoch":7});
        let mut follow=CameraFollow::default();let mut orbit=Orbit::default();
        let anchor=[3.165,-0.852,0.];
        follow.sync(&identity,&follow_view(anchor),&mut orbit);
        orbit.fit([3.193,-0.858,0.85],0.9,1.5);
        let distance=orbit.distance;
        let mut camera=orbit.payload();follow.amend(&orbit,&mut camera);
        let offset=camera_point(&camera["follow_offset"]).unwrap();
        near(offset,[0.028,-0.006,0.85]);
        let moved=[4.165,-0.652,0.];
        follow.sync(&identity,&follow_view(moved),&mut orbit);
        near(orbit.lookat,[4.193,-0.658,0.85]);
        // This is the existing display worker's anchor + offset contract, so
        // its per-frame target also follows between UI snapshot updates.
        near(std::array::from_fn(|i|moved[i]+offset[i]),orbit.lookat);
        assert_eq!(orbit.distance,distance);
    }
    #[test]
    fn manual_pan_offset_survives_follow_updates_orbit_and_zoom_input() {
        let identity=json!({"workspace":"rl","epoch":7});
        let mut follow=CameraFollow::default();let mut orbit=Orbit::default();
        follow.sync(&identity,&follow_view([1.,2.,0.]),&mut orbit);
        orbit.pan(80.,-25.,600.);
        let mut camera=orbit.payload();follow.amend(&orbit,&mut camera);
        let offset=camera_point(&camera["follow_offset"]).unwrap();
        assert_ne!(offset,[0.,0.,0.85]);
        orbit.rotate(15.,8.,600.);orbit.zoom(-100.);
        follow.sync(&identity,&follow_view([3.,5.,0.]),&mut orbit);
        near(orbit.lookat,std::array::from_fn(|i|[3.,5.,0.][i]+offset[i]));
        let mut camera=orbit.payload();follow.amend(&orbit,&mut camera);
        near(camera_point(&camera["follow_offset"]).unwrap(),offset);
        assert!(orbit.valid());
    }
    #[test]
    fn invalid_anchor_or_scene_identity_change_cannot_reuse_previous_follow_state() {
        let mut follow=CameraFollow::default();let mut orbit=Orbit::default();
        let rl=json!({"workspace":"rl","epoch":7});
        follow.sync(&rl,&follow_view([1.,2.,0.]),&mut orbit);
        orbit.pan(20.,5.,600.);let mut camera=orbit.payload();follow.amend(&orbit,&mut camera);
        let manipulation=json!({"workspace":"manipulation","epoch":8});
        let fixed=Orbit{lookat:[0.4,0.1,0.9],..Default::default()};orbit=fixed.clone();
        follow.sync(&manipulation,&follow_view([999.,999.,0.]),&mut orbit);
        let mut camera=orbit.payload();follow.amend(&orbit,&mut camera);
        assert_eq!(camera,fixed.payload());assert!(follow.anchor.is_none());
        let next=json!({"workspace":"rl","epoch":9});
        follow.sync(&next,&follow_view([5.,6.,0.]),&mut orbit);
        near(orbit.lookat,[5.,6.,0.85]);
        for invalid in [json!([1.,2.]),json!([1e12,0.,0.]),json!([null,0.,0.])] {
            let mut view=follow_view([0.,0.,0.]);view["follow_anchor"]=invalid;
            follow.sync(&next,&view,&mut orbit);
            let mut camera=orbit.payload();follow.amend(&orbit,&mut camera);
            assert!(camera.get("follow_offset").is_none());assert!(follow.anchor.is_none());
        }
    }
    #[test]
    fn maximized_viewport_floors_both_axes_instead_of_exceeding_the_renderer_budget() {
        let size = normalized_viewport_size(1864., 1268.).unwrap();
        assert_eq!(size, [1745, 1187]);
        assert!(size[0] * size[1] <= 1920 * 1080);
        assert!(1746 * 1188 > 1920 * 1080); // Actual rejected desktop request.
        assert_eq!(normalized_viewport_size(1280., 960.), Some([1280, 960]));
        assert_eq!(normalized_viewport_size(1920., 1080.), Some([1920, 1080]));
    }
    #[test]
    fn portrait_wide_and_extreme_finite_viewports_stay_inside_slot_and_pixel_limits() {
        for [width, height] in [[1268.,1864.],[3840.,1080.],[1080.,3840.],[2.,2.],
            [2.,100000.],[100000.,2.],[f64::MAX,f64::MAX],[f64::MAX,2.]] {
            let [w,h] = normalized_viewport_size(width,height).unwrap();
            assert!((128..=1920).contains(&w) && (128..=1920).contains(&h));
            assert!(w*h <= 1920*1080, "{width}x{height} -> {w}x{h}");
        }
        assert_eq!(normalized_viewport_size(1268.,1864.), Some([1187,1745]));
        assert_eq!(normalized_viewport_size(3840.,1080.), Some([1920,540]));
        assert_eq!(normalized_viewport_size(2.,100000.), Some([128,1920]));
    }
    #[test]
    fn invalid_or_undrawn_layout_has_no_allocation_size() {
        for value in [f64::NAN,f64::INFINITY,f64::NEG_INFINITY,-10.,0.,1.99] {
            assert_eq!(normalized_viewport_size(value,480.),None);
            assert_eq!(normalized_viewport_size(640.,value),None);
        }
    }
    #[test]
    fn startup_hint_uses_localized_stage_names() {
        assert_eq!(phase_label("prepare_display_device", false), "正在准备窗口显示设备");
        assert_eq!(phase_label("native_load", true), "Loading native renderer");
        assert!(!phase_label("unknown", false).contains("unknown"));
    }
    #[test]
    fn orbit_rejects_nonfinite_or_unbounded_camera_contracts() {
        for value in [
            json!({"azimuth":0.,"elevation":-12.,"distance":0.,"lookat":[0.,0.,0.]}),
            json!({"azimuth":0.,"elevation":90.,"distance":2.,"lookat":[0.,0.,0.]}),
        ] {
            assert!(Orbit::read(&value).is_none());
        }
        assert!(Orbit::read(&Orbit::default().payload()).is_some());
    }
    #[test]
    fn zoom_is_time_based_and_new_input_accumulates_without_jump() {
        let now = Instant::now();
        let mut zoom = ZoomTween::new(2., now);
        zoom.retarget(100.);
        let first = zoom.sample(now + Duration::from_millis(35)).0;
        assert!(first > 2. && first < zoom.target);
        let previous = zoom.target;
        zoom.retarget(100.);
        assert!(zoom.target > previous);
        assert!(zoom.sample(now + Duration::from_millis(70)).0 > first);
    }
}
