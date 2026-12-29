//! Real-protocol in-process loopback host for zero-hardware simulation orchestration.
//!
//! Runs:
//! 1. A real `tungstenite` WebSocket `robot-exec/1` ARP Gateway on `127.0.0.1:0`.
//! 2. A real Zenoh `1.10.2` peer session on `tcp/127.0.0.1:<port>` hosting:
//!    - A simulated Robot Gate answering `robot/{robot_id}/cmd/request` and publishing
//!      `robot/{robot_id}/state`.
//!    - A simulated Onboard Recorder subscribing to `dorobot/{device_id}/recorder/cmd`,
//!      `telemetry/action_joint`, `telemetry/xr_gesture`, `telemetry/tracking_status`,
//!      publishing `recorder/status` + `telemetry/joint_state`, and writing valid
//!      LeRobot v3 datasets (info.json, tasks.jsonl, episodes.jsonl, Parquet).

use super::{profile_control_spec, SimVrPose, UnifiedOrchError};
use dorobot_studio_core::{
    api::nexus::NexusPreview,
    arp_backend::GET_CAPABILITIES,
    guided_session::{
        action_joint_topic, joint_state_topic, recorder_command_topic, recorder_status_topic,
        tracking_status_topic, xr_gesture_topic, JointTelemetry, RecorderCmd, RecorderState,
        RecorderStatus, SafetyState, TrackingState, TrackingStatus, XrGestureEvent,
    },
    robot_state::robot_state_topic,
};
use arrow_array::{
    builder::{BinaryBuilder, Float32Builder, ListBuilder, StringBuilder, StructBuilder},
    Array, Float64Array, Int64Array, RecordBatch, StringArray,
};
use arrow_schema::{DataType, Field, Fields, Schema};
use chrono::{SecondsFormat, Utc};
use parquet::{
    arrow::{arrow_reader::ParquetRecordBatchReaderBuilder, ArrowWriter},
    file::properties::WriterProperties,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs::{self, File},
    io::{ErrorKind, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tungstenite::{
    handshake::server::{ErrorResponse, Request, Response},
    http::{Response as HttpResponse, StatusCode},
    Message,
};
use zenoh::{handlers::RingChannel, Wait};

const SIM_FPS: f64 = 20.0;

/// Point-in-time snapshot of a single DSIM tick queued for decoupled recording.
#[derive(Clone)]
pub struct LiveSimTick {
    pub sim_time_ns: u64,
    pub measured_joint_names: Vec<String>,
    pub measured_joint_positions: Vec<f64>,
    pub cameras: BTreeMap<String, Arc<NexusPreview>>,
}

/// Live measured telemetry & RGB cameras fed from DSIM into the loopback recorder.
#[derive(Default)]
pub struct LiveSimFeed {
    pub measured_joint_names: Vec<String>,
    pub measured_joint_positions: Vec<f64>,
    pub sim_time_ns: u64,
    pub dsim_publish_hz: Option<f64>,
    pub cameras: BTreeMap<String, Arc<NexusPreview>>,
    pub pending_ticks: VecDeque<LiveSimTick>,
}

impl LiveSimFeed {
    pub fn clear(&mut self) {
        self.measured_joint_names.clear();
        self.measured_joint_positions.clear();
        self.sim_time_ns = 0;
        self.dsim_publish_hz = None;
        self.cameras.clear();
        self.pending_ticks.clear();
    }

    pub fn push_tick_snapshot(&mut self, sim_time_ns: u64) {
        if sim_time_ns == 0 || self.measured_joint_positions.is_empty() {
            return;
        }
        if self
            .pending_ticks
            .back()
            .is_some_and(|t| t.sim_time_ns == sim_time_ns)
        {
            return;
        }
        if self.pending_ticks.len() >= 128 {
            self.pending_ticks.pop_front();
        }
        self.pending_ticks.push_back(LiveSimTick {
            sim_time_ns,
            measured_joint_names: self.measured_joint_names.clone(),
            measured_joint_positions: self.measured_joint_positions.clone(),
            cameras: self.cameras.clone(),
        });
    }
}

/// Compute missed frames between two consecutive recorded timestamps using the
/// exact threshold and rounding rule enforced by `ClosedLoopService::compute_dataset_qa`.
pub(crate) fn compute_missed_frames(prev_ts_s: f64, ts_s: f64, target_hz: f64) -> u64 {
    if prev_ts_s < 0.0 || !ts_s.is_finite() || !target_hz.is_finite() || target_hz <= 0.0 {
        return 0;
    }
    let dt = ts_s - prev_ts_s;
    let drop_threshold_s = (1.5 / target_hz) + 1e-6;
    if dt.is_finite() && dt > drop_threshold_s {
        let missed = ((dt * target_hz).round() as u64).saturating_sub(1);
        missed.max(1)
    } else {
        0
    }
}

#[derive(Clone, Debug)]
pub struct SimLoopbackEndpoints {
    pub arp_ws_url: String,
    pub arp_token: String,
    pub zenoh_endpoint: String,
    pub robot_id: String,
}

#[derive(Default)]
struct GatewayState {
    sessions: u64,
    epoch: u64,
    claimed: bool,
    estopped: bool,
    heartbeat_count: u64,
    stop_ids: Vec<String>,
}

pub(crate) struct RecordedFrame {
    pub(crate) timestamp_s: f64,
    pub(crate) frame_index: i64,
    pub(crate) state: Vec<f32>,
    pub(crate) action: Vec<f32>,
    pub(crate) cameras: BTreeMap<String, Arc<NexusPreview>>,
}

struct RecorderModel {
    state: RecorderState,
    episode_uuid: String,
    task_id: String,
    dataset_id: String,
    current_step_index: i32,
    frames: Vec<RecordedFrame>,
    joint_names: Vec<String>,
    current_pos: Vec<f64>,
    saved_episodes: u64,
    total_frames: u64,
    last_dataset_root: Option<PathBuf>,
    ep_start_sim_ns: Option<u64>,
    ep_start_instant: Option<Instant>,
    last_timestamp_s: f64,
    dropped_frames: u64,
    has_action: bool,
    last_seen_sim_ns: u64,
    tracking_ok: bool,
    estopped: bool,
}

pub struct SimLoopbackHost {
    pub endpoints: SimLoopbackEndpoints,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    _zenoh: zenoh::Session,
}

impl SimLoopbackHost {
    pub fn start(
        robot_id: &str,
        device_id: &str,
        profile_id: &str,
        output_root: PathBuf,
        joint_names: Vec<String>,
        live_feed: Arc<Mutex<LiveSimFeed>>,
    ) -> Result<Self, UnifiedOrchError> {
        let stop = Arc::new(AtomicBool::new(false));
        let gateway_state = Arc::new(Mutex::new(GatewayState {
            epoch: 1,
            ..Default::default()
        }));

        // 1. Real loopback WebSocket ARP Gateway on ephemeral port with bearer token auth.
        let ws_listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| UnifiedOrchError::TransportUnreachable(format!("ARP WS bind: {e}")))?;
        let ws_port = ws_listener
            .local_addr()
            .map_err(|e| UnifiedOrchError::Internal(e.to_string()))?
            .port();
        ws_listener
            .set_nonblocking(true)
            .map_err(|e| UnifiedOrchError::Internal(e.to_string()))?;
        let arp_ws_url = format!("ws://127.0.0.1:{ws_port}/execution/v1");
        let arp_token = format!("sim-loopback-{}", uuid::Uuid::new_v4().simple());

        let ws_stop = Arc::clone(&stop);
        let ws_state = Arc::clone(&gateway_state);
        let ws_token = arp_token.clone();
        let ws_thread = thread::Builder::new()
            .name("sim-arp-gateway".into())
            .spawn(move || run_ws_gateway(ws_listener, ws_stop, ws_state, ws_token))
            .map_err(|e| UnifiedOrchError::Internal(format!("spawn ARP gateway: {e}")))?;

        // 2. Real loopback Zenoh peer session on TCP.
        let (zenoh, zenoh_endpoint) = open_loopback_zenoh_peer()?;

        let robot_id_s = robot_id.to_string();
        let device_id_s = device_id.to_string();
        let profile_id_s = profile_id.to_string();

        // Robot Gate thread.
        let gate_zenoh = zenoh.clone();
        let gate_stop = Arc::clone(&stop);
        let gate_gw = Arc::clone(&gateway_state);
        let gate_robot = robot_id_s.clone();
        let gate_profile = profile_id_s.clone();
        let gate_joints = joint_names.clone();
        let gate_thread = thread::Builder::new()
            .name("sim-robot-gate".into())
            .spawn(move || {
                run_sim_robot_gate(
                    gate_zenoh,
                    gate_stop,
                    gate_gw,
                    &gate_robot,
                    &gate_profile,
                    &gate_joints,
                );
            })
            .map_err(|e| UnifiedOrchError::Internal(format!("spawn robot gate: {e}")))?;

        // Onboard Sim Recorder thread.
        let rec_zenoh = zenoh.clone();
        let rec_stop = Arc::clone(&stop);
        let rec_gw = Arc::clone(&gateway_state);
        let rec_device = device_id_s.clone();
        let rec_profile = profile_id_s.clone();
        let rec_output = output_root.clone();
        let rec_thread = thread::Builder::new()
            .name("sim-recorder".into())
            .spawn(move || {
                run_sim_recorder(
                    rec_zenoh,
                    rec_stop,
                    rec_gw,
                    &rec_device,
                    &rec_profile,
                    rec_output,
                    joint_names,
                    live_feed,
                );
            })
            .map_err(|e| UnifiedOrchError::Internal(format!("spawn sim recorder: {e}")))?;

        Ok(Self {
            endpoints: SimLoopbackEndpoints {
                arp_ws_url,
                arp_token,
                zenoh_endpoint,
                robot_id: robot_id_s,
            },
            stop,
            threads: vec![ws_thread, gate_thread, rec_thread],
            _zenoh: zenoh,
        })
    }
}

impl Drop for SimLoopbackHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

fn open_loopback_zenoh_peer() -> Result<(zenoh::Session, String), UnifiedOrchError> {
    let mut last_err = String::new();
    for _ in 0..8 {
        let port = {
            let probe = TcpListener::bind("127.0.0.1:0")
                .map_err(|e| UnifiedOrchError::TransportUnreachable(e.to_string()))?;
            probe
                .local_addr()
                .map_err(|e| UnifiedOrchError::Internal(e.to_string()))?
                .port()
        };
        let ep = format!("tcp/127.0.0.1:{port}");
        let mut config = zenoh::Config::default();
        let listen = format!(r#"["{ep}"]"#);
        for (k, v) in [
            ("mode", r#""peer""#),
            ("listen/endpoints", listen.as_str()),
            ("scouting/multicast/enabled", "false"),
            ("scouting/gossip/enabled", "false"),
        ] {
            config
                .insert_json5(k, v)
                .map_err(|e| UnifiedOrchError::Internal(format!("zenoh config {k}: {e}")))?;
        }
        match zenoh::open(config).wait() {
            Ok(session) => return Ok((session, ep)),
            Err(err) => last_err = err.to_string(),
        }
    }
    Err(UnifiedOrchError::TransportUnreachable(format!(
        "Could not bind Zenoh loopback peer: {last_err}"
    )))
}

fn run_ws_gateway(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<GatewayState>>,
    expected_token: String,
) {
    let mut workers = Vec::new();
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let s_stop = Arc::clone(&stop);
                let s_state = Arc::clone(&state);
                let s_tok = expected_token.clone();
                workers.push(thread::spawn(move || {
                    serve_ws_client(stream, s_stop, s_state, &s_tok)
                }));
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    for w in workers {
        let _ = w.join();
    }
}

fn serve_ws_client(
    stream: TcpStream,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<GatewayState>>,
    expected_token: &str,
) {
    let _ = stream.set_nonblocking(false);
    let expected_header = format!("Bearer {expected_token}");
    let Ok(mut ws) = tungstenite::accept_hdr(stream, |req: &Request, resp: Response| {
        let auth_ok = req
            .headers()
            .get("Authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == expected_header);
        if auth_ok {
            Ok(resp)
        } else {
            let err: ErrorResponse = HttpResponse::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(Some("Missing or invalid Bearer token".into()))
                .unwrap();
            Err(err)
        }
    }) else {
        return;
    };
    let _ = ws.get_ref().set_read_timeout(Some(Duration::from_millis(25)));
    while !stop.load(Ordering::Acquire) {
        let text = match ws.read() {
            Ok(Message::Text(t)) => t,
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p));
                continue;
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(_) => return,
        };
        let Ok(req) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let call_id = req["call_id"].clone();
        let op = req["operation"]["op"].as_str().unwrap_or("");
        let params = &req["operation"]["params"];
        let outcome = {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            match op {
                "open_session" => {
                    st.sessions += 1;
                    let sid = format!("sim-lease-{}", st.sessions);
                    json!({
                        "status": "ok",
                        "value": {
                            "session_id": sid,
                            "claimed": false,
                            "heartbeat_interval_ns": "200000000"
                        }
                    })
                }
                "claim" => {
                    if st.estopped {
                        json!({
                            "status": "error",
                            "error": { "code": "CONTROLLER_BUSY", "message": "estop latched" }
                        })
                    } else {
                        st.claimed = true;
                        json!({
                            "status": "ok",
                            "value": {
                                "session_id": params["session_id"].clone(),
                                "claimed": true,
                                "heartbeat_interval_ns": "200000000"
                            }
                        })
                    }
                }
                "heartbeat" => {
                    st.heartbeat_count = st.heartbeat_count.saturating_add(1);
                    json!({
                        "status": "ok",
                        "value": {
                            "released": !st.claimed,
                            "session": { "claimed": st.claimed }
                        }
                    })
                }
                "stop" => {
                    st.estopped = true;
                    st.claimed = false;
                    if let Some(id) = params["stop_request_id"].as_str() {
                        st.stop_ids.push(id.to_string());
                    }
                    json!({
                        "status": "ok",
                        "value": { "control_epoch": st.epoch.to_string() }
                    })
                }
                "rearm" => {
                    let expected = params["expected_epoch"].as_str();
                    if expected == Some(&st.epoch.to_string()) {
                        st.estopped = false;
                        st.epoch += 1;
                        json!({
                            "status": "ok",
                            "value": { "control_epoch": st.epoch.to_string() }
                        })
                    } else {
                        json!({
                            "status": "error",
                            "error": { "code": "STOP_UNCONFIRMED", "message": "epoch mismatch" }
                        })
                    }
                }
                "release_session" => {
                    st.claimed = false;
                    json!({
                        "status": "ok",
                        "value": {
                            "released": true,
                            "stop_handle": { "control_epoch": st.epoch.to_string() }
                        }
                    })
                }
                _ => json!({
                    "status": "error",
                    "error": { "code": "UNKNOWN_OP", "message": op }
                }),
            }
        };
        let reply = json!({
            "schema": "robot-exec/1",
            "call_id": call_id,
            "outcome": outcome,
        });
        if ws.send(Message::Text(reply.to_string())).is_err() {
            return;
        }
    }
}

fn run_sim_robot_gate(
    zenoh: zenoh::Session,
    stop: Arc<AtomicBool>,
    gw: Arc<Mutex<GatewayState>>,
    robot_id: &str,
    profile_id: &str,
    joint_names: &[String],
) {
    let Ok(requests) = zenoh
        .declare_subscriber(format!("robot/{robot_id}/cmd/request"))
        .with(RingChannel::new(64))
        .wait()
    else {
        return;
    };
    let responses_topic = format!("robot/{robot_id}/cmd/response");
    let state_topic = robot_state_topic(robot_id);
    let mut teleop_enabled = false;
    let mut last_state_pub = Instant::now() - Duration::from_secs(1);

    let spec_opt = profile_control_spec(profile_id).ok();
    let advert_cams: Vec<&str> = spec_opt
        .map(|s| s.required_cameras.to_vec())
        .unwrap_or_else(|| vec!["head"]);
    let advert_modes: Vec<&str> = spec_opt
        .map(|s| s.gate_teleop_modes.to_vec())
        .unwrap_or_else(|| vec!["lowcmd_sim"]);

    let advert = json!({
        "model": profile_id,
        "robot": {
            "joint_names": joint_names,
            "cameras": advert_cams,
            "teleop_modes": advert_modes,
            "control_groups": [],
            "reports_follow_phase": false
        },
        "commands": [
            { "verb": "robot.teleop.enable" },
            { "verb": "robot.teleop.disable" },
            { "verb": "robot.reset" },
            { "verb": "robot.estop" },
            { "verb": "robot.heartbeat" },
            { "verb": "robot.release_control" }
        ]
    });

    while !stop.load(Ordering::Acquire) {
        if let Ok(Some(sample)) = requests.recv_deadline(Instant::now() + Duration::from_millis(25)) {
            if let Ok(req) = serde_json::from_slice::<Value>(&sample.payload().to_bytes()) {
                let verb = req["verb"].as_str().unwrap_or("");
                let req_id = req["request_id"].clone();
                let mut st = gw.lock().unwrap_or_else(|e| e.into_inner());
                let data = match verb {
                    GET_CAPABILITIES => Ok(advert.clone()),
                    "robot.heartbeat" => {
                        st.heartbeat_count = st.heartbeat_count.saturating_add(1);
                        Ok(json!({ "deadline_ms": 500 }))
                    }
                    "robot.teleop.enable" => {
                        if st.estopped {
                            Err(("ESTOP_LATCHED", "estop active"))
                        } else {
                            teleop_enabled = true;
                            Ok(json!({}))
                        }
                    }
                    "robot.teleop.disable" | "robot.release_control" => {
                        teleop_enabled = false;
                        Ok(json!({}))
                    }
                    "robot.reset" => {
                        teleop_enabled = false;
                        Ok(json!({}))
                    }
                    "robot.estop" => {
                        st.estopped = true;
                        teleop_enabled = false;
                        Ok(json!({}))
                    }
                    _ => Ok(json!({})),
                };
                drop(st);
                let reply = match data {
                    Ok(payload) => json!({ "request_id": req_id, "ok": true, "data": payload }),
                    Err((code, msg)) => {
                        json!({ "request_id": req_id, "ok": false, "code": code, "msg": msg })
                    }
                };
                let _ = zenoh.put(&responses_topic, reply.to_string()).wait();
            }
        }
        if last_state_pub.elapsed() >= Duration::from_millis(100) {
            last_state_pub = Instant::now();
            let (claimed, estopped) = {
                let st = gw.lock().unwrap_or_else(|e| e.into_inner());
                (st.claimed, st.estopped)
            };
            let gate_state = if estopped {
                "ESTOPPED"
            } else if teleop_enabled {
                "TELEOP"
            } else if claimed {
                "LEASED"
            } else {
                "IDLE"
            };
            let phase = if teleop_enabled && !estopped {
                "FOLLOW"
            } else {
                "NONE"
            };
            let msg = json!({
                "stream": "robot.state",
                "schema": "robot.state.v1",
                "payload": {
                    "gate_state": gate_state,
                    "phase": phase,
                    "robot_state": if estopped { "ESTOPPED" } else { "RUNNING" },
                    "lease_holder": if claimed { "studio-sim-vr" } else { "" }
                }
            });
            let _ = zenoh.put(&state_topic, msg.to_string()).wait();
        }
    }
}

fn now_utc_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u64::MAX as u128) as u64
}

fn map_live_cameras(
    live: &BTreeMap<String, Arc<NexusPreview>>,
    required_cams: &[&str],
) -> BTreeMap<String, Arc<NexusPreview>> {
    let mut out = BTreeMap::new();
    for &cam in required_cams {
        if let Some(frame) = live.get(cam) {
            out.insert(cam.to_string(), Arc::clone(frame));
        } else if let Some(stripped) = cam.strip_suffix("_rgb") {
            if let Some(frame) = live.get(stripped) {
                out.insert(cam.to_string(), Arc::clone(frame));
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run_sim_recorder(
    zenoh: zenoh::Session,
    stop: Arc<AtomicBool>,
    gw: Arc<Mutex<GatewayState>>,
    device_id: &str,
    profile_id: &str,
    output_root: PathBuf,
    joint_names: Vec<String>,
    live_feed: Arc<Mutex<LiveSimFeed>>,
) {
    let Ok(cmd_sub) = zenoh
        .declare_subscriber(recorder_command_topic(device_id))
        .with(RingChannel::new(32))
        .wait()
    else {
        return;
    };
    let Ok(action_sub) = zenoh
        .declare_subscriber(action_joint_topic(device_id))
        .with(RingChannel::new(64))
        .wait()
    else {
        return;
    };
    let Ok(tracking_sub) = zenoh
        .declare_subscriber(tracking_status_topic(device_id))
        .with(RingChannel::new(16))
        .wait()
    else {
        return;
    };
    let Ok(gesture_sub) = zenoh
        .declare_subscriber(xr_gesture_topic(device_id))
        .with(RingChannel::new(32))
        .wait()
    else {
        return;
    };

    let spec = profile_control_spec(profile_id).ok();
    let rec_fps = spec.map(|s| s.recording_fps).unwrap_or(SIM_FPS);
    let required_cams: Vec<&'static str> = spec
        .map(|s| s.required_cameras.to_vec())
        .unwrap_or_else(|| vec!["head", "left_wrist", "right_wrist"]);

    let status_topic = recorder_status_topic(device_id);
    let joint_topic = joint_state_topic(device_id);
    let n_joints = joint_names.len();
    let mut rec = RecorderModel {
        state: RecorderState::Idle,
        episode_uuid: String::new(),
        task_id: String::new(),
        dataset_id: String::new(),
        current_step_index: 0,
        frames: Vec::new(),
        joint_names: joint_names.clone(),
        current_pos: vec![0.0; n_joints],
        saved_episodes: 0,
        total_frames: 0,
        last_dataset_root: None,
        ep_start_sim_ns: None,
        ep_start_instant: None,
        last_timestamp_s: -1.0,
        dropped_frames: 0,
        has_action: false,
        last_seen_sim_ns: 0,
        tracking_ok: true,
        estopped: false,
    };

    let emit_status = |rec: &RecorderModel, repeat: bool, err: Option<String>| {
        let status = RecorderStatus {
            state: rec.state,
            episode_uuid: rec.episode_uuid.clone(),
            frame_count: rec.frames.len() as u64,
            current_step_index: rec.current_step_index,
            max_skew_ms: 1.5,
            dropped_frames: rec.dropped_frames,
            record_id: rec
                .last_dataset_root
                .as_ref()
                .map(|p| p.display().to_string()),
            dataset_id: (!rec.dataset_id.is_empty()).then(|| rec.dataset_id.clone()),
            error: err,
            repeat,
        };
        if let Ok(bytes) = serde_json::to_vec(&status) {
            let _ = zenoh.put(&status_topic, bytes).wait();
        }
    };

    let mut last_hb = Instant::now() - Duration::from_secs(1);

    while !stop.load(Ordering::Acquire) {
        rec.estopped = gw.lock().map(|s| s.estopped).unwrap_or(false);

        while let Ok(Some(sample)) = tracking_sub.try_recv() {
            if let Ok(ts) = serde_json::from_slice::<TrackingStatus>(&sample.payload().to_bytes()) {
                rec.tracking_ok = ts.tracking_state == TrackingState::Ok
                    && ts.safety_state != SafetyState::FrozenLost
                    && ts.safety_state != SafetyState::Estopped;
            }
        }

        while let Ok(Some(sample)) = gesture_sub.try_recv() {
            if let Ok(ev) = serde_json::from_slice::<XrGestureEvent>(&sample.payload().to_bytes()) {
                if ev.gesture == "BOTH_PALMS_STOP" && rec.state == RecorderState::Recording {
                    rec.state = RecorderState::Error;
                    emit_status(&rec, false, Some("E-STOP gesture halted recording".into()));
                }
            }
        }

        // Drain commands first so StartEpisode/MarkStep take effect before an
        // immediately following action_joint in the same tick, while deferring
        // StopEpisode/DiscardEpisode/UploadEpisode (and subsequent commands)
        // until after already-queued action_joint samples are recorded.
        let handle_cmd = |cmd: RecorderCmd, rec: &mut RecorderModel| match cmd {
            RecorderCmd::StartEpisode {
                task_id,
                dataset_id,
                episode_uuid,
                ..
            } => {
                if rec.estopped {
                    rec.state = RecorderState::Error;
                    emit_status(rec, false, Some("Cannot record while E-STOP is latched".into()));
                } else {
                    rec.task_id = task_id;
                    rec.dataset_id = dataset_id;
                    rec.episode_uuid = episode_uuid;
                    rec.current_step_index = 0;
                    rec.frames.clear();
                    rec.ep_start_sim_ns = None;
                    rec.ep_start_instant = Some(Instant::now());
                    rec.last_timestamp_s = -1.0;
                    rec.dropped_frames = 0;
                    {
                        let mut feed = live_feed.lock().unwrap_or_else(|e| e.into_inner());
                        rec.last_seen_sim_ns = feed.sim_time_ns;
                        feed.pending_ticks.clear();
                    }
                    rec.state = RecorderState::Recording;
                    emit_status(rec, false, None);
                }
            }
            RecorderCmd::MarkStep {
                episode_uuid,
                step_index,
                ..
            } => {
                if rec.episode_uuid == episode_uuid && rec.state == RecorderState::Recording {
                    rec.current_step_index = step_index as i32;
                    emit_status(rec, false, None);
                }
            }
            RecorderCmd::StopEpisode { episode_uuid } => {
                if rec.episode_uuid == episode_uuid && rec.state == RecorderState::Recording {
                    if rec.frames.is_empty() {
                        rec.state = RecorderState::Error;
                        emit_status(
                            rec,
                            false,
                            Some("Cannot stop episode with 0 captured frames (no dummy frames fabricated)".into()),
                        );
                    } else {
                        rec.state = RecorderState::ReviewReady;
                        emit_status(rec, false, None);
                    }
                }
            }
            RecorderCmd::DiscardEpisode { episode_uuid } => {
                if rec.episode_uuid == episode_uuid || rec.state == RecorderState::Error {
                    rec.frames.clear();
                    rec.current_step_index = 0;
                    rec.episode_uuid.clear();
                    rec.ep_start_sim_ns = None;
                    rec.ep_start_instant = Some(Instant::now());
                    rec.last_timestamp_s = -1.0;
                    rec.dropped_frames = 0;
                    rec.last_seen_sim_ns = 0;
                    rec.state = RecorderState::Idle;
                    emit_status(rec, false, None);
                }
            }
            RecorderCmd::UploadEpisode {
                episode_uuid,
                dataset_id,
                cloud_url: _,
            } => {
                if rec.episode_uuid == episode_uuid && rec.state == RecorderState::ReviewReady {
                    rec.state = RecorderState::Uploading;
                    emit_status(rec, false, None);
                    let advertised_hz = live_feed
                        .lock()
                        .ok()
                        .and_then(|feed| feed.dsim_publish_hz);
                    let candidate_fps = resolve_candidate_episode_fps(
                        &rec.frames,
                        rec_fps,
                        rec.ep_start_sim_ns.is_some(),
                        advertised_hz,
                    );
                    let (ds_dir, reused_dir, episode_fps) = resolve_compatible_dataset_dir(
                        &output_root,
                        &dataset_id,
                        &rec.frames,
                        candidate_fps,
                    );
                    let (base_ep, base_frames) = if reused_dir {
                        scan_existing_dataset_totals(&ds_dir, rec.saved_episodes, rec.total_frames)
                    } else {
                        (0, 0)
                    };
                    match write_lerobot_v3_episode(
                        &ds_dir,
                        profile_id,
                        device_id,
                        &rec.task_id,
                        &rec.joint_names,
                        &rec.frames,
                        base_ep,
                        base_frames,
                        episode_fps,
                    ) {
                        Ok(new_total_frames) => {
                            rec.saved_episodes = base_ep + 1;
                            rec.total_frames = new_total_frames;
                            rec.last_dataset_root = Some(ds_dir);
                            rec.dataset_id = dataset_id;
                            rec.state = RecorderState::Uploaded;
                            emit_status(rec, false, None);
                        }
                        Err(err) => {
                            rec.state = RecorderState::Error;
                            emit_status(rec, false, Some(err));
                        }
                    }
                }
            }
            RecorderCmd::CalibrateXr { .. } => {
                emit_status(rec, true, None);
            }
        };

        let mut pending_cmds = Vec::new();
        while let Ok(Some(sample)) = cmd_sub.try_recv() {
            if let Ok(cmd) = serde_json::from_slice::<RecorderCmd>(&sample.payload().to_bytes()) {
                pending_cmds.push(cmd);
            }
        }
        let mut deferred_cmds = Vec::new();
        let mut defer_rest = false;
        for cmd in pending_cmds {
            if !defer_rest
                && matches!(
                    cmd,
                    RecorderCmd::StartEpisode { .. }
                        | RecorderCmd::MarkStep { .. }
                        | RecorderCmd::CalibrateXr { .. }
                )
            {
                handle_cmd(cmd, &mut rec);
            } else {
                defer_rest = true;
                deferred_cmds.push(cmd);
            }
        }

        while let Ok(Some(sample)) = action_sub.try_recv() {
            if let Ok(cmd) = serde_json::from_slice::<JointTelemetry>(&sample.payload().to_bytes()) {
                if !rec.estopped
                    && rec.tracking_ok
                    && cmd.positions.len() == rec.joint_names.len()
                    && cmd.positions.iter().all(|v| v.is_finite())
                {
                    // Gate-side enforcement of real profile limits and per-step delta caps.
                    let gated_action: Vec<f64> = if let Some(sp) = spec {
                        cmd.positions
                            .iter()
                            .enumerate()
                            .map(|(i, &val)| {
                                let lo = sp.action_lower[i];
                                let hi = sp.action_upper[i];
                                let bounded = val.clamp(lo, hi);
                                let prev_v = rec.current_pos[i];
                                let max_d = sp.max_delta_per_step[i].max(0.0);
                                (prev_v + (bounded - prev_v).clamp(-max_d, max_d)).clamp(lo, hi)
                            })
                            .collect()
                    } else {
                        cmd.positions.clone()
                    };

                    let (measured_opt, frame_cams, sim_ns) = {
                        let feed = live_feed.lock().unwrap_or_else(|e| e.into_inner());
                        let m_opt = if !feed.measured_joint_positions.is_empty() {
                            align_measured_state(
                                &feed.measured_joint_names,
                                &feed.measured_joint_positions,
                                &rec.joint_names,
                            )
                        } else if feed.sim_time_ns == 0 {
                            Some(rec.current_pos.clone())
                        } else {
                            None
                        };
                        let cams = map_live_cameras(&feed.cameras, &required_cams);
                        (m_opt, cams, feed.sim_time_ns)
                    };
                    let Some(measured_state) = measured_opt else {
                        continue;
                    };

                    rec.current_pos = gated_action.clone();
                    rec.has_action = true;
                    // Echo simulated/measured joint_state back over Zenoh.
                    let state_msg = json!({
                        "capture_utc_ns": now_utc_ns(),
                        "joint_names": rec.joint_names,
                        "positions": measured_state,
                    });
                    if let Ok(bytes) = serde_json::to_vec(&state_msg) {
                        let _ = zenoh.put(&joint_topic, bytes).wait();
                    }
                    // In pure loopback mode (no DSIM clock), record directly on action_joint.
                    // When DSIM is connected (sim_ns > 0), frame capture is decoupled to the
                    // DSIM tick consumer below so slow/jittery upstream actions never cause drops.
                    if rec.state == RecorderState::Recording && sim_ns == 0 {
                        let idx = rec.frames.len() as i64;
                        let start = *rec.ep_start_instant.get_or_insert_with(Instant::now);
                        let raw = start.elapsed().as_secs_f64();
                        let ts_s = if raw > rec.last_timestamp_s {
                            raw
                        } else {
                            rec.last_timestamp_s + 1e-4
                        };
                        rec.dropped_frames = rec.dropped_frames.saturating_add(
                            compute_missed_frames(rec.last_timestamp_s, ts_s, rec_fps),
                        );
                        rec.last_timestamp_s = ts_s;
                        rec.frames.push(RecordedFrame {
                            timestamp_s: ts_s,
                            frame_index: idx,
                            state: measured_state.iter().map(|v| *v as f32).collect(),
                            action: gated_action.iter().map(|v| *v as f32).collect(),
                            cameras: frame_cams,
                        });
                        emit_status(&rec, false, None);
                    }
                }
            }
        }

        // Decoupled DSIM-tick frame recorder: records every DSIM tick using the latest
        // held gated action (or measured state before any action arrives), and tracks
        // real dropped frames using the same threshold as ClosedLoopService QA.
        let (advertised_hz, ticks) = {
            let mut feed = live_feed.lock().unwrap_or_else(|e| e.into_inner());
            let hz = feed.dsim_publish_hz;
            let mut drained: Vec<LiveSimTick> = feed.pending_ticks.drain(..).collect();
            if drained.is_empty()
                && feed.sim_time_ns > 0
                && feed.sim_time_ns != rec.last_seen_sim_ns
                && !feed.measured_joint_positions.is_empty()
            {
                drained.push(LiveSimTick {
                    sim_time_ns: feed.sim_time_ns,
                    measured_joint_names: feed.measured_joint_names.clone(),
                    measured_joint_positions: feed.measured_joint_positions.clone(),
                    cameras: feed.cameras.clone(),
                });
            }
            (hz, drained)
        };
        if rec.state == RecorderState::Recording && !rec.estopped && rec.tracking_ok {
            let expected_hz = advertised_hz
                .filter(|h| h.is_finite() && (1.0..=240.0).contains(h))
                .unwrap_or(rec_fps);
            let mut recorded_any = false;
            for tick in ticks {
                rec.last_seen_sim_ns = tick.sim_time_ns;
                let Some(measured_state) = align_measured_state(
                    &tick.measured_joint_names,
                    &tick.measured_joint_positions,
                    &rec.joint_names,
                ) else {
                    continue;
                };
                let start = *rec.ep_start_sim_ns.get_or_insert(tick.sim_time_ns);
                let raw = tick.sim_time_ns.saturating_sub(start) as f64 / 1e9;
                if !rec.frames.is_empty() && raw < rec.last_timestamp_s + 1e-3 {
                    // Do not record duplicate/sub-ms frames while sim clock is stalled or paused.
                    continue;
                }
                let action_vec = if rec.has_action {
                    rec.current_pos.clone()
                } else {
                    measured_state.clone()
                };
                rec.dropped_frames = rec.dropped_frames.saturating_add(
                    compute_missed_frames(rec.last_timestamp_s, raw, expected_hz),
                );
                rec.last_timestamp_s = raw;
                let idx = rec.frames.len() as i64;
                rec.frames.push(RecordedFrame {
                    timestamp_s: raw,
                    frame_index: idx,
                    state: measured_state.iter().map(|v| *v as f32).collect(),
                    action: action_vec.iter().map(|v| *v as f32).collect(),
                    cameras: map_live_cameras(&tick.cameras, &required_cams),
                });
                recorded_any = true;
            }
            if recorded_any {
                emit_status(&rec, false, None);
            }
        }

        for cmd in deferred_cmds {
            handle_cmd(cmd, &mut rec);
        }

        if last_hb.elapsed() >= Duration::from_millis(250) {
            last_hb = Instant::now();
            emit_status(&rec, true, None);
        }
        thread::sleep(Duration::from_millis(8));
    }
}

fn scan_existing_dataset_totals(
    dataset_root: &Path,
    mem_episodes: u64,
    mem_frames: u64,
) -> (u64, u64) {
    let info_path = dataset_root.join("meta").join("info.json");
    let (mut disk_ep, mut disk_frames) = if let Ok(bytes) = fs::read(&info_path) {
        if let Ok(doc) = serde_json::from_slice::<Value>(&bytes) {
            (
                doc.get("total_episodes").and_then(Value::as_u64).unwrap_or(0),
                doc.get("total_frames").and_then(Value::as_u64).unwrap_or(0),
            )
        } else {
            (0, 0)
        }
    } else {
        (0, 0)
    };
    let ep_meta = dataset_root.join("meta/episodes/chunk-000/file-000.parquet");
    if let Ok(file) = File::open(&ep_meta) {
        if let Ok(reader) = ParquetRecordBatchReaderBuilder::try_new(file) {
            if let Ok(rb_iter) = reader.build() {
                let mut max_ep = None::<u64>;
                let mut sum_len = 0u64;
                for batch in rb_iter.flatten() {
                    if let Some(ep_col) = batch
                        .column_by_name("episode_index")
                        .and_then(|c| c.as_any().downcast_ref::<Int64Array>())
                    {
                        for i in 0..ep_col.len() {
                            let idx = ep_col.value(i).max(0) as u64;
                            max_ep = Some(max_ep.map_or(idx, |m| m.max(idx)));
                        }
                    }
                    if let Some(len_col) = batch
                        .column_by_name("length")
                        .and_then(|c| c.as_any().downcast_ref::<Int64Array>())
                    {
                        for i in 0..len_col.len() {
                            sum_len = sum_len.saturating_add(len_col.value(i).max(0) as u64);
                        }
                    }
                }
                if let Some(m) = max_ep {
                    disk_ep = disk_ep.max(m + 1);
                }
                disk_frames = disk_frames.max(sum_len);
            }
        }
    }
    (disk_ep.max(mem_episodes), disk_frames.max(mem_frames))
}

pub(crate) fn write_bytes_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target.parent().ok_or_else(|| "missing parent directory".to_string())?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid target filename".to_string())?;
    let tmp_path = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    {
        let mut f = File::create(&tmp_path).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    fs::rename(&tmp_path, target).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        e.to_string()
    })
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + b as u32) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Pure-Rust stored-zlib RGB8 PNG encoder (zero extra crate dependencies).
pub(crate) fn encode_rgb8_png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    let row_bytes = (width as usize)
        .checked_mul(3)
        .ok_or_else(|| "PNG row overflow".to_string())?;
    let expected = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "PNG size overflow".to_string())?;
    if width == 0 || height == 0 || rgb.len() != expected {
        return Err(format!(
            "Invalid RGB8 buffer for PNG {width}x{height}: got {} bytes, expected {expected}",
            rgb.len()
        ));
    }
    let mut raw = Vec::with_capacity((row_bytes + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0u8); // filter type: None
        raw.extend_from_slice(&rgb[y * row_bytes..(y + 1) * row_bytes]);
    }
    let mut zdata = Vec::with_capacity(raw.len() + (raw.len() / 65535 + 1) * 5 + 6);
    zdata.extend_from_slice(&[0x78, 0x01]); // zlib header (deflate, 32K window)
    let mut offset = 0usize;
    while offset < raw.len() {
        let len = (raw.len() - offset).min(65535);
        let bfinal = if offset + len >= raw.len() { 1u8 } else { 0u8 };
        zdata.push(bfinal);
        let len_u16 = len as u16;
        zdata.extend_from_slice(&len_u16.to_le_bytes());
        zdata.extend_from_slice(&(!len_u16).to_le_bytes());
        zdata.extend_from_slice(&raw[offset..offset + len]);
        offset += len;
    }
    zdata.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = Vec::with_capacity(8 + 25 + 12 + zdata.len() + 12);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // RGB color type
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    push_png_chunk(&mut out, b"IDAT", &zdata);
    push_png_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

pub(crate) fn write_parquet_atomic(target: &Path, schema: Arc<Schema>, batch: &RecordBatch) -> Result<(), String> {
    let parent = target.parent().ok_or_else(|| "missing parent directory".to_string())?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid parquet filename".to_string())?;
    let tmp_path = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let file = File::create(&tmp_path).map_err(|e| e.to_string())?;
    let props = WriterProperties::builder().build();
    let mut writer =
        ArrowWriter::try_new(file, schema.clone(), Some(props)).map_err(|e| e.to_string())?;
    for (k, v) in schema.metadata() {
        writer.append_key_value_metadata(parquet::file::metadata::KeyValue::new(
            k.clone(),
            Some(v.clone()),
        ));
    }
    writer.write(batch).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        e.to_string()
    })?;
    writer.close().map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        e.to_string()
    })?;
    fs::rename(&tmp_path, target).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        e.to_string()
    })
}

fn align_measured_state(
    measured_names: &[String],
    measured_pos: &[f64],
    expected_names: &[String],
) -> Option<Vec<f64>> {
    if measured_names.is_empty() {
        if measured_pos.len() == expected_names.len() && measured_pos.iter().all(|v| v.is_finite()) {
            return Some(measured_pos.to_vec());
        }
        return None;
    }
    if measured_names.len() != measured_pos.len() {
        return None;
    }
    let mut by_name: HashMap<&str, f64> = HashMap::with_capacity(measured_names.len());
    for (n, &v) in measured_names.iter().zip(measured_pos.iter()) {
        if !v.is_finite() {
            return None;
        }
        by_name.insert(n.as_str(), v);
    }
    let mut out = Vec::with_capacity(expected_names.len());
    for exp in expected_names {
        let &val = by_name.get(exp.as_str())?;
        out.push(val);
    }
    Some(out)
}

pub(crate) fn upsert_v3_tasks_parquet(meta_dir: &Path, task_text: &str) -> Result<(i64, usize), String> {
    let tasks_path = meta_dir.join("tasks.parquet");
    let mut tasks: Vec<(i64, String)> = Vec::new();
    if let Ok(file) = File::open(&tasks_path) {
        let reader = ParquetRecordBatchReaderBuilder::try_new(file)
            .map_err(|e| e.to_string())?
            .build()
            .map_err(|e| e.to_string())?;
        for batch in reader {
            let b = batch.map_err(|e| e.to_string())?;
            let ic = b
                .column_by_name("task_index")
                .and_then(|c| c.as_any().downcast_ref::<Int64Array>())
                .ok_or_else(|| "tasks.parquet missing task_index".to_string())?;
            let tc = b
                .column_by_name("task")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or_else(|| "tasks.parquet missing task".to_string())?;
            for i in 0..b.num_rows() {
                tasks.push((ic.value(i), tc.value(i).to_string()));
            }
        }
    }
    if let Some((idx, _)) = tasks.iter().find(|(_, t)| t == task_text) {
        return Ok((*idx, tasks.len()));
    }
    let next_idx = tasks.iter().map(|(i, _)| *i + 1).max().unwrap_or(0);
    tasks.push((next_idx, task_text.to_string()));

    let pandas_meta = json!({
        "index_columns": ["task"],
        "column_indexes": [{
            "name": null,
            "field_name": null,
            "pandas_type": "unicode",
            "numpy_type": "object",
            "metadata": {"encoding": "UTF-8"}
        }],
        "columns": [
            {"name": "task_index", "field_name": "task_index", "pandas_type": "int64", "numpy_type": "int64", "metadata": null},
            {"name": "task", "field_name": "task", "pandas_type": "unicode", "numpy_type": "object", "metadata": null}
        ],
        "attributes": {},
        "creator": {"library": "dorobot-studio", "version": "1.0"},
        "pandas_version": "2.2.0"
    });
    let mut metadata = HashMap::new();
    metadata.insert("pandas".to_string(), pandas_meta.to_string());
    let schema = Arc::new(
        Schema::new(vec![
            Field::new("task_index", DataType::Int64, false),
            Field::new("task", DataType::Utf8, false),
        ])
        .with_metadata(metadata),
    );
    let idx_arr = Int64Array::from(tasks.iter().map(|(i, _)| *i).collect::<Vec<_>>());
    let txt_arr = StringArray::from(tasks.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>());
    let batch = RecordBatch::try_new(schema.clone(), vec![Arc::new(idx_arr), Arc::new(txt_arr)])
        .map_err(|e| e.to_string())?;
    write_parquet_atomic(&tasks_path, schema, &batch)?;
    Ok((next_idx, tasks.len()))
}

pub(crate) fn compute_cumulative_v3_stats(dataset_root: &Path) -> Result<Value, String> {
    let mut state_rows: Vec<Vec<f32>> = Vec::new();
    let mut action_rows: Vec<Vec<f32>> = Vec::new();
    let mut ts_min = f64::INFINITY;
    let mut ts_max = f64::NEG_INFINITY;
    let mut fi_min = i64::MAX;
    let mut fi_max = i64::MIN;
    let mut ei_min = i64::MAX;
    let mut ei_max = i64::MIN;
    let mut total_count = 0usize;

    let data_dir = dataset_root.join("data");
    let mut pq_files: Vec<PathBuf> = Vec::new();
    if let Ok(chunks) = fs::read_dir(&data_dir) {
        for chunk_ent in chunks.flatten() {
            if chunk_ent.path().is_dir() {
                if let Ok(entries) = fs::read_dir(chunk_ent.path()) {
                    for ent in entries.flatten() {
                        let p = ent.path();
                        if p.extension().and_then(|e| e.to_str()) == Some("parquet") {
                            pq_files.push(p);
                        }
                    }
                }
            }
        }
    }
    pq_files.sort();
    for pq_path in pq_files {
        let file = File::open(&pq_path).map_err(|e| e.to_string())?;
        let reader = ParquetRecordBatchReaderBuilder::try_new(file)
            .map_err(|e| e.to_string())?
            .build()
            .map_err(|e| e.to_string())?;
        for batch in reader {
            let b = batch.map_err(|e| e.to_string())?;
            let sc = b.column_by_name("observation.state").and_then(|c| c.as_any().downcast_ref::<arrow_array::ListArray>());
            let ac = b.column_by_name("action").and_then(|c| c.as_any().downcast_ref::<arrow_array::ListArray>());
            let tsc = b.column_by_name("timestamp").and_then(|c| c.as_any().downcast_ref::<Float64Array>());
            let fic = b.column_by_name("frame_index").and_then(|c| c.as_any().downcast_ref::<Int64Array>());
            let eic = b.column_by_name("episode_index").and_then(|c| c.as_any().downcast_ref::<Int64Array>());
            for i in 0..b.num_rows() {
                total_count += 1;
                if let Some(col) = sc {
                    let vals = col.value(i);
                    if let Some(fa) = vals.as_any().downcast_ref::<arrow_array::Float32Array>() {
                        state_rows.push((0..fa.len()).map(|j| fa.value(j)).collect());
                    }
                }
                if let Some(col) = ac {
                    let vals = col.value(i);
                    if let Some(fa) = vals.as_any().downcast_ref::<arrow_array::Float32Array>() {
                        action_rows.push((0..fa.len()).map(|j| fa.value(j)).collect());
                    }
                }
                if let Some(col) = tsc {
                    let v = col.value(i);
                    ts_min = ts_min.min(v);
                    ts_max = ts_max.max(v);
                }
                if let Some(col) = fic {
                    let v = col.value(i);
                    fi_min = fi_min.min(v);
                    fi_max = fi_max.max(v);
                }
                if let Some(col) = eic {
                    let v = col.value(i);
                    ei_min = ei_min.min(v);
                    ei_max = ei_max.max(v);
                }
            }
        }
    }
    Ok(json!({
        "observation.state": vec_stats_json(&state_rows),
        "action": vec_stats_json(&action_rows),
        "timestamp": {
            "min": [if ts_min.is_finite() { ts_min } else { 0.0 }],
            "max": [if ts_max.is_finite() { ts_max } else { 0.0 }],
            "count": [total_count],
        },
        "frame_index": {"min": [if total_count > 0 { fi_min } else { 0 }], "max": [if total_count > 0 { fi_max } else { 0 }], "count": [total_count]},
        "episode_index": {"min": [if total_count > 0 { ei_min } else { 0 }], "max": [if total_count > 0 { ei_max } else { 0 }], "count": [total_count]},
    }))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn append_v3_episodes_parquet(
    meta_dir: &Path,
    new_ep_idx: i64,
    task_text: &str,
    new_len: i64,
    data_chunk: i64,
    data_file: i64,
    from_idx: i64,
    to_idx: i64,
) -> Result<(), String> {
    let ep_path = meta_dir.join("episodes/chunk-000/file-000.parquet");
    let mut ep_indices = Vec::<i64>::new();
    let mut tasks_vec = Vec::<Vec<String>>::new();
    let mut lengths = Vec::<i64>::new();
    let mut d_chunks = Vec::<i64>::new();
    let mut d_files = Vec::<i64>::new();
    let mut from_ids = Vec::<i64>::new();
    let mut to_ids = Vec::<i64>::new();
    let mut m_chunks = Vec::<i64>::new();
    let mut m_files = Vec::<i64>::new();

    if let Ok(file) = File::open(&ep_path) {
        let reader = ParquetRecordBatchReaderBuilder::try_new(file)
            .map_err(|e| e.to_string())?
            .build()
            .map_err(|e| e.to_string())?;
        for batch in reader {
            let b = batch.map_err(|e| e.to_string())?;
            let ec = b
                .column_by_name("episode_index")
                .and_then(|c| c.as_any().downcast_ref::<Int64Array>())
                .ok_or_else(|| "episodes.parquet missing episode_index".to_string())?;
            let lc = b
                .column_by_name("length")
                .and_then(|c| c.as_any().downcast_ref::<Int64Array>())
                .ok_or_else(|| "episodes.parquet missing length".to_string())?;
            let dcc = b.column_by_name("data/chunk_index").and_then(|c| c.as_any().downcast_ref::<Int64Array>());
            let dfc = b.column_by_name("data/file_index").and_then(|c| c.as_any().downcast_ref::<Int64Array>());
            let fc = b.column_by_name("dataset_from_index").and_then(|c| c.as_any().downcast_ref::<Int64Array>());
            let tc = b.column_by_name("dataset_to_index").and_then(|c| c.as_any().downcast_ref::<Int64Array>());
            let tasks_col = b.column_by_name("tasks").and_then(|c| c.as_any().downcast_ref::<arrow_array::ListArray>());
            for i in 0..b.num_rows() {
                ep_indices.push(ec.value(i));
                lengths.push(lc.value(i));
                d_chunks.push(dcc.map(|a| a.value(i)).unwrap_or(0));
                d_files.push(dfc.map(|a| a.value(i)).unwrap_or(ec.value(i)));
                from_ids.push(fc.map(|a| a.value(i)).unwrap_or(0));
                to_ids.push(tc.map(|a| a.value(i)).unwrap_or(lc.value(i)));
                m_chunks.push(0);
                m_files.push(0);
                let mut row_tasks = Vec::new();
                if let Some(list) = tasks_col {
                    let vals = list.value(i);
                    if let Some(sa) = vals.as_any().downcast_ref::<arrow_array::StringArray>() {
                        for j in 0..sa.len() {
                            row_tasks.push(sa.value(j).to_string());
                        }
                    }
                }
                if row_tasks.is_empty() {
                    row_tasks.push(task_text.to_string());
                }
                tasks_vec.push(row_tasks);
            }
        }
    }

    ep_indices.push(new_ep_idx);
    tasks_vec.push(vec![task_text.to_string()]);
    lengths.push(new_len);
    d_chunks.push(data_chunk);
    d_files.push(data_file);
    from_ids.push(from_idx);
    to_ids.push(to_idx);
    m_chunks.push(0);
    m_files.push(0);

    let mut tasks_builder = ListBuilder::new(StringBuilder::new());
    for row in &tasks_vec {
        for t in row {
            tasks_builder.values().append_value(t);
        }
        tasks_builder.append(true);
    }
    let tasks_arr = tasks_builder.finish();
    let schema = Arc::new(Schema::new(vec![
        Field::new("episode_index", DataType::Int64, false),
        Field::new("tasks", tasks_arr.data_type().clone(), false),
        Field::new("length", DataType::Int64, false),
        Field::new("data/chunk_index", DataType::Int64, false),
        Field::new("data/file_index", DataType::Int64, false),
        Field::new("dataset_from_index", DataType::Int64, false),
        Field::new("dataset_to_index", DataType::Int64, false),
        Field::new("meta/episodes/chunk_index", DataType::Int64, false),
        Field::new("meta/episodes/file_index", DataType::Int64, false),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from(ep_indices)),
            Arc::new(tasks_arr),
            Arc::new(Int64Array::from(lengths)),
            Arc::new(Int64Array::from(d_chunks)),
            Arc::new(Int64Array::from(d_files)),
            Arc::new(Int64Array::from(from_ids)),
            Arc::new(Int64Array::from(to_ids)),
            Arc::new(Int64Array::from(m_chunks)),
            Arc::new(Int64Array::from(m_files)),
        ],
    )
    .map_err(|e| e.to_string())?;
    write_parquet_atomic(&ep_path, schema, &batch)
}

fn vec_stats_json(rows: &[Vec<f32>]) -> Value {
    let count = rows.len();
    let dim = rows.first().map(|r| r.len()).unwrap_or(0);
    let mut mins = vec![f64::INFINITY; dim];
    let mut maxs = vec![f64::NEG_INFINITY; dim];
    let mut sums = vec![0.0f64; dim];
    for r in rows {
        for (i, &v) in r.iter().enumerate() {
            let vf = v as f64;
            mins[i] = mins[i].min(vf);
            maxs[i] = maxs[i].max(vf);
            sums[i] += vf;
        }
    }
    let means: Vec<f64> = if count > 0 {
        sums.iter().map(|s| s / count as f64).collect()
    } else {
        vec![0.0; dim]
    };
    let mut vars = vec![0.0f64; dim];
    for r in rows {
        for (i, &v) in r.iter().enumerate() {
            let d = v as f64 - means[i];
            vars[i] += d * d;
        }
    }
    let stds: Vec<f64> = if count > 0 {
        vars.iter().map(|v| (v / count as f64).sqrt()).collect()
    } else {
        vec![0.0; dim]
    };
    json!({
        "min": mins,
        "max": maxs,
        "mean": means,
        "std": stds,
        "count": [count],
    })
}

pub(crate) fn dataset_dir_name_for_id(dataset_id: &str) -> String {
    let mut cleaned = String::with_capacity(dataset_id.len());
    let mut last_sep = false;
    for ch in dataset_id.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            cleaned.push(ch.to_ascii_lowercase());
            last_sep = false;
        } else if (ch == '-' || ch == '_') && !cleaned.is_empty() && !last_sep {
            cleaned.push(ch);
            last_sep = true;
        } else if !cleaned.is_empty() && !last_sep {
            cleaned.push('-');
            last_sep = true;
        }
    }
    let cleaned = cleaned.trim_matches(|c| c == '-' || c == '_');
    let base = if cleaned.is_empty() { "episode" } else { cleaned };
    if base.starts_with("sim-vr-") {
        base.to_string()
    } else {
        format!("sim-vr-{base}")
    }
}

fn read_existing_dataset_schema(dataset_root: &Path) -> Option<(f64, BTreeSet<String>)> {
    let bytes = fs::read(dataset_root.join("meta").join("info.json")).ok()?;
    let doc: Value = serde_json::from_slice(&bytes).ok()?;
    let fps = doc.get("fps").and_then(Value::as_f64)?;
    if !fps.is_finite() || fps <= 0.0 {
        return None;
    }
    let mut cams = BTreeSet::new();
    if let Some(features) = doc.get("features").and_then(Value::as_object) {
        for key in features.keys() {
            if let Some(cam) = key.strip_prefix("observation.images.") {
                cams.insert(cam.to_string());
            }
        }
    }
    Some((fps, cams))
}

fn episode_camera_set(frames: &[RecordedFrame]) -> BTreeSet<String> {
    let mut cams = BTreeSet::new();
    for f in frames {
        for cam in f.cameras.keys() {
            cams.insert(cam.clone());
        }
    }
    cams
}

pub(crate) fn resolve_compatible_dataset_dir(
    output_root: &Path,
    dataset_id: &str,
    frames: &[RecordedFrame],
    candidate_fps: f64,
) -> (PathBuf, bool, f64) {
    let base_name = dataset_dir_name_for_id(dataset_id);
    let primary = output_root.join(&base_name);
    let allocate_alt = || {
        let stamp = Utc::now().format("%Y%m%d%H%M%S").to_string();
        let mut alt = output_root.join(format!("{base_name}-{stamp}"));
        let mut seq = 2u32;
        while alt.exists() {
            alt = output_root.join(format!("{base_name}-{stamp}-{seq}"));
            seq += 1;
        }
        (alt, false, candidate_fps)
    };
    if let Some((existing_fps, existing_cams)) = read_existing_dataset_schema(&primary) {
        let new_cams = episode_camera_set(frames);
        if existing_cams == new_cams && (existing_fps - candidate_fps).abs() <= 0.5 {
            return (primary, true, existing_fps);
        }
        return allocate_alt();
    }
    let non_empty = primary.exists()
        && fs::read_dir(&primary)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(true);
    if non_empty {
        return allocate_alt();
    }
    let exists = primary.join("meta/info.json").is_file();
    (primary, exists, candidate_fps)
}

pub(crate) fn resolve_candidate_episode_fps(
    frames: &[RecordedFrame],
    default_fps: f64,
    used_sim_clock: bool,
    advertised_dsim_hz: Option<f64>,
) -> f64 {
    let snap_hz = |hz: f64| -> f64 {
        if (hz - default_fps).abs() / default_fps.max(1e-6) <= 0.05 {
            return default_fps;
        }
        let rounded = hz.round();
        if rounded >= 1.0 && (hz - rounded).abs() / hz <= 0.03 {
            return rounded;
        }
        (hz * 10.0).round() / 10.0
    };
    if let Some(hz) = advertised_dsim_hz.filter(|hz| hz.is_finite() && (1.0..=240.0).contains(hz)) {
        return snap_hz(hz);
    }
    if used_sim_clock && frames.len() >= 2 {
        let mut pos_dts: Vec<f64> = frames
            .windows(2)
            .map(|w| w[1].timestamp_s - w[0].timestamp_s)
            .filter(|dt| dt.is_finite() && *dt > 0.0)
            .collect();
        if !pos_dts.is_empty() {
            pos_dts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let med_dt = pos_dts[pos_dts.len() / 2];
            if med_dt > 0.0 {
                let observed_hz = 1.0 / med_dt;
                if (10.0..=120.0).contains(&observed_hz) {
                    return snap_hz(observed_hz);
                }
            }
        }
    }
    default_fps
}

#[cfg(test)]
pub(crate) fn resolve_effective_episode_fps(
    dataset_root: &Path,
    frames: &[RecordedFrame],
    default_fps: f64,
    used_sim_clock: bool,
    advertised_dsim_hz: Option<f64>,
) -> f64 {
    if let Some((existing_fps, _)) = read_existing_dataset_schema(dataset_root) {
        return existing_fps;
    }
    resolve_candidate_episode_fps(frames, default_fps, used_sim_clock, advertised_dsim_hz)
}

#[allow(clippy::too_many_arguments)]
fn write_lerobot_v3_episode(
    dataset_root: &Path,
    profile_id: &str,
    device_id: &str,
    task_id: &str,
    joint_names: &[String],
    frames: &[RecordedFrame],
    episode_index: u64,
    prior_total_frames: u64,
    fps: f64,
) -> Result<u64, String> {
    if frames.is_empty() {
        return Err("Cannot save an empty episode".into());
    }
    let meta_dir = dataset_root.join("meta");
    let chunk_idx = episode_index / 1000;
    let file_idx = episode_index % 1000;
    let data_dir = dataset_root.join(format!("data/chunk-{chunk_idx:03}"));
    fs::create_dir_all(&meta_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;

    let (task_index, total_tasks) = upsert_v3_tasks_parquet(&meta_dir, task_id)?;

    let n = frames.len();
    let mut ep_ids = Vec::with_capacity(n);
    let mut frame_ids = Vec::with_capacity(n);
    let mut global_ids = Vec::with_capacity(n);
    let mut task_ids = Vec::with_capacity(n);
    let mut timestamps = Vec::with_capacity(n);
    let mut state_builder = ListBuilder::new(Float32Builder::new());
    let mut action_builder = ListBuilder::new(Float32Builder::new());

    // Collect EVERY camera appearing on ANY frame (missing frames emit null struct entries so QA catches them).
    let mut cam_shapes: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for f in frames {
        for (cam, prev) in &f.cameras {
            cam_shapes
                .entry(cam.clone())
                .or_insert((prev.height as u32, prev.width as u32));
        }
    }

    for (i, f) in frames.iter().enumerate() {
        ep_ids.push(episode_index as i64);
        frame_ids.push(f.frame_index);
        global_ids.push((prior_total_frames + i as u64) as i64);
        task_ids.push(task_index);
        timestamps.push(f.timestamp_s);
        for &v in &f.state {
            state_builder.values().append_value(v);
        }
        state_builder.append(true);
        for &v in &f.action {
            action_builder.values().append_value(v);
        }
        action_builder.append(true);
    }

    let state_arr = state_builder.finish();
    let action_arr = action_builder.finish();
    let mut schema_fields = vec![
        Field::new("episode_index", DataType::Int64, false),
        Field::new("frame_index", DataType::Int64, false),
        Field::new("index", DataType::Int64, false),
        Field::new("task_index", DataType::Int64, false),
        Field::new("timestamp", DataType::Float64, false),
        Field::new("observation.state", state_arr.data_type().clone(), false),
        Field::new("action", action_arr.data_type().clone(), false),
    ];
    let mut columns: Vec<Arc<dyn Array>> = vec![
        Arc::new(Int64Array::from(ep_ids)),
        Arc::new(Int64Array::from(frame_ids)),
        Arc::new(Int64Array::from(global_ids)),
        Arc::new(Int64Array::from(task_ids)),
        Arc::new(Float64Array::from(timestamps)),
        Arc::new(state_arr),
        Arc::new(action_arr),
    ];

    // Embed official HuggingFace datasets.Image() struct<bytes: binary, path: utf8> columns directly in Parquet.
    let mut hf_features = serde_json::Map::new();
    for cam in cam_shapes.keys() {
        let cam_key = format!("observation.images.{cam}");
        let struct_fields = Fields::from(vec![
            Field::new("bytes", DataType::Binary, true),
            Field::new("path", DataType::Utf8, true),
        ]);
        let mut sb = StructBuilder::new(
            struct_fields.clone(),
            vec![
                Box::new(BinaryBuilder::new()),
                Box::new(StringBuilder::new()),
            ],
        );
        for f in frames {
            if let Some(prev) = f.cameras.get(cam) {
                let png = encode_rgb8_png(prev.width as u32, prev.height as u32, &prev.rgb)?;
                let rel_path = format!(
                    "images/{cam_key}/episode-{episode_index:06}/frame-{:06}.png",
                    f.frame_index
                );
                sb.field_builder::<BinaryBuilder>(0)
                    .unwrap()
                    .append_value(&png);
                sb.field_builder::<StringBuilder>(1)
                    .unwrap()
                    .append_value(&rel_path);
                sb.append(true);
            } else {
                sb.field_builder::<BinaryBuilder>(0).unwrap().append_null();
                sb.field_builder::<StringBuilder>(1).unwrap().append_null();
                sb.append(false);
            }
        }
        let img_arr = sb.finish();
        schema_fields.push(Field::new(
            &cam_key,
            DataType::Struct(struct_fields),
            true,
        ));
        columns.push(Arc::new(img_arr));
        hf_features.insert(cam_key, json!({"_type": "Image"}));
    }

    let mut schema_meta = HashMap::new();
    if !hf_features.is_empty() {
        schema_meta.insert(
            "huggingface".to_string(),
            json!({"info": {"features": Value::Object(hf_features)}}).to_string(),
        );
    }
    let schema = Arc::new(Schema::new_with_metadata(schema_fields, schema_meta));
    let batch = RecordBatch::try_new(schema.clone(), columns).map_err(|e| e.to_string())?;

    let pq_path = data_dir.join(format!("file-{file_idx:03}.parquet"));
    if pq_path.exists() {
        return Err(format!(
            "Refusing to overwrite existing episode file: {}",
            pq_path.display()
        ));
    }
    write_parquet_atomic(&pq_path, schema, &batch)?;

    // Write official LeRobot v3.0 metadata (NO legacy .jsonl files).
    append_v3_episodes_parquet(
        &meta_dir,
        episode_index as i64,
        task_id,
        n as i64,
        chunk_idx as i64,
        file_idx as i64,
        prior_total_frames as i64,
        (prior_total_frames + n as u64) as i64,
    )?;

    let stats_json = compute_cumulative_v3_stats(dataset_root)?;
    write_bytes_atomic(
        &meta_dir.join("stats.json"),
        &serde_json::to_vec_pretty(&stats_json).map_err(|e| e.to_string())?,
    )?;

    let new_total_frames = prior_total_frames + n as u64;
    let total_episodes = episode_index + 1;
    let dim = joint_names.len() as u64;
    let mut features = serde_json::Map::new();
    features.insert(
        "observation.state".into(),
        json!({"dtype": "float32", "shape": [dim], "names": joint_names}),
    );
    features.insert(
        "action".into(),
        json!({"dtype": "float32", "shape": [dim], "names": joint_names}),
    );
    features.insert("timestamp".into(), json!({"dtype": "float64", "shape": [1]}));
    features.insert("frame_index".into(), json!({"dtype": "int64", "shape": [1]}));
    features.insert("episode_index".into(), json!({"dtype": "int64", "shape": [1]}));
    features.insert("index".into(), json!({"dtype": "int64", "shape": [1]}));
    features.insert("task_index".into(), json!({"dtype": "int64", "shape": [1]}));
    for (cam, (h, w)) in &cam_shapes {
        features.insert(
            format!("observation.images.{cam}"),
            json!({
                "dtype": "image",
                "shape": [h, w, 3],
                "names": ["height", "width", "channels"]
            }),
        );
    }
    let info = json!({
        "codebase_version": "v3.0",
        "robot_type": profile_id,
        "total_episodes": total_episodes,
        "total_frames": new_total_frames,
        "total_tasks": total_tasks,
        "chunks_size": 1000,
        "data_files_size_in_mb": 100,
        "video_files_size_in_mb": 500,
        "fps": fps,
        "splits": { "train": format!("0:{total_episodes}") },
        "data_path": "data/chunk-{chunk_index:03d}/file-{file_index:03d}.parquet",
        "video_path": Value::Null,
        "features": Value::Object(features),
    });
    write_bytes_atomic(
        &meta_dir.join("info.json"),
        &serde_json::to_vec_pretty(&info).map_err(|e| e.to_string())?,
    )?;

    let provenance = json!({
        "source_mode": "sim_page_vr",
        "profile_id": profile_id,
        "device_id": device_id,
        "task_id": task_id,
        "is_formal_evidence": false,
        "created_at_utc": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        "sample_hz_simulated": fps
    });
    write_bytes_atomic(
        &meta_dir.join("dorobot_capture.json"),
        &serde_json::to_vec_pretty(&provenance).map_err(|e| e.to_string())?,
    )?;

    let _ = SimVrPose::default();
    Ok(new_total_frames)
}
