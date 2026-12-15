//! Adapted from Nexus display_adapter: shared GPU texture, opaque identity and retirement contract preserved.
//! A shared texture belongs to the window. Pipe IO, child shutdown and GPU
//! waits stay off the event thread. A worker cannot write its next frame until
//! the window consumes the preceding frame notification.
use makepad_widgets::{
    dvec2, vec4, Cx, Cx2d, DrawCachedQuad, Rect, RenderTarget, RenderTargetFormat, SignalToUI,
    Texture,
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc, Condvar, Mutex, Weak,
    },
    thread,
    time::{Duration, Instant},
};

// The console has two widget trees and three independent business owners.
// Keep the global slot reserved until its old child and reader have exited.
static RESERVED: AtomicBool = AtomicBool::new(false);
static PRESENTING: AtomicU8 = AtomicU8::new(0);

struct Reservation;
impl Drop for Reservation {
    fn drop(&mut self) {
        PRESENTING.store(0, Ordering::Release);
        RESERVED.store(false, Ordering::Release);
        SignalToUI::set_ui_signal();
    }
}

#[derive(Default)]
struct Exchange {
    closed: bool,
    reaped: bool,
    error: Option<String>,
    latest: Option<Value>,
    input: u64,
    ack: u64,
    received: u64,
    frame: Option<Value>,
    slot: Option<(u64, [u32; 2])>,
    control: Option<Value>,
    retiring: Option<u64>,
    retired: Option<u64>,
    awaiting_camera: Option<Instant>,
    stale_since: Option<Instant>,
    phase: String,
}
fn startup_phase<'a>(packet: &'a Value, identity: &Value) -> Option<&'a str> {
    if packet["kind"] != "startup_phase" || &packet["identity"] != identity { return None; }
    packet["phase"].as_str().filter(|phase| matches!(*phase,
        "command_received" | "python_imports" | "scene_recipe" | "native_load" |
        "prepare_display_device" | "scene_construct" | "waiting_pose" | "first_render_and_export"))
}

fn log_phase(identity: &Value, phase: &str) {
    makepad_widgets::log!("G1_DISPLAY_PHASE {}", json!({"phase":phase,"identity":identity,
        "completed_ms":crate::viewport::epoch_ms()}));
}
impl Exchange {
    fn next_command(&mut self, opening: bool) -> Option<Value> {
        if opening {
            self.latest.take()
        } else {
            self.control.take().or_else(|| self.latest.take())
        }
    }

    fn accepts_frame(&self, f: &Value, expected: &Value, adapter: &Value) -> bool {
        &f["identity"] == expected
            && self.slot.is_some_and(|(key, size)| {
                f["gpu_slot"] == key && f["width"] == size[0] && f["height"] == size[1]
            })
            && f["frame"] == self.received + 1
            && self.ack == self.received
            && f["input"]
                .as_u64()
                .is_some_and(|n| n > 0 && n <= self.input)
            && f["pose"].as_u64().is_some_and(|n| n > 0)
            && f["sequence"].is_u64()
            && f["sim_time"].as_f64().is_some_and(|v| v.is_finite())
            && f["display_cpu_readback_bytes"] == 0
            && f["adapter_id_kind"]
                == if cfg!(windows) {
                    "dxgi-luid"
                } else {
                    "metal-registry-id"
                }
            && f["adapter_id"]
                .as_array()
                .is_some_and(|v| v.len() == 2 && v.iter().all(Value::is_i64))
            && (adapter.is_null() || adapter == &f["adapter_id"])
    }
}
type ExchangeChannel = (Mutex<Exchange>, Condvar);
type Shared = Arc<ExchangeChannel>;
static ACTIVE_WORKER: Mutex<Weak<ExchangeChannel>> = Mutex::new(Weak::new());

/// Makepad emits Shutdown after its last window closes. The event loop will
/// return immediately afterward; allow the existing reaper its bounded grace.
pub fn shutdown() {
    if let Some(shared) = ACTIVE_WORKER.lock().unwrap().upgrade() {
        close_and_wait(&shared);
    }
}

fn close_and_wait(shared: &Shared) {
    let mut state = shared.0.lock().unwrap();
    state.closed = true;
    shared.1.notify_all();
    let _guard = shared
        .1
        .wait_timeout_while(state, Duration::from_millis(3250), |s| !s.reaped)
        .unwrap();
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    fn startup_packets_are_identity_bound_and_do_not_advance_frame_protocol() {
        let identity = json!({"epoch":3,"pid":42});
        let state = Exchange { input:1, slot:Some((15,[640,480])), ..Default::default() };
        for phase in ["command_received", "python_imports", "scene_recipe", "native_load",
            "prepare_display_device", "scene_construct", "waiting_pose", "first_render_and_export"] {
            let packet = json!({"kind":"startup_phase","phase":phase,"identity":identity});
            assert_eq!(startup_phase(&packet, &identity), Some(phase));
            assert!(!state.accepts_frame(&packet, &identity, &Value::Null));
            assert!(startup_phase(&packet, &json!({"epoch":4,"pid":42})).is_none());
        }
        assert_eq!(state.received, 0);
        assert_eq!(state.ack, 0);
        for invalid in [json!({"kind":"startup_phase","phase":"arbitrary","identity":identity}),
            json!({"kind":"frame","phase":"native_load","identity":identity})] {
            assert!(startup_phase(&invalid, &identity).is_none());
        }
        let frame = json!({"identity":identity,"gpu_slot":15,"width":640,"height":480,"frame":1,"input":1,"pose":1,"sequence":0,"sim_time":0.,"adapter_id":[12,0],"display_cpu_readback_bytes":0,"adapter_id_kind":if cfg!(windows){"dxgi-luid"}else{"metal-registry-id"}});
        assert!(state.accepts_frame(&frame, &identity, &Value::Null));
    }
    #[test]
    fn late_export_from_previous_scene_cannot_advance_current_renderer() {
        let previous = json!({"pid":42,"epoch":1,"recipe_path":"old"});
        let current = json!({"pid":42,"epoch":2,"recipe_path":"current"});
        let state = Exchange {
            input: 1,
            slot: Some((15, [640, 480])),
            ..Default::default()
        };
        let mut frame = json!({"identity":previous,"gpu_slot":15,"width":640,"height":480,"frame":1,"input":1,"pose":1,"sequence":0,"sim_time":0.,"adapter_id":[12,0],"display_cpu_readback_bytes":0,"adapter_id_kind":if cfg!(windows){"dxgi-luid"}else{"metal-registry-id"}});
        assert!(!state.accepts_frame(&frame, &current, &json!([12, 0])));
        frame["identity"] = current.clone();
        assert!(state.accepts_frame(&frame, &current, &json!([12, 0])));
    }
}

fn complete(shared: &Shared, result: Result<(), String>) {
    let mut state = shared.0.lock().unwrap();
    state.reaped = true;
    if !state.closed {
        if let Err(error) = result {
            state.error = Some(error);
            SignalToUI::set_ui_signal();
        }
    }
    shared.1.notify_all();
}

struct Output {
    identity: Value,
    size: [u32; 2],
    texture: Option<Texture>,
    reservation: Arc<Reservation>,
    started: bool,
    key: Option<u64>,
    last_camera: Value,
    created: Instant,
    shared: Shared,
    copy: Option<RenderTarget>,
    copy_pending: Option<u64>,
    copy_drawn: Option<(u64, u64, Option<u64>)>,
    draw_trace: Option<(u64, f64)>,
}

impl Drop for Output {
    fn drop(&mut self) {
        let mut state = self.shared.0.lock().unwrap();
        state.closed = true;
        drop(state);
        self.shared.1.notify_all();
    }
}

#[derive(Default)]
pub struct DisplayAdapter {
    output: Option<Output>,
    retry: Option<Instant>,
    trace_request: Option<(Value, Instant)>,
    pub visible: bool,
    pub error: Option<String>,
    pub phase: String,
}

impl DisplayAdapter {
    pub fn set_phase(&mut self, identity: &Value, phase: &str) {
        if self.phase != phase {
            self.phase = phase.into();
            log_phase(identity, phase);
        }
    }
    pub fn identity(&self) -> Option<&Value> {
        self.output.as_ref().map(|output| &output.identity)
    }
    pub fn retire(&mut self, cx: &mut Cx) {
        if self.visible {
            PRESENTING.store(0, Ordering::Release);
        }
        if let Some(mut output) = self.output.take() {
            if self.trace_request.is_some() {
                eprintln!(
                    "G1_DISPLAY_PHASE {}",
                    json!({"phase":"identity_retire","identity":output.identity,
                    "completed_ms":crate::viewport::epoch_ms()})
                );
            }
            if let Some(copy) = &mut output.copy {
                copy.release(cx);
            }
        }
        self.visible = false;
        self.error = None;
    }

    pub fn camera(&mut self, camera: Value) {
        let Some(output) = &mut self.output else {
            return;
        };
        if camera == output.last_camera {
            return;
        }
        output.last_camera = camera.clone();
        let mut state = output.shared.0.lock().unwrap();
        state.input += 1;
        state.awaiting_camera.get_or_insert_with(Instant::now);
        state.latest = Some(
            json!({"input":state.input, "input_ms":crate::viewport::epoch_ms(), "camera":camera}),
        );
        output.shared.1.notify_all();
    }

    pub fn update(
        &mut self,
        cx: &mut Cx,
        identity: &Value,
        size: [u32; 2],
        camera: Value,
        workspace: crate::viewport::PresentationOwner,
    ) -> Option<Texture> {
        if self
            .output
            .as_ref()
            .is_some_and(|s| s.identity != *identity)
        {
            self.retire(cx);
        }
        if self.output.is_none() {
            if renderer_paths().is_none() {
                self.error=Some("Studio renderer environment is unavailable (.venv-robotics / tools/studio_robotics_display.py)".into());
                return None;
            }
            if std::env::var("G1_TRACE_DISPLAY_STARTUP").as_deref() == Ok("1")
                && self
                    .trace_request
                    .as_ref()
                    .is_none_or(|(old, _)| old != identity)
            {
                self.trace_request = Some((identity.clone(), Instant::now()));
                eprintln!(
                    "G1_DISPLAY_PHASE {}",
                    json!({"phase":"identity_requested","identity":identity,
                    "completed_ms":crate::viewport::epoch_ms(),"previous_worker_reserved":RESERVED.load(Ordering::Acquire)})
                );
            }
            if self.retry.is_some_and(|t| Instant::now() < t)
                || RESERVED
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
            {
                self.set_phase(identity, "waiting_reservation");
                return None;
            }
            self.set_phase(identity, "reserved");
            self.error = None;
            if let Some((_, start)) = &self.trace_request {
                eprintln!(
                    "G1_DISPLAY_PHASE {}",
                    json!({"phase":"reserved","identity":identity,
                    "completed_ms":crate::viewport::epoch_ms(),"elapsed_ms":start.elapsed().as_secs_f64()*1000.})
                );
            }
            self.output = Some(Output {
                identity: identity.clone(),
                size,
                texture: None,
                reservation: Arc::new(Reservation),
                started: false,
                key: None,
                last_camera: Value::Null,
                created: Instant::now(),
                shared: Default::default(),
                copy: None,
                copy_pending: None,
                copy_drawn: None,
                draw_trace: None,
            });
        }
        self.camera(camera);
        let output = self.output.as_mut()?;
        {
            let mut state = output.shared.0.lock().unwrap();
            if !state.phase.is_empty() { self.phase.clone_from(&state.phase); }
            if let Some(error) = state.error.take() {
                drop(state);
                return self.fail(cx, &error);
            }
            if let Some(since) = state.stale_since {
                self.visible = false;
                PRESENTING.store(0, Ordering::Release);
                if since.elapsed() > Duration::from_secs(5) {
                    drop(state);
                    return self.fail(cx, "Backend retired the current display identity");
                }
                return None;
            }
            if state.awaiting_camera.is_some_and(|since| {
                since.elapsed() > Duration::from_secs(if state.received == 0 { 45 } else { 5 })
            }) {
                drop(state);
                return self.fail(cx, "Display worker camera frame timed out");
            }
            if state.retiring.is_some() {
                if state.retired != state.retiring {
                    let limit = Duration::from_secs(if state.received == 0 { 45 } else { 5 });
                    if output.created.elapsed() > limit {
                        drop(state);
                        return self.fail(cx, "Display slot retirement timed out");
                    }
                    return None;
                }
                state.retired = None;
                state.retiring = None;
                eprintln!(
                    "G1_GPU_SLOT_RETIRED {}",
                    json!({"slot":output.key,"size":output.size,"identity":identity})
                );
                output.key = None;
                output.texture = None;
                output.size = size;
                if let Some(mut copy) = output.copy.take() {
                    copy.release(cx);
                }
                output.copy_pending = None;
                output.copy_drawn = None;
            }
            if size != output.size {
                if let Some(key) = output.key {
                    state.retiring = Some(key);
                    state.control = Some(json!({"retire":key}));
                    output.created = Instant::now();
                    output.shared.1.notify_all();
                    self.visible = false;
                    PRESENTING.store(0, Ordering::Release);
                    return None;
                }
                output.texture = None;
                output.size = size;
            }
        }
        if output.texture.is_none() {
            let texture = cx.create_shared_texture(size[0] as usize, size[1] as usize);
            texture.set_natural_size(cx, Some((size[0] as usize, size[1] as usize)));
            output.texture = Some(texture);
            output.created = Instant::now();
            cx.redraw_all();
        }
        if output.key.is_none() {
            match cx.shared_texture_handle(output.texture.as_ref()?) {
                Some(key) if key != 0 => {
                    output.key = Some(key);
                    eprintln!(
                        "G1_GPU_SLOT_OPEN {}",
                        json!({"slot":key,"size":size,"identity":identity,"opened_ms":crate::viewport::epoch_ms()})
                    );
                    output.shared.0.lock().unwrap().slot = Some((key, size));
                    self.phase = "slot_exported".into();
                    log_phase(identity, &self.phase);
                    if !output.started {
                        output.started = true;
                        let reservation = output.reservation.clone();
                        let shared = output.shared.clone();
                        let identity = identity.clone();
                        *ACTIVE_WORKER.lock().unwrap() = Arc::downgrade(&shared);
                        thread::spawn(move || {
                            let _reservation = reservation;
                            complete(&shared, run(&shared, &identity, size, key));
                        });
                    } else {
                        output.shared.0.lock().unwrap().control =
                            Some(json!({"slot":key,"size":size}));
                        output.shared.1.notify_all();
                    }
                }
                None if output.created.elapsed() < Duration::from_secs(5) => {
                    if self.phase != "waiting_texture_handle" {
                        self.phase = "waiting_texture_handle".into();
                        log_phase(identity, &self.phase);
                    }
                    return None;
                },
                _ => return self.fail(cx, "Window texture export failed"),
            }
        }
        let mut state = output.shared.0.lock().unwrap();
        if let Some(error) = state.error.take() {
            drop(state);
            return self.fail(cx, &error);
        }
        if let Some((frame, before, saved)) = output.copy_drawn {
            let submitted = saved.unwrap_or_else(|| cx.frame_submission_serial());
            if submitted > before {
                output.copy_drawn = Some((frame, before, Some(submitted)));
            }
            if submitted > before
                && cx.frame_completion_serial() >= submitted
                && output.copy.as_ref()?.texture.gpu_drawn(cx)
            {
                output.copy_drawn = None;
                if cx.frames_partial(before + 1, submitted) {
                    output.copy_pending = Some(frame);
                    cx.redraw_all();
                } else {
                    state.ack = frame;
                    output.shared.1.notify_all();
                }
            }
        }
        let mut frame = state.frame.take()?;
        let number = frame["frame"].as_u64()?;
        let texture = if cfg!(target_os = "macos") {
            // An IOSurface has no D3D11 keyed mutex. A one-time local GPU
            // copy lets unrelated window repaints sample an immutable image
            // after the writer receives its acknowledgement.
            output.copy_pending = Some(number);
            let copy = output
                .copy
                .get_or_insert_with(|| RenderTarget::new(cx, "Nexus completed overview"));
            copy.ensure_kept(cx, (size[0], size[1]), RenderTargetFormat::Bgra8);
            copy.texture.clone()
        } else {
            state.ack = number;
            output.shared.1.notify_all();
            output.texture.as_ref()?.clone()
        };
        if !self.visible || crate::viewport::trace_enabled() {
            frame["ui_received_ms"] = json!(crate::viewport::epoch_ms());
            frame["window_presents"] =
                json!(makepad_widgets::makepad_platform::frame_trace::presented_frames());
            frame["ui_gpu_completed_serial"] = json!(cx.frame_completed_serial());
            output.draw_trace = Some((number, frame["input_ms"].as_f64()?));
            eprintln!("G1_GPU_WINDOW_FRAME {frame}");
        }
        PRESENTING.store(workspace.index() as u8 + 1, Ordering::Release);
        self.visible = true;
        self.error = None;
        state.phase = "presenting".into();
        if self.phase != "presenting" {
            self.phase = "presenting".into();
            log_phase(identity, &self.phase);
        }
        Some(texture)
    }

    pub fn draw(&mut self, cx: &mut Cx2d, quad: &mut DrawCachedQuad) {
        let Some(output) = &mut self.output else {
            return;
        };
        if let Some(frame) = output.copy_pending.take() {
            if let (Some(texture), Some(copy)) = (&output.texture, &mut output.copy) {
                let size = output.size;
                let before = cx.frame_submission_serial();
                copy.begin(cx, vec4(0., 0., 0., 1.));
                quad.draw_vars.set_texture(0, texture);
                quad.draw_abs(
                    cx,
                    Rect {
                        pos: dvec2(0., 0.),
                        size: dvec2(size[0] as f64, size[1] as f64),
                    },
                );
                copy.end(cx);
                quad.draw_vars.empty_texture(0);
                output.copy_drawn = Some((frame, before, None));
            }
        }
        if let Some((frame, input)) = output.draw_trace.take() {
            eprintln!(
                "G1_GPU_WINDOW_DRAW {}",
                json!({"frame":frame,"slot":output.key,"identity":output.identity,"input_ms":input,
                "ui_draw_ms":crate::viewport::epoch_ms(),"gpu_completed_serial":cx.frame_completed_serial(),
                "window_presents":makepad_widgets::makepad_platform::frame_trace::presented_frames()})
            );
        }
    }

    fn fail(&mut self, cx: &mut Cx, error: &str) -> Option<Texture> {
        if let Some(output) = &self.output {
            makepad_widgets::log!("G1_DISPLAY_FAILURE {}", json!({"phase":self.phase,"identity":output.identity,"error":error}));
        }
        eprintln!("G1_GPU_WINDOW_FAILURE {error}");
        self.retire(cx);
        self.error = Some(error.to_owned());
        self.retry = Some(Instant::now() + Duration::from_secs(5));
        None
    }
}

fn renderer_paths() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let python = std::env::var_os("DOROBOT_ROBOTICS_DISPLAY_PYTHON")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            root.join(if cfg!(windows) {
                ".venv-robotics/Scripts/python.exe"
            } else {
                ".venv-robotics/bin/python"
            })
        });
    let script = std::env::var_os("DOROBOT_ROBOTICS_DISPLAY_WORKER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("tools/studio_robotics_display.py"));
    (python.is_file() && script.is_file()).then_some((python, script))
}
fn run(shared: &Shared, identity: &Value, size: [u32; 2], key: u64) -> Result<(), String> {
    let (python, script) = renderer_paths().ok_or("Studio renderer environment is unavailable")?;
    let mut command = Command::new(python);
    command.arg("-u").arg(script);
    supervise(shared, identity, size, key, command)
}

fn supervise(
    shared: &Shared,
    identity: &Value,
    size: [u32; 2],
    key: u64,
    mut command: Command,
) -> Result<(), String> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if shared.0.lock().unwrap().closed {
        return Ok(());
    }
    #[cfg(windows)]
    let job = crate::display_job::WorkerJob::create(key).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.env("NEXUS_DISPLAY_JOB", &job.name);
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let startup = Instant::now();
    let trace = std::env::var("G1_TRACE_DISPLAY_STARTUP").as_deref() == Ok("1");
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    {
        shared.0.lock().unwrap().phase = "worker_started".into();
        log_phase(identity, "worker_started");
        SignalToUI::set_ui_signal();
    }
    if trace {
        eprintln!(
            "G1_DISPLAY_PHASE {}",
            json!({"phase":"spawn","pid":child.id(),"identity":identity,
        "completed_ms":crate::viewport::epoch_ms(),"elapsed_ms":startup.elapsed().as_secs_f64()*1000.})
        );
    }
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let reader_state = shared.clone();
    let expected = identity.clone();
    let reader = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut adapter = Value::Null;
        loop {
            let mut line = String::new();
            let result = reader.by_ref().take(8193).read_line(&mut line);
            let valid = result.is_ok_and(|n| n > 0 && n <= 8192 && line.ends_with('\n'));
            let packet = valid
                .then(|| serde_json::from_str::<Value>(&line).ok())
                .flatten();
            let mut state = reader_state.0.lock().unwrap();
            if state.closed {
                break;
            }
            if let Some(phase) = packet.as_ref().and_then(|p| startup_phase(p, &expected)) {
                if state.phase != phase {
                    state.phase = phase.into();
                    log_phase(&expected, phase);
                    SignalToUI::set_ui_signal();
                }
                continue;
            }
            if let Some(detail) = packet
                .as_ref()
                .filter(|v| v["ended"] == "failure" && v["identity"] == expected)
                .and_then(|v| v["detail"].as_str())
                .filter(|s| !s.is_empty() && s.len() <= 2048)
            {
                state.error = Some(detail.to_owned());
                reader_state.1.notify_all();
                SignalToUI::set_ui_signal();
                break;
            }
            if packet
                .as_ref()
                .is_some_and(|v| v["ended"] == "stale_epoch" && v["identity"] == expected)
            {
                state.stale_since = Some(Instant::now());
                state.frame = None;
                reader_state.1.notify_all();
                SignalToUI::set_ui_signal();
                break;
            }
            if let Some(key) = packet.as_ref().and_then(|v| v["retired"].as_u64()) {
                if state.retiring == Some(key) && packet.as_ref().unwrap()["identity"] == expected {
                    state.retired = Some(key);
                    state.frame = None;
                    state.slot = None;
                    state.ack = state.received;
                    reader_state.1.notify_all();
                    SignalToUI::set_ui_signal();
                    continue;
                }
            }
            if let Some(frame) = packet.filter(|f| state.accepts_frame(f, &expected, &adapter)) {
                adapter = frame["adapter_id"].clone();
                state.received += 1;
                state.awaiting_camera =
                    (frame["input"].as_u64() != Some(state.input)).then(Instant::now);
                state.frame = Some(frame);
                SignalToUI::set_ui_signal();
            } else {
                state.error = Some("Display worker exited or returned an invalid frame".into());
                reader_state.1.notify_all();
                SignalToUI::set_ui_signal();
                break;
            }
        }
    });
    let result = (|| -> Result<(), String> {
        let started = Instant::now();
        let mut last_ack = 0;
        let mut opening = true;
        loop {
            let mut state = shared.0.lock().unwrap();
            if state.closed || state.error.is_some() || state.stale_since.is_some() {
                break;
            }
            if state.received == 0 && started.elapsed() > Duration::from_secs(45) {
                return Err("Display worker first frame timed out".into());
            }
            let mut message = state.next_command(opening).unwrap_or(Value::Null);
            if last_ack != state.ack {
                last_ack = state.ack;
                message["ack"] = json!(last_ack);
            }
            if message.is_null() {
                drop(
                    shared
                        .1
                        .wait_timeout(state, Duration::from_millis(250))
                        .unwrap(),
                );
                continue;
            }
            if opening {
                if trace {
                    eprintln!(
                        "G1_DISPLAY_PHASE {}",
                        json!({"phase":"first_command","pid":child.id(),"identity":identity,
                    "completed_ms":crate::viewport::epoch_ms(),"elapsed_ms":startup.elapsed().as_secs_f64()*1000.})
                    );
                }
                message["pid"] = json!(std::process::id());
                message["startup_phase_protocol"] = json!(1);
                message["identity"] = identity.clone();
                message["slot"] = json!(key);
                message["size"] = json!(size);
                opening = false;
            }
            drop(state);
            writeln!(stdin, "{message}").map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    drop(stdin);
    // The real interpreter owns the pipe. Keep its Windows Job handle alive
    // while EOF can close the HTTP reader, release the renderer and exit.
    let cleanup_started = Instant::now();
    let deadline = cleanup_started + Duration::from_secs(2);
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let forced = status.is_none();
    #[cfg(windows)]
    let reaped = if forced {
        job.terminate_and_wait()
    } else {
        Ok(())
    };
    #[cfg(windows)]
    drop(job);
    if forced {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|error| error.to_string());
    let _ = reader.join();
    eprintln!(
        "G1_GPU_WORKER_EXIT {}",
        json!({"pid":child.id(),"identity":identity,"status":status.as_ref().ok().and_then(|s|s.code()),
               "forced":forced,"cleanup_ms":cleanup_started.elapsed().as_secs_f64()*1000.})
    );
    #[cfg(windows)]
    reaped.map_err(|error| error.to_string())?;
    let state = shared.0.lock().unwrap();
    if !state.closed && !status?.success() {
        return Err(state
            .error
            .clone()
            .unwrap_or_else(|| "Display worker terminated unsuccessfully".into()));
    }
    result
}
