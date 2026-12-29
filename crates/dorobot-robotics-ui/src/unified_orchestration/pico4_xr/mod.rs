//! In-process Rust PICO 4 Ultra HTTPS + WSS WebXR server (zero Python / zero OpenSSL CLI).
//!
//! Security & real-time guarantees:
//! - Binds `127.0.0.1:<port>` in FRP/relay mode (`https://` required), `0.0.0.0:<port>` in LAN mode.
//! - Uses `rcgen` ECDSA P-256 + `rustls` (`ring` provider only; zero `aws-lc-sys`).
//! - Constant-time SHA-256 token verification (`subtle::ConstantTimeEq`) on all routes except
//!   token-free keypad `GET /`, unauthenticated `GET /health` (zero secret leakage), and `POST /api/pair`.
//! - Serves `pico4_webxr_ui.html` with NO baked token; WSS requires `?token=...` or `Bearer`.
//! - Split TLS reader/writer with `biased` `select!` prioritizing `haptic`/`alert`/`pong`/`ping`
//!   over latest JPEG (`watch` channel) and bounded 3s write timeouts.
//! - Left X E-STOP sets `estop_pending`, clears queued poses, and dispatches `TriggerEstop` immediately.

pub mod auth;
pub mod compositor;
pub mod gesture;
pub mod tls;
pub mod ws;

#[cfg(test)]
mod tests;

use self::{
    auth::{generate_session_token, PairingPinState, PinInfo, PAIRING_KEYPAD_HTML},
    compositor::{normalize_hud_state, select_profile_camera, TripleViewCompositor},
    gesture::{ControllerGestureBridge, GestureAction},
    tls::{build_server_config, ensure_tls_cert},
    ws::{write_ws_frame, ws_accept_key, WsFrameDecoder, WsIncoming, OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT},
};
use super::{
    service::WorkerMsg, CaptureStage, SimVrGesture, SimVrPose, StartGateStatus, UnifiedOrchIntent,
    UnifiedOrchSnapshot,
};
use dorobot_studio_core::{api::nexus::NexusPreview, arp_backend::ArpState, guided_session::TrackingState};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Sender,
        Arc, Condvar, Mutex, RwLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc as tokio_mpsc, watch, Semaphore},
};
use tokio_rustls::TlsAcceptor;

pub const PICO4_WEBXR_HTML_RAW: &str =
    include_str!("../../../../../tools/g1_workbench/pico4_webxr_ui.html");

const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(3);
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(3);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
const PING_INTERVAL: Duration = Duration::from_secs(15);
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_PAIR_BODY_BYTES: usize = 4 * 1024;
const MAX_CONCURRENT_CONNS: usize = 32;
const STALE_CAMERA_S: f64 = 2.0;

/// Token-free HTML bytes served strictly after session token authentication.
pub fn webxr_html_bytes() -> Vec<u8> {
    PICO4_WEBXR_HTML_RAW
        .replace("__WEBXR_WS_TOKEN__", "")
        .into_bytes()
}

#[derive(Clone, Debug)]
pub struct Pico4ServerConfig {
    pub lan_host: String,
    pub bind_host: String,
    pub port: u16,
    pub relay_url: Option<String>,
    pub cert_dir: PathBuf,
    pub fps: f64,
    pub jpeg_quality: u8,
}

impl Pico4ServerConfig {
    #[cfg(test)]
    pub fn lan_mode(&self) -> bool {
        self.relay_url.is_none()
    }
}

#[derive(Clone, Debug)]
pub struct Pico4StartInfo {
    pub bound_port: u16,
    pub bind_host: String,
    pub lan_host: String,
    pub relay_mode: bool,
    pub relay_url: Option<String>,
    pub pairing_url: String,
    pub paired_full_url: String,
    pub pin_formatted: String,
    #[cfg(test)]
    pub cert_path: PathBuf,
}

#[derive(Clone, Debug)]
enum CtrlMsg {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

struct ClientSlot {
    id: u64,
    in_vr: bool,
    prev_left_x: bool,
    label: String,
    tx: tokio_mpsc::Sender<CtrlMsg>,
}

struct ClientsState {
    next_id: u64,
    active_controller: Option<u64>,
    clients: Vec<ClientSlot>,
    last_xr_client: Option<String>,
    reported_connected: bool,
}

impl ClientsState {
    fn new() -> Self {
        Self {
            next_id: 1,
            active_controller: None,
            clients: Vec::new(),
            last_xr_client: None,
            reported_connected: false,
        }
    }
}

/// Coalescing pose queue preserving strict action ordering and E-STOP preemption.
#[derive(Default)]
struct OrchSyncInner {
    gen: u64,
    latest_pose: Option<SimVrPose>,
    actions: VecDeque<GestureAction>,
    gate_push: Option<(StartGateStatus, u64, bool)>,
    tracking_state: Option<TrackingState>,
    stop: bool,
}

#[derive(Clone, Default)]
pub struct OrchSyncQueue {
    inner: Arc<(Mutex<OrchSyncInner>, Condvar)>,
}

#[derive(Clone, Debug, Default)]
pub struct OrchSyncBatch {
    pub gen: u64,
    pub pose: Option<SimVrPose>,
    pub actions: Vec<GestureAction>,
    pub gate_push: Option<(StartGateStatus, u64, bool)>,
    pub tracking_state: Option<TrackingState>,
}

impl OrchSyncQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(
        &self,
        pose: Option<SimVrPose>,
        actions: Vec<GestureAction>,
        gate_push: Option<(StartGateStatus, u64, bool)>,
        tracking_state: Option<TrackingState>,
    ) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pose {
            g.latest_pose = Some(p);
        }
        for act in actions {
            g.actions.push_back(act);
        }
        if let Some(ts) = tracking_state {
            g.tracking_state = Some(ts);
        }
        if let Some((gate, seq, force)) = gate_push {
            let prev_force = g.gate_push.as_ref().is_some_and(|(_, _, f)| *f);
            g.gate_push = Some((gate, seq, force || prev_force));
        }
        cv.notify_one();
    }

    pub fn clear_for_estop(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.gen = g.gen.wrapping_add(1);
        g.latest_pose = None;
        g.actions.clear();
        g.gate_push = None;
        g.tracking_state = None;
        cv.notify_all();
    }

    pub fn current_gen(&self) -> u64 {
        let (lock, _) = &*self.inner;
        lock.lock().unwrap_or_else(|e| e.into_inner()).gen
    }

    pub fn signal_stop(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.stop = true;
        cv.notify_all();
    }

    pub fn drain_wait(&self, timeout: Duration) -> Option<OrchSyncBatch> {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !g.stop
            && g.latest_pose.is_none()
            && g.actions.is_empty()
            && g.gate_push.is_none()
            && g.tracking_state.is_none()
        {
            let (ng, _) = cv
                .wait_timeout(g, timeout)
                .unwrap_or_else(|e| e.into_inner());
            g = ng;
        }
        if g.stop
            && g.latest_pose.is_none()
            && g.actions.is_empty()
            && g.gate_push.is_none()
            && g.tracking_state.is_none()
        {
            return None;
        }
        let has_data = g.latest_pose.is_some()
            || !g.actions.is_empty()
            || g.gate_push.is_some()
            || g.tracking_state.is_some();
        if !has_data {
            return None;
        }
        Some(OrchSyncBatch {
            gen: g.gen,
            pose: g.latest_pose.take(),
            actions: g.actions.drain(..).collect(),
            gate_push: g.gate_push.take(),
            tracking_state: g.tracking_state.take(),
        })
    }
}

struct ServerShared {
    lan_host: String,
    allowed_hosts: Vec<String>,
    relay_host: Option<String>,
    relay_port: Option<u16>,
    bound_port: u16,
    relay_mode: bool,
    pairing_url: String,
    html_bytes: Arc<[u8]>,
    pin_state: Arc<PairingPinState>,
    shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
    estop_pending: Arc<AtomicBool>,
    cmd_tx: Sender<WorkerMsg>,
    bridge: Mutex<ControllerGestureBridge>,
    clients: Mutex<ClientsState>,
    sync_queue: OrchSyncQueue,
    jpeg_tx: watch::Sender<(u64, Arc<[u8]>)>,
    frames_composed: AtomicU64,
    xr_frames_received: AtomicU64,
    last_gate_sig: Mutex<Option<(bool, Option<String>, u64, Option<i64>, Option<i64>, bool, bool, Instant)>>,
    session_rev_tx: watch::Sender<u64>,
    _session_rev_rx: watch::Receiver<u64>,
    stop_flag: AtomicBool,
    stop_tx: watch::Sender<bool>,
    _stop_rx: watch::Receiver<bool>,
    conn_sem: Arc<Semaphore>,
    ws_ping_interval: Duration,
    ws_read_timeout: Duration,
}

impl ServerShared {
    fn paired_full_url(&self) -> String {
        format!("{}/?token={}", self.pairing_url, self.pin_state.session_token())
    }

    fn trigger_estop_from_ws(&self) {
        {
            let mut b = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            let _ = b.latch_estop();
        }
        self.estop_pending.store(true, Ordering::SeqCst);
        self.sync_queue.clear_for_estop();
        let _ = self.cmd_tx.send(WorkerMsg::Intent {
            intent: UnifiedOrchIntent::TriggerEstop,
            source: "pico4_xr",
            reply: None,
        });
        self.broadcast_alert("error", "E-STOP triggered from headset");
        self.sync_client_connectivity(false);
    }

    fn is_stopped(&self) -> bool {
        self.stop_flag.load(Ordering::Acquire)
    }

    fn send_to_active_owner(&self, text: String) {
        let tx = {
            let g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            let Some(owner_id) = g.active_controller else {
                return;
            };
            g.clients.iter().find(|c| c.id == owner_id).map(|c| c.tx.clone())
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(CtrlMsg::Text(text));
        }
    }

    fn broadcast_text(&self, text: &str) {
        let txs: Vec<tokio_mpsc::Sender<CtrlMsg>> = {
            let g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            g.clients.iter().map(|c| c.tx.clone()).collect()
        };
        for tx in txs {
            let _ = tx.try_send(CtrlMsg::Text(text.to_string()));
        }
    }

    fn broadcast_alert(&self, level: &str, message: &str) {
        let payload = json!({
            "type": "alert",
            "level": level,
            "message": message,
        })
        .to_string();
        self.broadcast_text(&payload);
    }

    fn sync_client_connectivity(&self, force_gate: bool) {
        if self.is_stopped() {
            return;
        }
        let (changed, connected, label) = {
            let mut g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            let first_vr = g.clients.iter().find(|c| c.in_vr).map(|c| c.label.clone());
            let connected = first_vr.is_some();
            let changed = connected != g.reported_connected;
            if changed {
                g.reported_connected = connected;
            }
            let lbl = if connected {
                first_vr.or_else(|| g.last_xr_client.clone())
            } else {
                None
            };
            (changed, connected, lbl)
        };
        if !changed && !force_gate {
            return;
        }
        let (gate, synced_seq) = if connected {
            let b = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            (Some(b.latest_start_gate.clone()), Some(b.synced_home_seq()))
        } else {
            (None, None)
        };
        if !connected {
            *self.last_gate_sig.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let _ = self.cmd_tx.send(WorkerMsg::Intent {
            intent: UnifiedOrchIntent::SetPico4WebXrEndpoint {
                url: Some(self.pairing_url.clone()),
                headset_connected: connected,
                client_label: label,
                start_gate: gate,
                synced_home_seq: synced_seq,
                enforce_start_gate: Some(true),
            },
            source: "pico4_xr",
            reply: None,
        });
    }

    fn maybe_push_start_gate(&self, now: Instant, force: bool) {
        let connected = {
            let g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            g.clients.iter().any(|c| c.in_vr)
        };
        if !connected {
            return;
        }
        let (gate, seq) = {
            let b = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            (b.latest_start_gate.clone(), b.synced_home_seq())
        };
        let left_cm = gate.left_err_m.map(|v| (v * 100.0).round() as i64);
        let right_cm = gate.right_err_m.map(|v| (v * 100.0).round() as i64);
        {
            let mut last = self.last_gate_sig.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((pr, pb, ps, pl, pr_cm, pg, pt, pat)) = last.as_ref() {
                let transition = *pr != gate.ready || *pb != gate.block_reason || *ps != seq;
                let moved = *pl != left_cm
                    || *pr_cm != right_cm
                    || *pg != gate.grip_released
                    || *pt != gate.trigger_released;
                let elapsed = now.duration_since(*pat);
                if !force && !transition {
                    if moved && elapsed < Duration::from_millis(100) {
                        return;
                    }
                    if !moved && elapsed < Duration::from_millis(150) {
                        return;
                    }
                }
            }
            *last = Some((
                gate.ready,
                gate.block_reason.clone(),
                seq,
                left_cm,
                right_cm,
                gate.grip_released,
                gate.trigger_released,
                now,
            ));
        }
        self.sync_client_connectivity(true);
    }

    fn release_controller(&self, client_id: u64) -> bool {
        let released = {
            let mut g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            if g.active_controller == Some(client_id) {
                g.active_controller = None;
                true
            } else {
                false
            }
        };
        if released {
            let pose = {
                let mut b = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
                b.reset_session()
            };
            self.sync_queue.enqueue(Some(pose), Vec::new(), None, None);
        }
        released
    }

    fn handle_ws_text(&self, client_id: u64, text: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let Some(obj) = msg.as_object() else {
            return;
        };
        let mtype = obj.get("type").and_then(Value::as_str).unwrap_or("");
        match mtype {
            "estop" | "trigger_estop" => {
                self.trigger_estop_from_ws();
                return;
            }
            "hello" => {
                let label = sanitize_label(obj.get("client").and_then(Value::as_str).unwrap_or("Browser"));
                let mut g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(slot) = g.clients.iter_mut().find(|c| c.id == client_id) {
                    slot.label = label.clone();
                }
                g.last_xr_client = Some(label);
            }
            "vr_session_start" => {
                let label = sanitize_label(obj.get("client").and_then(Value::as_str).unwrap_or("PICO 4 Ultra"));
                let (claimed_new, conflict_tx) = {
                    let mut g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(owner) = g.active_controller {
                        if owner != client_id {
                            let tx = g.clients.iter().find(|c| c.id == client_id).map(|c| c.tx.clone());
                            (false, tx)
                        } else {
                            if let Some(slot) = g.clients.iter_mut().find(|c| c.id == client_id) {
                                slot.in_vr = true;
                                slot.label = label.clone();
                            }
                            g.last_xr_client = Some(label);
                            (false, None)
                        }
                    } else {
                        g.active_controller = Some(client_id);
                        if let Some(slot) = g.clients.iter_mut().find(|c| c.id == client_id) {
                            slot.in_vr = true;
                            slot.label = label.clone();
                        }
                        g.last_xr_client = Some(label);
                        (true, None)
                    }
                };
                if let Some(tx) = conflict_tx {
                    let alert = json!({
                        "type": "alert",
                        "level": "warn",
                        "message": "Another headset currently owns VR control"
                    })
                    .to_string();
                    let _ = tx.try_send(CtrlMsg::Text(alert));
                    return;
                }
                if claimed_new {
                    let mut b = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
                    b.reset_session();
                    drop(b);
                    self.pin_state.rotate("controller_claimed");
                }
                self.sync_client_connectivity(false);
            }
            "vr_session_end" => {
                {
                    let mut g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(slot) = g.clients.iter_mut().find(|c| c.id == client_id) {
                        slot.in_vr = false;
                    }
                }
                self.release_controller(client_id);
                self.sync_client_connectivity(false);
            }
            "xr_frame" => {
                let left_x = obj
                    .get("left")
                    .and_then(|l| l.get("a"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let explicit_estop = obj
                    .get("estop")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                // Any authenticated client may trigger E-STOP even when another headset owns control.
                let (non_owner_estop, claimed_new, conflict_tx) = {
                    let mut g = self.clients.lock().unwrap_or_else(|e| e.into_inner());
                    let is_owner = g.active_controller.is_none()
                        || g.active_controller == Some(client_id);
                    let prev_lx = g
                        .clients
                        .iter_mut()
                        .find(|c| c.id == client_id)
                        .map(|slot| {
                            let prev = slot.prev_left_x;
                            slot.prev_left_x = left_x;
                            prev
                        })
                        .unwrap_or(false);
                    if explicit_estop || (!is_owner && left_x && !prev_lx) {
                        (true, false, None)
                    } else if g.active_controller.is_none() {
                        g.active_controller = Some(client_id);
                        if let Some(slot) = g.clients.iter_mut().find(|c| c.id == client_id) {
                            slot.in_vr = true;
                        }
                        (false, true, None)
                    } else if g.active_controller != Some(client_id) {
                        let tx = g.clients.iter().find(|c| c.id == client_id).map(|c| c.tx.clone());
                        (false, false, tx)
                    } else {
                        if let Some(slot) = g.clients.iter_mut().find(|c| c.id == client_id) {
                            slot.in_vr = true;
                        }
                        (false, false, None)
                    }
                };
                if non_owner_estop {
                    self.trigger_estop_from_ws();
                    return;
                }
                if let Some(tx) = conflict_tx {
                    let alert = json!({
                        "type": "alert",
                        "level": "warn",
                        "message": "Ignored xr_frame: another headset owns control"
                    })
                    .to_string();
                    let _ = tx.try_send(CtrlMsg::Text(alert));
                    return;
                }
                if claimed_new {
                    let mut b = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
                    b.reset_session();
                    drop(b);
                    self.pin_state.rotate("controller_claimed");
                }
                self.xr_frames_received.fetch_add(1, Ordering::Relaxed);

                let (guided_str, capture_stage, calibrated, estopped, ep_uuid, settle_ms) = {
                    let snap = self.shared_snap.read().unwrap_or_else(|e| e.into_inner());
                    let guided = format!("{:?}", snap.guided_state);
                    let ep = snap
                        .recorder_status
                        .as_ref()
                        .map(|r| r.episode_uuid.clone())
                        .unwrap_or_default();
                    (
                        guided,
                        snap.capture_stage,
                        snap.vr_pose.calibrated,
                        snap.arp_state == ArpState::Estopped,
                        ep,
                        snap.review_settle_remaining_ms,
                    )
                };

                let now_instant = Instant::now();
                let now_s = monotonic_secs(now_instant);
                let (pose, actions, haptic, gate_now, synced_seq) = {
                    let mut b = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
                    let (p, acts) = b.process_frame(
                        &msg,
                        now_s,
                        &guided_str,
                        &ep_uuid,
                        settle_ms,
                        Some(capture_stage),
                        calibrated,
                        estopped,
                        true,
                    );
                    (p, acts, b.last_haptic.clone(), b.latest_start_gate.clone(), b.synced_home_seq())
                };

                if let Some(h) = haptic {
                    self.send_to_active_owner(h.to_string());
                }

                // Preempt ALL motion when Left X E-STOP triggers!
                if actions.iter().any(|a| matches!(a, GestureAction::Estop)) {
                    self.trigger_estop_from_ws();
                    return;
                }

                let start_blocked = actions.iter().any(|a| matches!(a, GestureAction::StartBlocked));
                if start_blocked {
                    let reason = gate_now
                        .block_reason
                        .as_deref()
                        .unwrap_or("ALIGN_REQUIRED");
                    self.broadcast_alert("error", &format!("START BLOCKED: {reason}"));
                }

                let mut force_gate = start_blocked;
                let mut tracking_state = None;
                let mut filtered_actions = Vec::new();
                for act in actions {
                    match act {
                        GestureAction::StartBlocked => {}
                        GestureAction::TrackingOk => {
                            force_gate = true;
                            tracking_state = Some(TrackingState::Ok);
                        }
                        GestureAction::TrackingLost => {
                            force_gate = true;
                            tracking_state = Some(TrackingState::Lost);
                        }
                        GestureAction::Calibrate => {
                            force_gate = true;
                            filtered_actions.push(act);
                        }
                        other => filtered_actions.push(other),
                    }
                }
                self.sync_queue.enqueue(
                    Some(pose),
                    filtered_actions,
                    Some((gate_now, synced_seq, force_gate)),
                    tracking_state,
                );
                self.sync_client_connectivity(false);
            }
            _ => {}
        }
    }
}

fn sanitize_label(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    if clean.is_empty() {
        "Browser".into()
    } else {
        clean
    }
}

fn monotonic_secs(now: Instant) -> f64 {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let base = *BASE.get_or_init(Instant::now);
    now.saturating_duration_since(base).as_secs_f64()
}

pub struct Pico4WebXrServer {
    pub info: Pico4StartInfo,
    shared: Arc<ServerShared>,
    compositor_thread: Option<JoinHandle<()>>,
    sync_thread: Option<JoinHandle<()>>,
    runtime_thread: Option<JoinHandle<()>>,
}

impl Pico4WebXrServer {
    pub fn start(
        config: Pico4ServerConfig,
        shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
        estop_pending: Arc<AtomicBool>,
        cmd_tx: Sender<WorkerMsg>,
        on_pin_rotate: impl Fn(&PinInfo) + Send + Sync + 'static,
    ) -> Result<Self, (String, String)> {
        Self::start_inner(
            config,
            shared_snap,
            estop_pending,
            cmd_tx,
            on_pin_rotate,
            PING_INTERVAL,
            PING_INTERVAL * 2,
        )
    }

    #[cfg(test)]
    pub fn start_with_ws_timeouts_for_test(
        config: Pico4ServerConfig,
        shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
        estop_pending: Arc<AtomicBool>,
        cmd_tx: Sender<WorkerMsg>,
        on_pin_rotate: impl Fn(&PinInfo) + Send + Sync + 'static,
        ws_ping_interval: Duration,
        ws_read_timeout: Duration,
    ) -> Result<Self, (String, String)> {
        Self::start_inner(
            config,
            shared_snap,
            estop_pending,
            cmd_tx,
            on_pin_rotate,
            ws_ping_interval,
            ws_read_timeout,
        )
    }

    fn start_inner(
        config: Pico4ServerConfig,
        shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
        estop_pending: Arc<AtomicBool>,
        cmd_tx: Sender<WorkerMsg>,
        on_pin_rotate: impl Fn(&PinInfo) + Send + Sync + 'static,
        ws_ping_interval: Duration,
        ws_read_timeout: Duration,
    ) -> Result<Self, (String, String)> {
        let relay_mode = config.relay_url.is_some();
        let clean_relay = config
            .relay_url
            .as_deref()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        if let Some(ref relay) = clean_relay {
            if !relay.starts_with("https://") {
                return Err((
                    "公网隧道 / FRP 地址必须使用 https://（Fail-Closed）。".into(),
                    "FRP / relay URL must start with https:// (Fail-Closed)".into(),
                ));
            }
        }

        let bind_host = if relay_mode {
            "127.0.0.1".to_string()
        } else if config.bind_host.trim().is_empty() {
            "0.0.0.0".to_string()
        } else {
            config.bind_host.trim().to_string()
        };

        let raw_lan = config.lan_host.trim();
        let real_lan_host = if raw_lan.is_empty() {
            "127.0.0.1".to_string()
        } else {
            raw_lan.to_string()
        };
        let (cert_san_host, relay_host, relay_port) = if let Some(ref relay) = clean_relay {
            let parsed = url::Url::parse(relay).map_err(|e| {
                (
                    format!("公网隧道 / FRP 地址无效：{e}"),
                    format!("Invalid FRP / relay URL: {e}"),
                )
            })?;
            if parsed.scheme() != "https" {
                return Err((
                    "公网隧道 / FRP 地址必须使用 https://（Fail-Closed）。".into(),
                    "FRP / relay URL must start with https:// (Fail-Closed)".into(),
                ));
            }
            if !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err((
                    "公网隧道 / FRP 地址不得包含账号信息、查询参数或锚点（Fail-Closed）。".into(),
                    "FRP / relay URL must not contain userinfo, query, or fragment".into(),
                ));
            }
            let raw_host = parsed.host_str().ok_or_else(|| {
                (
                    "公网隧道 / FRP 地址缺少主机名。".into(),
                    "FRP / relay URL is missing host".into(),
                )
            })?;
            let host = raw_host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(raw_host)
                .to_string();
            let port = parsed.port().unwrap_or(443);
            (host.clone(), Some(host.to_ascii_lowercase()), Some(port))
        } else {
            let host = real_lan_host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(&real_lan_host)
                .to_string();
            (host, None, None)
        };

        let tls_bundle = ensure_tls_cert(&config.cert_dir, &cert_san_host).map_err(|e| {
            (
                format!("生成内置 TLS 证书失败：{e}"),
                format!("Failed to prepare embedded TLS certificate: {e}"),
            )
        })?;
        let tls_config = build_server_config(&tls_bundle.cert_pem, &tls_bundle.key_pem).map_err(
            |e| {
                (
                    format!("初始化 TLS 配置失败：{e}"),
                    format!("Failed to initialize rustls server config: {e}"),
                )
            },
        )?;

        let bind_addr = format!("{bind_host}:{}", config.port);
        let std_listener = std::net::TcpListener::bind(&bind_addr).map_err(|e| {
            (
                format!("无法绑定 PICO 4 HTTPS 端口 {bind_addr}：{e}"),
                format!("Failed to bind PICO 4 HTTPS listener on {bind_addr}: {e}"),
            )
        })?;
        std_listener
            .set_nonblocking(true)
            .map_err(|e| (format!("设置非阻塞监听失败：{e}"), format!("set_nonblocking failed: {e}")))?;
        let bound_port = std_listener
            .local_addr()
            .map_err(|e| (format!("读取监听端口失败：{e}"), format!("local_addr failed: {e}")))?
            .port();

        let token = generate_session_token();
        let pin_state = Arc::new(PairingPinState::new(token.clone(), on_pin_rotate));
        let initial_pin_fmt = pin_state.current_pin_formatted();

        let pairing_url = match clean_relay {
            Some(ref r) => r.clone(),
            None if cert_san_host.parse::<std::net::Ipv6Addr>().is_ok() => {
                format!("https://[{cert_san_host}]:{bound_port}")
            }
            None => format!("https://{cert_san_host}:{bound_port}"),
        };
        let paired_full_url = format!("{pairing_url}/?token={token}");

        let mut allowed_hosts = Vec::new();
        for cand in [
            real_lan_host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(&real_lan_host)
                .to_ascii_lowercase(),
            cert_san_host.to_ascii_lowercase(),
            "127.0.0.1".to_string(),
            "localhost".to_string(),
            "::1".to_string(),
        ] {
            if !cand.is_empty() && !allowed_hosts.contains(&cand) {
                allowed_hosts.push(cand);
            }
        }

        let (jpeg_tx, _) = watch::channel::<(u64, Arc<[u8]>)>((0, Arc::from([])));
        let (session_rev_tx, session_rev_rx_keepalive) = watch::channel::<u64>(0);
        let (stop_tx, stop_rx_keepalive) = watch::channel(false);
        let shared = Arc::new(ServerShared {
            lan_host: cert_san_host.clone(),
            allowed_hosts,
            relay_host,
            relay_port,
            bound_port,
            relay_mode,
            pairing_url: pairing_url.clone(),
            html_bytes: Arc::from(webxr_html_bytes()),
            pin_state,
            shared_snap,
            estop_pending,
            cmd_tx,
            bridge: Mutex::new(ControllerGestureBridge::default()),
            clients: Mutex::new(ClientsState::new()),
            sync_queue: OrchSyncQueue::new(),
            jpeg_tx,
            frames_composed: AtomicU64::new(0),
            xr_frames_received: AtomicU64::new(0),
            last_gate_sig: Mutex::new(None),
            session_rev_tx,
            _session_rev_rx: session_rev_rx_keepalive,
            stop_flag: AtomicBool::new(false),
            stop_tx,
            _stop_rx: stop_rx_keepalive,
            conn_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS)),
            ws_ping_interval,
            ws_read_timeout,
        });

        let fps = config.fps.clamp(1.0, 60.0);
        let frame_period = Duration::from_secs_f64(1.0 / fps);
        let jpeg_quality = config.jpeg_quality.clamp(40, 95);

        let rt_shared = Arc::clone(&shared);
        let acceptor = TlsAcceptor::from(tls_config);
        let runtime_thread = thread::Builder::new()
            .name("pico4-wss-rt".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_io()
                    .enable_time()
                    .thread_name("pico4-tokio")
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    let Ok(listener) = TcpListener::from_std(std_listener) else {
                        return;
                    };
                    let mut stop_rx = rt_shared.stop_tx.subscribe();
                    while !rt_shared.is_stopped() && !*stop_rx.borrow() {
                        tokio::select! {
                            biased;
                            res = stop_rx.changed() => {
                                if res.is_err() || *stop_rx.borrow() {
                                    break;
                                }
                            }
                            accepted = listener.accept() => {
                                let Ok((stream, _peer)) = accepted else {
                                    if rt_shared.is_stopped() {
                                        break;
                                    }
                                    tokio::time::sleep(Duration::from_millis(20)).await;
                                    continue;
                                };
                                let Ok(permit) = Arc::clone(&rt_shared.conn_sem).try_acquire_owned() else {
                                    drop(stream);
                                    continue;
                                };
                                let acc = acceptor.clone();
                                let sh = Arc::clone(&rt_shared);
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    handle_tls_connection(stream, acc, sh).await;
                                });
                            }
                        }
                    }
                    // Release listening socket immediately before brief close-frame wind-down.
                    drop(listener);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                });
            })
            .map_err(|e| {
                (
                    format!("启动 PICO 4 WSS 运行时线程失败：{e}"),
                    format!("Failed to spawn pico4-wss-rt thread: {e}"),
                )
            })?;

        let comp_shared = Arc::clone(&shared);
        let compositor_thread = thread::Builder::new()
            .name("pico4-compositor".into())
            .spawn(move || {
                run_compositor_loop(comp_shared, frame_period, jpeg_quality);
            })
            .map_err(|e| {
                shared.stop_flag.store(true, Ordering::Release);
                shared.stop_tx.send_replace(true);
                (
                    format!("启动 PICO 4 合成线程失败：{e}"),
                    format!("Failed to spawn pico4-compositor thread: {e}"),
                )
            })?;

        let sync_shared = Arc::clone(&shared);
        let sync_thread = thread::Builder::new()
            .name("pico4-orch-sync".into())
            .spawn(move || {
                run_sync_loop(sync_shared);
            })
            .map_err(|e| {
                shared.stop_flag.store(true, Ordering::Release);
                shared.stop_tx.send_replace(true);
                (
                    format!("启动 PICO 4 同步线程失败：{e}"),
                    format!("Failed to spawn pico4-orch-sync thread: {e}"),
                )
            })?;

        Ok(Self {
            info: Pico4StartInfo {
                bound_port,
                bind_host,
                lan_host: real_lan_host,
                relay_mode,
                relay_url: clean_relay,
                pairing_url,
                paired_full_url,
                pin_formatted: initial_pin_fmt,
                #[cfg(test)]
                cert_path: tls_bundle.cert_path,
            },
            shared,
            compositor_thread: Some(compositor_thread),
            sync_thread: Some(sync_thread),
            runtime_thread: Some(runtime_thread),
        })
    }

    pub fn rotate_pairing_pin(&self, reason: &'static str) -> PinInfo {
        if reason == "manual" {
            let info = self.shared.pin_state.unlock_and_rotate();
            self.shared.session_rev_tx.send_modify(|v| *v = v.wrapping_add(1));
            let txs: Vec<tokio_mpsc::Sender<CtrlMsg>> = {
                let g = self.shared.clients.lock().unwrap_or_else(|e| e.into_inner());
                g.clients.iter().map(|c| c.tx.clone()).collect()
            };
            for tx in txs {
                let _ = tx.try_send(CtrlMsg::Close);
            }
            info
        } else {
            self.shared.pin_state.rotate(reason)
        }
    }

    pub fn paired_full_url(&self) -> String {
        self.shared.paired_full_url()
    }

    #[cfg(test)]
    pub fn current_pin_formatted(&self) -> String {
        self.shared.pin_state.current_pin_formatted()
    }

    #[cfg(test)]
    pub fn expire_pin_now_for_test(&self) {
        self.shared.pin_state.expire_now_for_test();
    }

    #[cfg(test)]
    pub fn session_token(&self) -> String {
        self.shared.pin_state.session_token()
    }

    #[cfg(test)]
    pub fn bound_port(&self) -> u16 {
        self.info.bound_port
    }

    #[cfg(test)]
    pub fn frames_composed(&self) -> u64 {
        self.shared.frames_composed.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn xr_frames_received(&self) -> u64 {
        self.shared.xr_frames_received.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        if self.shared.stop_flag.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shared.sync_queue.signal_stop();
        {
            let g = self.shared.clients.lock().unwrap_or_else(|e| e.into_inner());
            for c in &g.clients {
                let _ = c.tx.try_send(CtrlMsg::Close);
            }
        }
        self.shared.stop_tx.send_replace(true);
        if let Some(t) = self.compositor_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.sync_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.runtime_thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Pico4WebXrServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_sync_loop(shared: Arc<ServerShared>) {
    while !shared.is_stopped() {
        let Some(batch) = shared.sync_queue.drain_wait(Duration::from_millis(50)) else {
            continue;
        };
        let gen_at_start = batch.gen;
        if let Some(pose) = batch.pose {
            if shared.sync_queue.current_gen() == gen_at_start && !shared.is_stopped() {
                let _ = shared.cmd_tx.send(WorkerMsg::Intent {
                    intent: UnifiedOrchIntent::SimVrUpdatePose(pose),
                    source: "pico4_xr",
                    reply: None,
                });
            }
        }
        if let Some(ts) = batch.tracking_state {
            if shared.sync_queue.current_gen() == gen_at_start && !shared.is_stopped() {
                let _ = shared.cmd_tx.send(WorkerMsg::Intent {
                    intent: UnifiedOrchIntent::SimVrSetTrackingState(ts),
                    source: "pico4_xr",
                    reply: None,
                });
            }
        }
        for act in batch.actions {
            if shared.sync_queue.current_gen() != gen_at_start || shared.is_stopped() {
                break;
            }
            let intent = match act {
                GestureAction::Estop => UnifiedOrchIntent::TriggerEstop,
                GestureAction::RecordToggle => {
                    UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::RecordToggle)
                }
                GestureAction::MarkStep => {
                    UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::MarkStep)
                }
                GestureAction::Calibrate => {
                    UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr)
                }
                GestureAction::Discard { pressed_early, .. } => {
                    UnifiedOrchIntent::ControllerDiscard { pressed_early }
                }
                GestureAction::StartBlocked
                | GestureAction::TrackingLost
                | GestureAction::TrackingOk => continue,
            };
            let _ = shared.cmd_tx.send(WorkerMsg::Intent {
                intent,
                source: "pico4_xr",
                reply: None,
            });
        }
        if let Some((_, _, force)) = batch.gate_push {
            if shared.sync_queue.current_gen() == gen_at_start && !shared.is_stopped() {
                shared.maybe_push_start_gate(Instant::now(), force);
            }
        }
    }
}

fn run_compositor_loop(shared: Arc<ServerShared>, frame_period: Duration, jpeg_quality: u8) {
    let mut comp = TripleViewCompositor::new(jpeg_quality);
    let mut cam_frames: HashMap<&'static str, Arc<NexusPreview>> = HashMap::new();
    let mut cam_seqs: HashMap<&'static str, u64> = HashMap::new();
    let mut cam_times: HashMap<&'static str, Instant> = HashMap::new();
    let mut next_tick = Instant::now();
    let mut last_status_push = Instant::now() - Duration::from_secs(1);

    while !shared.is_stopped() {
        let now = Instant::now();
        let snap_clone = {
            let guard = shared.shared_snap.read().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };

        let homed = {
            let mut b = shared.bridge.lock().unwrap_or_else(|e| e.into_inner());
            b.observe_studio_state(&snap_clone)
        };
        if homed {
            shared.maybe_push_start_gate(now, true);
        }

        for slot in ["head", "left_wrist", "right_wrist"] {
            if let Some(p) = select_profile_camera(&snap_clone, slot) {
                let prev_seq = cam_seqs.get(slot).copied().unwrap_or(0);
                if p.sequence > prev_seq || !cam_frames.contains_key(slot) {
                    cam_frames.insert(slot, Arc::clone(p));
                    cam_seqs.insert(slot, p.sequence);
                    cam_times.insert(slot, now);
                }
            }
        }

        let has_owner = shared
            .clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_controller
            .is_some();
        let live_gate = {
            let b = shared.bridge.lock().unwrap_or_else(|e| e.into_inner());
            b.latest_start_gate.clone()
        };

        let mut stale = Vec::new();
        let mut missing = Vec::new();
        for slot in ["head", "left_wrist", "right_wrist"] {
            match cam_times.get(slot) {
                None => missing.push(slot),
                Some(t) if now.duration_since(*t).as_secs_f64() > STALE_CAMERA_S => {
                    stale.push(slot);
                }
                Some(_) => {}
            }
        }

        comp.compose_rgb(
            cam_frames.get("head").map(Arc::as_ref),
            cam_frames.get("left_wrist").map(Arc::as_ref),
            cam_frames.get("right_wrist").map(Arc::as_ref),
            &snap_clone,
            if has_owner { Some(&live_gate) } else { None },
            &stale,
            &missing,
        );

        if let Ok(jpg) = comp.encode_jpeg() {
            let seq = shared.frames_composed.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = shared.jpeg_tx.send((seq, Arc::from(jpg)));
        }

        if now.duration_since(last_status_push) >= Duration::from_millis(250) {
            last_status_push = now;
            let _ = shared.pin_state.rotate_if_expired();
            let eff_gate = if has_owner {
                &live_gate
            } else {
                &snap_clone.start_gate
            };
            let (rec, gate, phase, robot) = normalize_hud_state(&snap_clone, eff_gate);
            let headline = snap_clone.next_step_guidance(false).headline;
            let payload = json!({
                "type": "status",
                "dsim_backend_id": snap_clone.dsim_backend_id,
                "rec_state": rec,
                "gate_state": gate,
                "phase": phase,
                "robot": robot,
                "headline": headline,
                "capture_stage": format!("{:?}", snap_clone.capture_stage),
                "home_seq": snap_clone.home_seq,
                "start_gate": eff_gate,
            })
            .to_string();
            shared.broadcast_text(&payload);
        }

        let eff_stage = match snap_clone.capture_stage {
            CaptureStage::Idle => format!("{:?}", snap_clone.guided_state),
            other => format!("{other:?}"),
        };
        let now_s = monotonic_secs(now);
        let (sched_haptic, timeout_res) = {
            let mut b = shared.bridge.lock().unwrap_or_else(|e| e.into_inner());
            let sh = b.haptics.poll_scheduled(now_s, eff_stage != "Recording");
            let tr = b.check_timeout(now_s);
            (sh, tr)
        };
        if let Some(h) = sched_haptic {
            shared.send_to_active_owner(h.to_string());
        }
        if let Some((pose, _act)) = timeout_res {
            shared.sync_queue.enqueue(
                Some(pose),
                Vec::new(),
                None,
                Some(TrackingState::Lost),
            );
        }

        next_tick += frame_period;
        let now_after = Instant::now();
        if next_tick > now_after {
            let mut rem = next_tick - now_after;
            while !rem.is_zero() && !shared.is_stopped() {
                let step = rem.min(Duration::from_millis(25));
                thread::sleep(step);
                rem = rem.saturating_sub(step);
            }
        } else {
            next_tick = now_after;
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_query_token(target: &str) -> Option<String> {
    let (_, query) = target.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "token" {
                return Some(percent_decode_simple(v));
            }
        }
    }
    None
}

fn percent_decode_simple(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

async fn write_http_response<W: AsyncWriteExt + Unpin>(
    stream: &mut W,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) {
    let hdr = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = tokio::time::timeout(WRITE_TIMEOUT, async {
        stream.write_all(hdr.as_bytes()).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        stream.flush().await
    })
    .await;
    let _ = stream.shutdown().await;
}

fn split_host_and_port(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#')) {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        if addr.is_empty() {
            return None;
        }
        let port = if after.is_empty() {
            None
        } else {
            let p_str = after.strip_prefix(':')?;
            if p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(p_str.parse::<u16>().ok()?)
        };
        return Some((addr.to_ascii_lowercase(), port));
    }
    if let Some((host, p_str)) = trimmed.rsplit_once(':') {
        if host.contains(':') {
            // Bare IPv6 address without brackets.
            return Some((trimmed.to_ascii_lowercase(), None));
        }
        if host.is_empty() || p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let port = p_str.parse::<u16>().ok()?;
        return Some((host.to_ascii_lowercase(), Some(port)));
    }
    Some((trimmed.to_ascii_lowercase(), None))
}

fn is_allowed_host_port(host: &str, port: Option<u16>, shared: &ServerShared) -> bool {
    let low = host.to_ascii_lowercase();
    if let (Some(ref rh), Some(rp)) = (&shared.relay_host, shared.relay_port) {
        if low == *rh {
            return matches!(port, None if rp == 443) || port == Some(rp) || port.is_none();
        }
    }
    if !shared.allowed_hosts.iter().any(|h| h == &low) {
        return false;
    }
    match port {
        None => true,
        Some(p) => p == shared.bound_port || p == 443,
    }
}

fn validate_origin_and_fetch_site(
    headers: &HashMap<String, String>,
    shared: &ServerShared,
) -> Result<(), &'static str> {
    if let Some(sfs) = headers.get("sec-fetch-site") {
        if sfs.trim().eq_ignore_ascii_case("cross-site") {
            return Err("Rejected cross-site request");
        }
    }
    if let Some(origin) = headers.get("origin") {
        let trimmed = origin.trim();
        let parsed = url::Url::parse(trimmed).map_err(|_| "Rejected invalid Origin header")?;
        if parsed.scheme() != "https" {
            return Err("Rejected non-HTTPS Origin header");
        }
        let raw_host = parsed
            .host_str()
            .ok_or("Rejected Origin header missing host")?;
        let host = raw_host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(raw_host)
            .to_ascii_lowercase();
        let port = parsed.port();
        if !is_allowed_host_port(&host, port, shared) {
            return Err("Rejected cross-origin request");
        }
    }
    Ok(())
}

fn is_json_content_type(ct: &str) -> bool {
    let low = ct.trim().to_ascii_lowercase();
    low == "application/json" || low.starts_with("application/json;")
}

async fn handle_tls_connection(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    shared: Arc<ServerShared>,
) {
    let _ = tcp.set_nodelay(true);
    let Ok(Ok(mut tls)) = tokio::time::timeout(Duration::from_secs(5), acceptor.accept(tcp)).await
    else {
        return;
    };

    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 4096];
    let header_end = match tokio::time::timeout(HEADER_READ_TIMEOUT, async {
        loop {
            if let Some(pos) = find_header_end(&buf) {
                return Ok::<Option<usize>, std::io::Error>(Some(pos));
            }
            if buf.len() >= MAX_HTTP_HEADER_BYTES {
                return Ok(None);
            }
            let n = tls.read(&mut tmp).await?;
            if n == 0 {
                return Ok(None);
            }
            buf.extend_from_slice(&tmp[..n]);
        }
    })
    .await
    {
        Ok(Ok(Some(pos))) => pos,
        _ => {
            return;
        }
    };

    let header_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        write_http_response(&mut tls, 400, "Bad Request", "text/plain", b"Bad request line").await;
        return;
    };
    let mut parts = req_line.split_whitespace();
    let (Some(method), Some(raw_target)) = (parts.next(), parts.next()) else {
        write_http_response(&mut tls, 400, "Bad Request", "text/plain", b"Bad request line").await;
        return;
    };
    let path = raw_target.split('?').next().unwrap_or(raw_target);
    let mut headers = HashMap::<String, String>::new();
    let mut saw_content_length = false;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            write_http_response(
                &mut tls,
                400,
                "Bad Request",
                "application/json",
                br#"{"ok":false,"error_code":"E_INPUT_INVALID","error":"Malformed header line"}"#,
            )
            .await;
            return;
        };
        if k.is_empty() || k != k.trim() || k.bytes().any(|b| b.is_ascii_whitespace()) {
            write_http_response(
                &mut tls,
                400,
                "Bad Request",
                "application/json",
                br#"{"ok":false,"error_code":"E_INPUT_INVALID","error":"Invalid header field name"}"#,
            )
            .await;
            return;
        }
        let key = k.to_ascii_lowercase();
        if key == "transfer-encoding" {
            write_http_response(
                &mut tls,
                400,
                "Bad Request",
                "application/json",
                br#"{"ok":false,"error_code":"E_INPUT_INVALID","error":"Transfer-Encoding not supported"}"#,
            )
            .await;
            return;
        }
        if key == "content-length" {
            if saw_content_length {
                write_http_response(
                    &mut tls,
                    400,
                    "Bad Request",
                    "application/json",
                    br#"{"ok":false,"error_code":"E_INPUT_INVALID","recoverable":false,"error":"Duplicate Content-Length"}"#,
                )
                .await;
                return;
            }
            saw_content_length = true;
        }
        headers.insert(key, v.trim().to_string());
    }

    // Validate required Host header against bound LAN IP, loopback, or configured relay host.
    let host_ok = headers
        .get("host")
        .and_then(|h| split_host_and_port(h))
        .is_some_and(|(h, p)| is_allowed_host_port(&h, p, &shared));
    if !host_ok {
        write_http_response(
            &mut tls,
            403,
            "Forbidden",
            "application/json",
            br#"{"ok":false,"error_code":"E_FORBIDDEN","recoverable":false,"error":"Invalid Host header"}"#,
        )
        .await;
        return;
    }

    let presented_token = {
        let q = parse_query_token(raw_target);
        let bearer = headers
            .get("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::to_string);
        q.or(bearer).unwrap_or_default()
    };
    let session_rev_rx = shared.session_rev_tx.subscribe();
    let has_valid_token = shared.pin_state.verify_token(&presented_token);

    let is_ws_upgrade = headers
        .get("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        && (path == "/ws" || path == "/");

    if is_ws_upgrade {
        if let Err(reason) = validate_origin_and_fetch_site(&headers, &shared) {
            let body = json!({
                "ok": false,
                "error_code": "E_FORBIDDEN",
                "recoverable": false,
                "error": reason,
            })
            .to_string();
            write_http_response(&mut tls, 403, "Forbidden", "application/json", body.as_bytes()).await;
            return;
        }
        if !has_valid_token {
            write_http_response(
                &mut tls,
                401,
                "Unauthorized",
                "application/json",
                br#"{"ok":false,"error_code":"E_UNAUTHORIZED","recoverable":true,"error":"invalid session token"}"#,
            )
            .await;
            return;
        }
        let Some(ws_key) = headers.get("sec-websocket-key") else {
            write_http_response(
                &mut tls,
                400,
                "Bad Request",
                "text/plain",
                b"Missing Sec-WebSocket-Key",
            )
            .await;
            return;
        };
        let accept = ws_accept_key(ws_key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        if tokio::time::timeout(WRITE_TIMEOUT, async {
            tls.write_all(resp.as_bytes()).await?;
            tls.flush().await
        })
        .await
        .is_err()
        {
            return;
        }
        run_ws_session(tls, shared, presented_token, session_rev_rx).await;
        return;
    }

    if method == "POST" && path == "/api/pair" {
        if let Err(reason) = validate_origin_and_fetch_site(&headers, &shared) {
            let body = json!({
                "ok": false,
                "error_code": "E_FORBIDDEN",
                "recoverable": false,
                "error": reason,
            })
            .to_string();
            write_http_response(&mut tls, 403, "Forbidden", "application/json", body.as_bytes()).await;
            return;
        }
        let ct_ok = headers
            .get("content-type")
            .is_some_and(|ct| is_json_content_type(ct));
        if !ct_ok {
            write_http_response(
                &mut tls,
                415,
                "Unsupported Media Type",
                "application/json",
                br#"{"ok":false,"error_code":"E_UNSUPPORTED_MEDIA_TYPE","recoverable":false,"error":"Content-Type must be application/json"}"#,
            )
            .await;
            return;
        }
        let raw_len = headers.get("content-length").map(String::as_str).unwrap_or("").trim();
        if raw_len.is_empty() || !raw_len.bytes().all(|b| b.is_ascii_digit()) {
            write_http_response(
                &mut tls,
                400,
                "Bad Request",
                "application/json",
                br#"{"ok":false,"error_code":"E_INPUT_INVALID","recoverable":false,"error":"Missing Content-Length"}"#,
            )
            .await;
            return;
        }
        let Ok(content_len) = raw_len.parse::<usize>() else {
            write_http_response(
                &mut tls,
                400,
                "Bad Request",
                "application/json",
                br#"{"ok":false,"error_code":"E_INPUT_INVALID","recoverable":false,"error":"Invalid body length"}"#,
            )
            .await;
            return;
        };
        if content_len == 0 || content_len > MAX_PAIR_BODY_BYTES {
            write_http_response(
                &mut tls,
                400,
                "Bad Request",
                "application/json",
                br#"{"ok":false,"error_code":"E_INPUT_INVALID","recoverable":false,"error":"Invalid body length"}"#,
            )
            .await;
            return;
        }
        let mut body = buf[header_end + 4..].to_vec();
        if body.len() < content_len {
            let need = content_len - body.len();
            let mut rem = vec![0u8; need];
            let read_res = tokio::time::timeout(BODY_READ_TIMEOUT, tls.read_exact(&mut rem)).await;
            if !matches!(read_res, Ok(Ok(_))) {
                write_http_response(
                    &mut tls,
                    400,
                    "Bad Request",
                    "application/json",
                    br#"{"ok":false,"error_code":"E_INPUT_INVALID","recoverable":false,"error":"Truncated body"}"#,
                )
                .await;
                return;
            }
            body.extend_from_slice(&rem);
        }
        body.truncate(content_len);
        let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
            write_http_response(
                &mut tls,
                400,
                "Bad Request",
                "application/json",
                br#"{"ok":false,"error_code":"E_INPUT_INVALID","recoverable":false,"error":"Invalid JSON"}"#,
            )
            .await;
            return;
        };
        let pin_str = payload
            .as_object()
            .and_then(|o| o.get("pin"))
            .and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .unwrap_or_default();
        let (status, resp_val) = shared.pin_state.verify(&pin_str);
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            429 => "Too Many Requests",
            _ => "Error",
        };
        let out = resp_val.to_string();
        write_http_response(&mut tls, status, reason, "application/json", out.as_bytes()).await;
        return;
    }

    if method != "GET" {
        write_http_response(
            &mut tls,
            405,
            "Method Not Allowed",
            "application/json",
            br#"{"error":"method not allowed"}"#,
        )
        .await;
        return;
    }

    match path {
        "/" | "/index.html" => {
            if has_valid_token {
                write_http_response(
                    &mut tls,
                    200,
                    "OK",
                    "text/html; charset=utf-8",
                    &shared.html_bytes,
                )
                .await;
            } else {
                let _ = shared.pin_state.rotate_if_expired();
                write_http_response(
                    &mut tls,
                    200,
                    "OK",
                    "text/html; charset=utf-8",
                    PAIRING_KEYPAD_HTML,
                )
                .await;
            }
        }
        "/health" => {
            // Unauthenticated health MUST NEVER leak pin, session_token, or paired_full_url.
            let (ws_clients, vr_clients) = {
                let g = shared.clients.lock().unwrap_or_else(|e| e.into_inner());
                let vc = g.clients.iter().filter(|c| c.in_vr).count();
                (g.clients.len(), vc)
            };
            let dsim_backend_id = shared
                .shared_snap
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .dsim_backend_id
                .clone();
            let body = json!({
                "ok": true,
                "service": "pico4_xr_rust",
                "lan_ip": shared.lan_host,
                "port": shared.bound_port,
                "auth_required": true,
                "relay_mode": shared.relay_mode,
                "dsim_backend_id": dsim_backend_id,
                "frames_composed": shared.frames_composed.load(Ordering::Relaxed),
                "xr_frames_received": shared.xr_frames_received.load(Ordering::Relaxed),
                "ws_clients": ws_clients,
                "vr_clients": vr_clients,
            })
            .to_string();
            write_http_response(&mut tls, 200, "OK", "application/json", body.as_bytes()).await;
        }
        "/api/triple_view.jpg" => {
            if !has_valid_token {
                write_http_response(
                    &mut tls,
                    401,
                    "Unauthorized",
                    "application/json",
                    br#"{"error":"invalid session token"}"#,
                )
                .await;
                return;
            }
            let jpg = shared.jpeg_tx.borrow().1.clone();
            if jpg.is_empty() {
                write_http_response(&mut tls, 503, "Service Unavailable", "text/plain", b"No frame yet").await;
            } else {
                write_http_response(&mut tls, 200, "OK", "image/jpeg", &jpg).await;
            }
        }
        "/api/state" => {
            if !has_valid_token {
                write_http_response(
                    &mut tls,
                    401,
                    "Unauthorized",
                    "application/json",
                    br#"{"error":"invalid session token"}"#,
                )
                .await;
                return;
            }
            let mut val = shared
                .shared_snap
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .to_web_json();
            let has_owner = shared
                .clients
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active_controller
                .is_some();
            if has_owner {
                let gate = shared
                    .bridge
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .latest_start_gate
                    .clone();
                if let Value::Object(ref mut m) = val {
                    m.insert("start_gate".into(), json!(gate));
                }
            }
            let body = val.to_string();
            write_http_response(&mut tls, 200, "OK", "application/json", body.as_bytes()).await;
        }
        "/ws" => {
            if !has_valid_token {
                write_http_response(
                    &mut tls,
                    401,
                    "Unauthorized",
                    "application/json",
                    br#"{"error":"invalid session token"}"#,
                )
                .await;
            } else {
                write_http_response(
                    &mut tls,
                    400,
                    "Bad Request",
                    "application/json",
                    br#"{"error":"websocket upgrade required"}"#,
                )
                .await;
            }
        }
        _ => {
            write_http_response(
                &mut tls,
                404,
                "Not Found",
                "application/json",
                br#"{"error":"not found"}"#,
            )
            .await;
        }
    }
}

async fn run_ws_session(
    tls: tokio_rustls::server::TlsStream<TcpStream>,
    shared: Arc<ServerShared>,
    presented_token: String,
    mut session_rev_rx: tokio::sync::watch::Receiver<u64>,
) {
    let (mut reader, mut writer) = tokio::io::split(tls);
    let (ctrl_tx, mut ctrl_rx) = tokio_mpsc::channel::<CtrlMsg>(32);
    let client_id = {
        let mut g = shared.clients.lock().unwrap_or_else(|e| e.into_inner());
        let id = g.next_id;
        g.next_id += 1;
        g.clients.push(ClientSlot {
            id,
            in_vr: false,
            prev_left_x: false,
            label: "Browser".into(),
            tx: ctrl_tx.clone(),
        });
        id
    };
    // Close revocation race between HTTP token verification and ClientSlot registration.
    if session_rev_rx.has_changed().unwrap_or(true)
        || !shared.pin_state.verify_token(&presented_token)
    {
        cleanup_client(&shared, client_id);
        return;
    }

    let mut jpeg_rx = shared.jpeg_tx.subscribe();
    let initial_jpg = jpeg_rx.borrow_and_update().1.clone();
    if !initial_jpg.is_empty() {
        if tokio::time::timeout(WRITE_TIMEOUT, write_ws_frame(&mut writer, OP_BINARY, &initial_jpg))
            .await
            .is_err()
        {
            cleanup_client(&shared, client_id);
            return;
        }
    }

    let (session_close_tx, mut session_close_rx) = tokio::sync::watch::channel(false);
    let writer_shared = Arc::clone(&shared);
    let mut writer_task = tokio::spawn(async move {
        let mut stop_rx = writer_shared.stop_tx.subscribe();
        while !*stop_rx.borrow() && !*session_close_rx.borrow() {
            tokio::select! {
                biased;
                res = stop_rx.changed() => {
                    if res.is_err() || *stop_rx.borrow() {
                        let _ = tokio::time::timeout(Duration::from_millis(200), write_ws_frame(&mut writer, OP_CLOSE, &[])).await;
                        break;
                    }
                }
                res = session_close_rx.changed() => {
                    if res.is_err() || *session_close_rx.borrow() {
                        let _ = tokio::time::timeout(Duration::from_millis(200), write_ws_frame(&mut writer, OP_CLOSE, &[])).await;
                        break;
                    }
                }
                ctrl = ctrl_rx.recv() => {
                    match ctrl {
                        Some(CtrlMsg::Text(t)) => {
                            if !matches!(tokio::time::timeout(WRITE_TIMEOUT, write_ws_frame(&mut writer, OP_TEXT, t.as_bytes())).await, Ok(Ok(()))) {
                                break;
                            }
                        }
                        Some(CtrlMsg::Ping(p)) => {
                            if !matches!(tokio::time::timeout(WRITE_TIMEOUT, write_ws_frame(&mut writer, OP_PING, &p)).await, Ok(Ok(()))) {
                                break;
                            }
                        }
                        Some(CtrlMsg::Pong(p)) => {
                            if !matches!(tokio::time::timeout(WRITE_TIMEOUT, write_ws_frame(&mut writer, OP_PONG, &p)).await, Ok(Ok(()))) {
                                break;
                            }
                        }
                        Some(CtrlMsg::Close) | None => {
                            let _ = tokio::time::timeout(Duration::from_millis(200), write_ws_frame(&mut writer, OP_CLOSE, &[])).await;
                            break;
                        }
                    }
                }
                changed = jpeg_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let jpg = jpeg_rx.borrow().1.clone();
                    if jpg.is_empty() {
                        continue;
                    }
                    if !matches!(tokio::time::timeout(WRITE_TIMEOUT, write_ws_frame(&mut writer, OP_BINARY, &jpg)).await, Ok(Ok(()))) {
                        break;
                    }
                }
            }
        }
        let _ = writer.shutdown().await;
    });

    let mut reader_stop_rx = shared.stop_tx.subscribe();
    let mut decoder = WsFrameDecoder::new();
    let mut scratch = [0u8; 4096];
    let mut ping_timer = tokio::time::interval(shared.ws_ping_interval);
    ping_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume initial immediate tick so first ping fires after ws_ping_interval.
    ping_timer.tick().await;
    let mut awaiting_pong = false;
    let mut last_rx = Instant::now();

    'session: while !shared.is_stopped() && !*reader_stop_rx.borrow() {
        tokio::select! {
            biased;
            res = reader_stop_rx.changed() => {
                if res.is_err() || *reader_stop_rx.borrow() {
                    break;
                }
            }
            res = session_rev_rx.changed() => {
                if res.is_ok() {
                    break;
                }
            }
            _ = ping_timer.tick() => {
                if awaiting_pong || last_rx.elapsed() >= shared.ws_read_timeout {
                    break 'session;
                }
                awaiting_pong = true;
                if ctrl_tx.try_send(CtrlMsg::Ping(b"hb".to_vec())).is_err() {
                    break;
                }
            }
            read_res = reader.read(&mut scratch) => {
                match read_res {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if decoder.push_bytes(&scratch[..n]).is_err() {
                            break;
                        }
                        loop {
                            match decoder.next_frame() {
                                Ok(None) => break,
                                Ok(Some(WsIncoming::Close)) | Err(_) => break 'session,
                                Ok(Some(WsIncoming::Ping(payload))) => {
                                    last_rx = Instant::now();
                                    let _ = ctrl_tx.try_send(CtrlMsg::Pong(payload));
                                }
                                Ok(Some(WsIncoming::Pong(_))) => {
                                    last_rx = Instant::now();
                                    awaiting_pong = false;
                                }
                                Ok(Some(WsIncoming::Text(text))) => {
                                    last_rx = Instant::now();
                                    shared.handle_ws_text(client_id, &text);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Release controller ownership immediately so a stalled peer socket cannot block eviction.
    cleanup_client(&shared, client_id);
    let _ = session_close_tx.send(true);
    let _ = ctrl_tx.try_send(CtrlMsg::Close);
    drop(ctrl_tx);
    if tokio::time::timeout(Duration::from_millis(500), &mut writer_task)
        .await
        .is_err()
    {
        writer_task.abort();
    }
}

fn cleanup_client(shared: &ServerShared, client_id: u64) {
    shared.release_controller(client_id);
    {
        let mut g = shared.clients.lock().unwrap_or_else(|e| e.into_inner());
        g.clients.retain(|c| c.id != client_id);
    }
    shared.sync_client_connectivity(false);
}

#[allow(dead_code)]
fn _assert_sync_send_socketaddr(_: SocketAddr) {}
