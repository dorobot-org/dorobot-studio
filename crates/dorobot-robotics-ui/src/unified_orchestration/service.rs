//! Non-blocking host service owning ARP/Zenoh/DSIM transports and the virtual VR session.

use super::{
    dsim_ext::{
        encode_wire_joint_command, get_camera_info, get_health_publish_hz,
        send_verified_dsim_frame, set_camera_orbit, DsimCameraOrbit, WireJointCommand, TAG_VR_POSE,
    },
    pico4_xr::{Pico4ServerConfig, Pico4WebXrServer},
    profile_control_spec,
    sim_loopback::{LiveSimFeed, SimLoopbackHost},
    web_vr::WebVrServer,
    CaptureStage, DsimOrbitState, ExecutionEngineKind, SequenceRunPhase, SequenceStepReceipt,
    SimVrGesture, SimVrPose, SimWorkspaceState, StartGateStatus, UnifiedOrchError,
    UnifiedOrchIntent, UnifiedOrchSnapshot, UnifiedSequenceStep, VrInputSource,
    START_ALIGN_TOLERANCE_M,
};
use crate::{
    closed_loop::RobotProfileId,
    managed_services::{
        discover_python, find_available_port_pair, list_lan_ipv4_candidates,
        probe_http_health_json, probe_service_dependencies, resolve_allowlisted_script,
        resolve_studio_root, spawn_dsim_with_gl_fallback, ManagedChild, ManagedServiceKind,
        ManagedServicePhase, ServiceOwnership,
    },
};
use dorobot_studio_core::{
    api::nexus::NexusPreview,
    arp_backend::{
        new_stop_id, ArpError, ArpRemoteBackend, ArpRemoteControl, ArpState, ArpWsClient,
        TeleopMode,
    },
    collection_task_client::CollectionTask,
    guided_session::{
        action_joint_topic, joint_state_topic, monotonic_ns, recorder_command_topic,
        recorder_status_topic, tracking_status_topic, xr_gesture_topic, GuidedCollectionSession,
        GuidedState, JointTelemetry, RecorderCmd, RecorderState, RecorderStatus, SafetyState,
        TrackingState, TrackingStatus,
    },
    robot_state::{
        parse_robot_state, robot_state_topic, GateState, NewestSent, RobotStateMsg, Sent,
        StatusAge,
    },
};
use dorobot_sim_protocol::{
    ClientError, ControlAction, DsimError, DsimFrame, SimControlError, StudioSimClient, TAG_IMAGE,
    TAG_JOINT_COMMAND, TAG_JOINT_STATE, TAG_TIME,
};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc, Mutex, RwLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use zenoh::{handlers::RingChannel, pubsub::Subscriber, sample::Sample, Wait};

const MAX_TRACE: usize = 64;
const MAX_ROBOT_STATE_QUEUE: usize = 32;
const DISCARD_SETTLE_DURATION: Duration = Duration::from_secs(2);
const GRASP_RADIUS_M: f32 = 0.15;

struct ArrivedRobotState {
    msg: RobotStateMsg,
    at: Instant,
    received: Instant,
}

fn is_robot_state_estopped(msg: &RobotStateMsg) -> bool {
    msg.gate_state == GateState::Estopped || msg.robot_state.as_deref() == Some("ESTOPPED")
}

#[derive(Default)]
struct RobotStateInbox {
    queue: VecDeque<ArrivedRobotState>,
    newest: NewestSent,
}

struct RearmDrainResult {
    pre_rearm: Vec<ArrivedRobotState>,
    post_marker_in_rpc: Vec<ArrivedRobotState>,
    post_marker_same_host_at: Option<Instant>,
}

impl RobotStateInbox {
    fn push(&mut self, sample: ArrivedRobotState) {
        if !self.newest.admits(&sample.msg) {
            return;
        }
        if self.queue.len() >= MAX_ROBOT_STATE_QUEUE {
            // Preserve unhandled ESTOPPED frames by evicting the oldest non-estopped frame first.
            if let Some(pos) = self
                .queue
                .iter()
                .position(|s| !is_robot_state_estopped(&s.msg))
            {
                self.queue.remove(pos);
            } else {
                self.queue.pop_front();
            }
        }
        self.queue.push_back(sample);
    }

    /// Drain frames known to precede the completed rearm RPC (`received <= after_rpc`).
    /// Frames with `received > after_rpc` stay queued so they are evaluated against `rearm_fence`.
    /// Within the RPC window `(before_rpc, after_rpc]`:
    /// - when a dated non-`ESTOPPED` frame `M` with a non-empty `boot` id exists (and on same-host
    ///   Linux, `M.at > before_rpc`), the LAST such frame acts as the causal marker: an earlier
    ///   `ESTOPPED` frame is drained as `pre_rearm` only when it shares `M`'s `boot` id (so
    ///   `NewestSent` proved `mono_ns <= M`) and, on same-host Linux, `at <= M.at`. Cross-boot or
    ///   undated `ESTOPPED` frames stay in `post_marker_in_rpc` fail-closed.
    /// - when NO dated non-`ESTOPPED` marker exists (non-RNC/1 gates that omit `sent`, whose
    ///   `_rearm` RPC emits `ESTOPPED` while waiting for the driver release ack), all `in_rpc`
    ///   frames drain into `pre_rearm`; post-RPC freshness relies on the periodic (<= 500 ms)
    ///   `robot.state` frames arriving after `after_rpc` being evaluated against `rearm_fence`
    ///   (where any undated post-RPC `ESTOPPED` fails closed and re-latches immediately).
    /// Note: on remote-host dated streams lacking a gateway rearm epoch, a late pre-rearm frame
    /// with a newer `mono_ns` still fails closed conservatively and may require retrying rearm.
    fn drain_pre_rearm(&mut self, before_rpc: Instant, after_rpc: Instant) -> RearmDrainResult {
        let mut window = Vec::new();
        while let Some(front) = self.queue.front() {
            if front.received <= after_rpc {
                if let Some(item) = self.queue.pop_front() {
                    window.push(item);
                }
            } else {
                break;
            }
        }
        let mut pre_rearm = Vec::new();
        let mut in_rpc = Vec::new();
        for item in window {
            if item.received <= before_rpc {
                pre_rearm.push(item);
            } else {
                in_rpc.push(item);
            }
        }
        let marker_idx = in_rpc.iter().rposition(|s| {
            !is_robot_state_estopped(&s.msg)
                && s.msg
                    .sent()
                    .is_some_and(|sent| sent.boot.is_some() && (!sent.is_here() || s.at > before_rpc))
        });
        let mut post_marker_in_rpc = Vec::new();
        let mut post_marker_same_host_at = None;
        if let Some(k) = marker_idx {
            let marker_boot = in_rpc[k]
                .msg
                .sent()
                .and_then(|s| s.boot.as_deref())
                .map(str::to_owned);
            let marker_is_here = in_rpc[k].msg.sent().is_some_and(Sent::is_here);
            let marker_at = in_rpc[k].at;
            if marker_is_here {
                post_marker_same_host_at = Some(marker_at);
            }
            for (idx, item) in in_rpc.into_iter().enumerate() {
                if idx > k {
                    post_marker_in_rpc.push(item);
                } else if is_robot_state_estopped(&item.msg) {
                    let same_boot_ordered = item.msg.sent().is_some_and(|sent| {
                        sent.boot.is_some()
                            && sent.boot.as_deref() == marker_boot.as_deref()
                            && (!marker_is_here || item.at <= marker_at)
                    });
                    if same_boot_ordered {
                        pre_rearm.push(item);
                    } else {
                        post_marker_in_rpc.push(item);
                    }
                } else {
                    pre_rearm.push(item);
                }
            }
        } else {
            // Non-RNC/1 gates omit `sent` and emit ESTOPPED while `_rearm` waits for driver ack;
            // drain all in-RPC frames and rely on post-RPC frames against `rearm_fence` to re-latch.
            pre_rearm.extend(in_rpc);
        }
        RearmDrainResult {
            pre_rearm,
            post_marker_in_rpc,
            post_marker_same_host_at,
        }
    }

    fn drain_all(&mut self) -> Vec<ArrivedRobotState> {
        self.queue.drain(..).collect()
    }
}

#[derive(Clone, Debug)]
struct RearmFence {
    rearmed_at: Instant,
    last_sent_before_rearm: Option<Sent>,
    last_stop_confirmed_before_rearm: Option<bool>,
}

/// Uses `Sent`/`counts_from` and `NewestSent` with orchestration-specific rearm freshness
/// filtering (does NOT claim exact equivalence with `real_teleop/safety.rs::answers_stop`).
/// - **Consistent fail-closed robot-only `ESTOPPED`**: `gate_state == Estopped` and robot-only
///   `robot_state == "ESTOPPED"` (including when a driver stops reporting and `status_age_ms`
///   grows stale) follow the exact same rule on both same-host and remote branches so Studio
///   never stays `Connected` on a latched driver E-STOP.
/// - **Same-host Linux (`sent.is_here()`)**: `CLOCK_MONOTONIC` (`sample.at > fence.rearmed_at`)
///   separates late pre-rearm frames from post-rearm frames even with identical sticky
///   `stop_request` ids.
/// - **Remote-host / Windows / macOS / undated streams**: lacking a gateway-provided rearm
///   boundary, post-rearm arrivals fail closed conservatively. A late pre-rearm `ESTOPPED`
///   arriving after the WS reply may require retrying `RearmAndReset`, which recovers because
///   `snap.stop_confirmed` stays true and `rearm_disarmed` fetches a fresh `control_epoch` via
///   `gateway_stop()`.
/// - **Driver E-STOP clearing**: verified against `dorobot/nodes/robot_gate/core.py` (`_rearm`
///   sends `release` and blocks until the driver acknowledges `RUNNING`/`HOLDING`), so G1
///   `rearm_disarmed` clears driver-side E-STOP without requiring `stand_up_reset`.
fn is_post_rearm_estop_fresh(fence: &RearmFence, sample: &ArrivedRobotState) -> bool {
    let stop_confirmed_changed = matches!(
        (
            fence.last_stop_confirmed_before_rearm,
            sample.msg.robot.as_ref().map(|r| r.stop_confirmed),
        ),
        (Some(prev), Some(cur)) if prev != cur
    ) || matches!(
        (
            fence.last_stop_confirmed_before_rearm,
            sample.msg.robot.as_ref().map(|r| r.stop_confirmed),
        ),
        (None, Some(true))
    );
    if let Some(sent) = sample.msg.sent() {
        if sent.is_here() {
            return sample.at > fence.rearmed_at;
        }
        if sample.received <= fence.rearmed_at {
            return false;
        }
        if let Some(prev) = &fence.last_sent_before_rearm {
            if sent.boot.is_some()
                && sent.boot == prev.boot
                && sent.mono_ns <= prev.mono_ns
                && !stop_confirmed_changed
            {
                return false;
            }
        }
        return true;
    }
    sample.received > fence.rearmed_at || stop_confirmed_changed
}

/// Decide whether a non-`ESTOPPED` `robot.state` frame is strictly newer than the last completed
/// rearm so stale pre-rearm frames cannot prematurely clear `rearm_fence`.
fn is_post_rearm_non_estop_fresh(fence: &RearmFence, sample: &ArrivedRobotState) -> bool {
    if let Some(sent) = sample.msg.sent() {
        if sent.is_here() {
            return sample.at > fence.rearmed_at;
        }
        if sample.received <= fence.rearmed_at {
            return false;
        }
        if let Some(prev) = &fence.last_sent_before_rearm {
            if sent.boot.is_some() && sent.boot == prev.boot && sent.mono_ns <= prev.mono_ns {
                return false;
            }
        }
        return true;
    }
    sample.received > fence.rearmed_at
}
const GRASP_CLOSE_THRESHOLD: f32 = 0.65;
const GRASP_RELEASE_THRESHOLD: f32 = 0.35;
const TARGET_PLACE_RADIUS_M: f32 = 0.14;

pub(crate) struct PendingDsimOrbit {
    azimuth: f64,
    elevation: f64,
    distance: f64,
    lookat: [f64; 3],
    reset: bool,
    source: &'static str,
}

pub(crate) struct ManagedDsimLaunch {
    child: Option<ManagedChild>,
    ownership: ServiceOwnership,
    endpoint: String,
    pid: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackedRearmMode {
    HostEpoch {
        expected_epoch: u64,
        expected_backend_epoch: u64,
    },
    BackendOnlyIfEstopped {
        expected_host_epoch: u64,
        expected_backend_epoch: u64,
    },
    VerifyAlreadyCleared {
        expected_host_epoch: u64,
        expected_backend_epoch: u64,
    },
}

pub(crate) enum WorkerMsg {
    Intent {
        intent: UnifiedOrchIntent,
        source: &'static str,
        reply: Option<Sender<Result<UnifiedOrchSnapshot, UnifiedOrchError>>>,
    },
    TrackedRearm {
        mode: TrackedRearmMode,
        source: &'static str,
        reply: Sender<Result<UnifiedOrchSnapshot, UnifiedOrchError>>,
    },
    ManagedDsimReady {
        gen: u64,
        output_root: PathBuf,
        task_title: String,
        result: Result<ManagedDsimLaunch, (String, String, UnifiedOrchError)>,
    },
    Pico4PinUpdated(Option<String>),
    OrbitPending,
    Shutdown,
}

pub struct UnifiedOrchService {
    state: UnifiedOrchSnapshot,
    shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
    shared_backend_estop_epoch: Arc<AtomicU64>,
    #[cfg(test)]
    robot_state_rx_count: Arc<AtomicU64>,
    #[cfg(test)]
    noop_external_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    estop_pending: Arc<AtomicBool>,
    pending_orbit: Arc<Mutex<Option<PendingDsimOrbit>>>,
    orbit_notified: Arc<AtomicBool>,
    tx: Option<Sender<WorkerMsg>>,
    rx: Option<Receiver<UnifiedOrchSnapshot>>,
    thread: Option<JoinHandle<()>>,
}

impl Default for UnifiedOrchService {
    fn default() -> Self {
        Self::new()
    }
}

impl UnifiedOrchService {
    pub fn new() -> Self {
        Self::new_inner(
            #[cfg(test)]
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(pico4_cert_dir: PathBuf) -> Self {
        Self::new_inner(Some(pico4_cert_dir))
    }

    #[cfg(test)]
    pub(super) fn dispatch_with_reply(
        &self,
        intent: UnifiedOrchIntent,
    ) -> mpsc::Receiver<Result<UnifiedOrchSnapshot, UnifiedOrchError>> {
        let (reply_tx, reply_rx) = mpsc::channel();
        if matches!(
            intent,
            UnifiedOrchIntent::TriggerEstop
                | UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::BothPalmsStop)
        ) {
            self.estop_pending.store(true, Ordering::SeqCst);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(WorkerMsg::Intent {
                intent,
                source: "test",
                reply: Some(reply_tx),
            });
        }
        reply_rx
    }

    #[cfg(test)]
    pub(super) fn estop_pending_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.estop_pending)
    }

    #[cfg(test)]
    pub(super) fn set_noop_external_hook(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .noop_external_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    fn new_inner(#[cfg(test)] pico4_test_cert_dir: Option<PathBuf>) -> Self {
        let initial = UnifiedOrchSnapshot::default();
        let shared_snap = Arc::new(RwLock::new(initial.clone()));
        let shared_backend_estop_epoch = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let robot_state_rx_count = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let noop_external_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> =
            Arc::new(Mutex::new(None));
        let estop_pending = Arc::new(AtomicBool::new(false));
        let pending_orbit = Arc::new(Mutex::new(None));
        let orbit_notified = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (snap_tx, snap_rx) = mpsc::channel();
        let worker_tx = cmd_tx.clone();
        let worker_shared = Arc::clone(&shared_snap);
        let worker_shared_backend_epoch = Arc::clone(&shared_backend_estop_epoch);
        #[cfg(test)]
        let worker_rx_count = Arc::clone(&robot_state_rx_count);
        #[cfg(test)]
        let worker_noop_hook = Arc::clone(&noop_external_hook);
        let worker_estop = Arc::clone(&estop_pending);
        let worker_orbit = Arc::clone(&pending_orbit);
        let worker_orbit_flag = Arc::clone(&orbit_notified);
        let thread = thread::Builder::new()
            .name("unified-orch-worker".into())
            .spawn(move || {
                run_worker(
                    cmd_rx,
                    snap_tx,
                    worker_tx,
                    worker_shared,
                    worker_shared_backend_epoch,
                    worker_estop,
                    worker_orbit,
                    worker_orbit_flag,
                    #[cfg(test)]
                    pico4_test_cert_dir,
                    #[cfg(test)]
                    worker_rx_count,
                    #[cfg(test)]
                    worker_noop_hook,
                )
            })
            .ok();
        Self {
            state: initial,
            shared_snap,
            shared_backend_estop_epoch,
            #[cfg(test)]
            robot_state_rx_count,
            #[cfg(test)]
            noop_external_hook,
            estop_pending,
            pending_orbit,
            orbit_notified,
            tx: Some(cmd_tx),
            rx: Some(snap_rx),
            thread,
        }
    }

    pub fn state(&self) -> &UnifiedOrchSnapshot {
        &self.state
    }

    #[cfg(test)]
    pub(crate) fn shared_snapshot(&self) -> Arc<RwLock<UnifiedOrchSnapshot>> {
        Arc::clone(&self.shared_snap)
    }

    pub(crate) fn rearm_state_snapshot(&self) -> (UnifiedOrchSnapshot, u64) {
        let guard = self.shared_snap.read().unwrap_or_else(|e| e.into_inner());
        let epoch = self.shared_backend_estop_epoch.load(Ordering::Acquire);
        (guard.clone(), epoch)
    }

    pub(crate) fn dispatch_tracked_rearm_with_reply(
        &self,
        mode: TrackedRearmMode,
    ) -> Result<mpsc::Receiver<Result<UnifiedOrchSnapshot, UnifiedOrchError>>, String> {
        let Some(tx) = &self.tx else {
            return Err("[E_ORCH_UNREACHABLE] Unified orchestration worker stopped".into());
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(WorkerMsg::TrackedRearm {
            mode,
            source: "sim_ui",
            reply: reply_tx,
        })
        .map_err(|_| "[E_ORCH_UNREACHABLE] Unified orchestration worker stopped".to_string())?;
        Ok(reply_rx)
    }

    #[cfg(test)]
    pub(crate) fn robot_state_rx_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.robot_state_rx_count)
    }

    pub fn dispatch(&mut self, intent: UnifiedOrchIntent) {
        self.dispatch_from(intent, "sim_ui");
    }

    pub fn dispatch_from(&mut self, intent: UnifiedOrchIntent, source: &'static str) {
        if matches!(
            intent,
            UnifiedOrchIntent::TriggerEstop
                | UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::BothPalmsStop)
        ) {
            self.estop_pending.store(true, Ordering::SeqCst);
        }
        if let UnifiedOrchIntent::SetDsimOrbit {
            azimuth,
            elevation,
            distance,
            lookat,
            reset,
        } = intent
        {
            if let Ok(mut slot) = self.pending_orbit.lock() {
                *slot = Some(PendingDsimOrbit {
                    azimuth,
                    elevation,
                    distance,
                    lookat,
                    reset,
                    source,
                });
            }
            if !self.orbit_notified.swap(true, Ordering::SeqCst) {
                if let Some(tx) = &self.tx {
                    let _ = tx.send(WorkerMsg::OrbitPending);
                }
            }
            return;
        }
        if let Some(tx) = &self.tx {
            if tx
                .send(WorkerMsg::Intent {
                    intent,
                    source,
                    reply: None,
                })
                .is_err()
            {
                self.state.last_error = Some("Unified orchestration worker stopped".into());
                self.state.last_error_code = Some("E_INTERNAL".into());
            }
        }
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        loop {
            match rx.try_recv() {
                Ok(next) => self.state = next,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    break;
                }
            }
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(WorkerMsg::Shutdown);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.poll();
    }
}

impl Drop for UnifiedOrchService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ActiveSequence {
    steps: Vec<UnifiedSequenceStep>,
    next_index: usize,
    started_at: Instant,
    timeout: Duration,
    next_step_at: Instant,
}

struct WorkerState {
    snap: UnifiedOrchSnapshot,
    shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
    backend_estop_epoch: u64,
    shared_backend_estop_epoch: Arc<AtomicU64>,
    cmd_tx: Sender<WorkerMsg>,
    preferred_web_vr_port: u16,
    web_vr: Option<WebVrServer>,
    loopback: Option<SimLoopbackHost>,
    arp: Option<ArpRemoteBackend<ArpWsClient>>,
    arp_is_external: bool,
    zenoh: Option<zenoh::Session>,
    recorder_status_sub: Option<Subscriber<zenoh::handlers::RingChannelHandler<Sample>>>,
    joint_state_sub: Option<Subscriber<zenoh::handlers::RingChannelHandler<Sample>>>,
    robot_state_sub: Option<(Subscriber<()>, Arc<Mutex<RobotStateInbox>>)>,
    dsim: Option<StudioSimClient>,
    dsim_control_host_port: Option<(String, u16)>,
    guided: Option<GuidedCollectionSession>,
    live_feed: Arc<Mutex<LiveSimFeed>>,
    output_root: Option<PathBuf>,
    last_published_joint: Option<Vec<f64>>,
    needs_measured_joint_seed: bool,
    prev_left_grip_held: bool,
    prev_right_grip_held: bool,
    prev_backend_estopped: bool,
    last_dsim_poll: Instant,
    dsim_preview_seq: u64,
    review_ready_since: Option<Instant>,
    active_sequence: Option<ActiveSequence>,
    last_error_from_orbit: bool,
    synced_home_seq: u64,
    rearm_fence: Option<RearmFence>,
    last_robot_state_sent: Option<Sent>,
    last_robot_stop_confirmed: Option<bool>,
    #[cfg(test)]
    robot_state_rx_count: Arc<AtomicU64>,
    #[cfg(test)]
    noop_external_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    estop_pending: Arc<AtomicBool>,
    managed_dsim: Option<ManagedChild>,
    pico4_server: Option<Pico4WebXrServer>,
    #[cfg(test)]
    pico4_test_cert_dir: Option<PathBuf>,
    #[cfg(test)]
    pico4_test_loopback_ephemeral: bool,
    dsim_start_gen: u64,
    dsim_start_cancel: Option<Arc<AtomicBool>>,
    dirty: bool,
}

impl WorkerState {
    fn new(
        cmd_tx: Sender<WorkerMsg>,
        shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
        shared_backend_estop_epoch: Arc<AtomicU64>,
        estop_pending: Arc<AtomicBool>,
    ) -> Self {
        let lan_candidates = list_lan_ipv4_candidates(false);
        let default_lan = lan_candidates.first().map(|c| c.ip.clone());
        let mut snap = UnifiedOrchSnapshot::default();
        snap.pico4_lan_candidates = lan_candidates;
        snap.pico4_selected_lan_ip = default_lan;
        Self {
            snap,
            shared_snap,
            backend_estop_epoch: 0,
            shared_backend_estop_epoch,
            cmd_tx,
            preferred_web_vr_port: 18421,
            web_vr: None,
            loopback: None,
            arp: None,
            arp_is_external: false,
            zenoh: None,
            recorder_status_sub: None,
            joint_state_sub: None,
            robot_state_sub: None,
            dsim: None,
            dsim_control_host_port: None,
            guided: None,
            live_feed: Arc::new(Mutex::new(LiveSimFeed::default())),
            output_root: None,
            last_published_joint: None,
            needs_measured_joint_seed: false,
            prev_left_grip_held: false,
            prev_right_grip_held: false,
            prev_backend_estopped: false,
            last_dsim_poll: Instant::now(),
            dsim_preview_seq: 0,
            review_ready_since: None,
            active_sequence: None,
            last_error_from_orbit: false,
            synced_home_seq: 0,
            rearm_fence: None,
            last_robot_state_sent: None,
            last_robot_stop_confirmed: None,
            #[cfg(test)]
            robot_state_rx_count: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            noop_external_hook: Arc::new(Mutex::new(None)),
            estop_pending,
            managed_dsim: None,
            pico4_server: None,
            #[cfg(test)]
            pico4_test_cert_dir: None,
            #[cfg(test)]
            pico4_test_loopback_ephemeral: false,
            dsim_start_gen: 0,
            dsim_start_cancel: None,
            dirty: true,
        }
    }

    fn is_start_gate_active(&self) -> bool {
        self.snap.is_start_gate_active()
    }

    fn refresh_start_gate_authority(&mut self) {
        let estopped = self.snap.arp_state == ArpState::Estopped
            || self.snap.dsim_phase == "estopped";
        let tracking_ok = !estopped
            && self.snap.vr_pose.tracking_state == TrackingState::Ok
            && self.snap.start_gate.tracking_ok;
        let robot_homed = self.snap.home_seq > 0
            && self.synced_home_seq >= self.snap.home_seq
            && self.snap.start_gate.robot_homed;
        let grip_released = !self.snap.vr_pose.grip_held() && self.snap.start_gate.grip_released;
        let trigger_released = self.snap.start_gate.trigger_released;
        let calibrated = self.snap.vr_pose.calibrated;
        let left_ok = self
            .snap
            .start_gate
            .left_err_m
            .is_some_and(|e| e.is_finite() && e <= START_ALIGN_TOLERANCE_M + 1e-6);
        let right_ok = self
            .snap
            .start_gate
            .right_err_m
            .is_some_and(|e| e.is_finite() && e <= START_ALIGN_TOLERANCE_M + 1e-6);

        let block_reason = if estopped {
            Some("ESTOP_LATCHED".into())
        } else if !tracking_ok {
            Some("TRACKING_NOT_OK".into())
        } else if !robot_homed {
            Some("ROBOT_NOT_HOMED".into())
        } else if !grip_released {
            Some("RELEASE_GRIP".into())
        } else if !trigger_released {
            Some("RELEASE_TRIGGER".into())
        } else if !calibrated {
            Some("XR_NOT_CALIBRATED".into())
        } else if !left_ok && !right_ok {
            Some("BOTH_HANDS_OUT_OF_RANGE".into())
        } else if !left_ok {
            Some("LEFT_HAND_OUT_OF_RANGE".into())
        } else if !right_ok {
            Some("RIGHT_HAND_OUT_OF_RANGE".into())
        } else {
            None
        };

        self.snap.start_gate.tracking_ok = tracking_ok;
        self.snap.start_gate.robot_homed = robot_homed;
        self.snap.start_gate.grip_released = grip_released;
        self.snap.start_gate.trigger_released = trigger_released;
        self.snap.start_gate.ready = block_reason.is_none();
        self.snap.start_gate.block_reason = block_reason;
    }

    fn publish_shared_snap(&self) {
        if let Ok(mut guard) = self.shared_snap.write() {
            *guard = self.snap.clone();
            self.shared_backend_estop_epoch
                .store(self.backend_estop_epoch, Ordering::Release);
        }
    }

    fn push_trace(&mut self, line: impl Into<String>) {
        if self.snap.step_trace.len() >= MAX_TRACE {
            self.snap.step_trace.remove(0);
        }
        self.snap.step_trace.push(line.into());
        self.dirty = true;
    }

    fn set_error(&mut self, err: UnifiedOrchError) -> UnifiedOrchError {
        self.last_error_from_orbit = false;
        let (status, code, recoverable) = err.contract();
        let msg = err.to_string();
        self.snap.last_error_code = Some(code.to_string());
        self.snap.last_error_status = Some(status);
        self.snap.last_error_recoverable = Some(recoverable);
        self.snap.last_error = Some(msg.clone());
        self.snap.status = format!("[{code}] {msg}");
        self.push_trace(format!("ERR [{code}] ({status}, rec={recoverable}) {msg}"));
        self.dirty = true;
        err
    }

    fn set_orbit_error(&mut self, err: UnifiedOrchError) -> UnifiedOrchError {
        // Never overwrite an active safety/E-STOP or non-orbit error banner with camera feedback.
        if self.snap.last_error.is_none() || self.last_error_from_orbit {
            let (status, code, recoverable) = err.contract();
            let msg = err.to_string();
            self.last_error_from_orbit = true;
            self.snap.last_error_code = Some(code.to_string());
            self.snap.last_error_status = Some(status);
            self.snap.last_error_recoverable = Some(recoverable);
            self.snap.last_error = Some(msg.clone());
            self.push_trace(format!("CAM [{code}] ({status}, rec={recoverable}) {msg}"));
            self.dirty = true;
        }
        err
    }

    fn clear_error(&mut self) {
        self.last_error_from_orbit = false;
        self.snap.last_error = None;
        self.snap.last_error_code = None;
        self.snap.last_error_status = None;
        self.snap.last_error_recoverable = None;
    }

    fn estop_active(&self) -> bool {
        self.snap.arp_state == ArpState::Estopped
            || self.estop_pending.load(Ordering::SeqCst)
            || dorobot_studio_core::whole_body::is_host_estop_latched()
    }

    fn disconnect_all(&mut self) {
        // Signal the Web VR server to stop first so in-flight HTTP handlers unblock quickly.
        if let Some(web_vr) = self.web_vr.take() {
            drop(web_vr);
        }
        self.snap.web_vr_url = None;
        self.snap.pico4_webxr_url = None;
        self.snap.xr_headset_connected = false;
        self.snap.xr_headset_client = None;
        if let Some(mut arp) = self.arp.take() {
            let _ = arp.release_lease();
        }
        self.arp_is_external = false;
        if let Some(mut dsim) = self.dsim.take() {
            let _ = dsim.send_control(ControlAction::Stop);
        }
        self.dsim_control_host_port = None;
        self.recorder_status_sub = None;
        self.joint_state_sub = None;
        self.robot_state_sub = None;
        self.zenoh = None;
        self.loopback = None;
        self.guided = None;
        self.live_feed.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.last_published_joint = None;
        self.prev_left_grip_held = false;
        self.prev_right_grip_held = false;
        self.review_ready_since = None;
        if self.active_sequence.take().is_some()
            || self.snap.sequence_run.phase == SequenceRunPhase::Running
        {
            self.snap.sequence_run.phase = SequenceRunPhase::Cancelled;
            self.snap.sequence_run.error = Some("Disconnected".into());
        }
        let keep_estop = self.snap.arp_state == ArpState::Estopped;
        let keep_unconfirmed_estop = keep_estop && !self.snap.stop_confirmed;
        self.snap.sim_loopback_active = false;
        self.snap.release_stop_enabled = false;
        if !keep_unconfirmed_estop {
            self.snap.stop_confirmed = true;
        }
        self.snap.arp_endpoint.clear();
        self.snap.zenoh_endpoint.clear();
        self.snap.dsim_endpoint.clear();
        self.snap.dsim_backend_id.clear();
        self.snap.dsim_preview = None;
        self.snap.dsim_cameras.clear();
        self.snap.dsim_default_orbit = None;
        self.snap.dsim_active_orbit = None;
        self.snap.dsim_orbit_supported = false;
        if let Ok(mut feed) = self.live_feed.lock() {
            feed.dsim_publish_hz = None;
        }
        if !keep_estop {
            self.snap.arp_state = ArpState::Disconnected;
        }
        self.snap.heartbeat_ok = false;
        self.snap.dsim_connected = false;
        self.snap.dsim_phase = "disconnected".into();
        self.snap.guided_state = GuidedState::Idle;
        self.snap.capture_stage = CaptureStage::Idle;
        self.snap.home_seq = 0;
        self.synced_home_seq = 0;
        self.rearm_fence = None;
        self.last_robot_state_sent = None;
        self.last_robot_stop_confirmed = None;
        self.snap.start_gate_enforced = false;
        self.snap.start_gate = StartGateStatus::default();
        self.snap.recorder_status = None;
        self.snap.review_settle_remaining_ms = 0;
        self.snap.pending_next_episode = false;
        self.snap.sim_workspace = SimWorkspaceState::default();
        self.snap.status = "Disconnected".into();
        self.push_trace("disconnected");
        self.dirty = true;
    }

    fn open_zenoh_client(endpoint: &str) -> Result<zenoh::Session, UnifiedOrchError> {
        let endpoints = serde_json::to_string(&[endpoint.trim()])
            .map_err(|e| UnifiedOrchError::InvalidConfig(e.to_string()))?;
        let mut config = zenoh::Config::default();
        for (k, v) in [
            ("mode", r#""client""#),
            ("connect/endpoints", endpoints.as_str()),
            ("connect/timeout_ms", "1500"),
            ("scouting/multicast/enabled", "false"),
            ("scouting/gossip/enabled", "false"),
        ] {
            config
                .insert_json5(k, v)
                .map_err(|e| UnifiedOrchError::InvalidConfig(format!("zenoh {k}: {e}")))?;
        }
        zenoh::open(config)
            .wait()
            .map_err(|e| UnifiedOrchError::TransportUnreachable(format!("zenoh open: {e}")))
    }

    fn attach_zenoh_subs(&mut self, session: &zenoh::Session, device_id: &str, robot_id: &str) -> Result<(), UnifiedOrchError> {
        let rec_sub = session
            .declare_subscriber(recorder_status_topic(device_id))
            .with(RingChannel::new(32))
            .wait()
            .map_err(|e| UnifiedOrchError::TransportUnreachable(e.to_string()))?;
        let js_sub = session
            .declare_subscriber(joint_state_topic(device_id))
            .with(RingChannel::new(16))
            .wait()
            .map_err(|e| UnifiedOrchError::TransportUnreachable(e.to_string()))?;
        let inbox = Arc::new(Mutex::new(RobotStateInbox::default()));
        let inbox_cb = Arc::clone(&inbox);
        #[cfg(test)]
        let rx_count_cb = Arc::clone(&self.robot_state_rx_count);
        let rs_sub = session
            .declare_subscriber(robot_state_topic(robot_id))
            .callback(move |sample| {
                let received = Instant::now();
                let received_ns = monotonic_ns();
                if let Some(msg) = parse_robot_state(&sample.payload().to_bytes()) {
                    if let Some(at) = msg.counts_from(received, received_ns) {
                        inbox_cb
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(ArrivedRobotState { msg, at, received });
                        #[cfg(test)]
                        rx_count_cb.fetch_add(1, Ordering::Release);
                    }
                }
            })
            .wait()
            .map_err(|e| UnifiedOrchError::TransportUnreachable(e.to_string()))?;
        self.recorder_status_sub = Some(rec_sub);
        self.joint_state_sub = Some(js_sub);
        self.robot_state_sub = Some((rs_sub, inbox));
        self.rearm_fence = None;
        self.last_robot_state_sent = None;
        self.last_robot_stop_confirmed = None;
        Ok(())
    }

    fn publish_tracking(&mut self, state: TrackingState, safety: SafetyState) {
        self.snap.vr_pose.tracking_state = state;
        let cal_id = format!("sim-cal-{}", self.snap.vr_pose.calibration_seq);
        let ts = TrackingStatus {
            source_id: match self.snap.vr_source {
                VrInputSource::PageSimulator => "page_sim_vr".into(),
                VrInputSource::LiveTelevuer => "televuer".into(),
                VrInputSource::SerialLeaderArm => "serial_leader_arm".into(),
                VrInputSource::SyntheticLeader => "synthetic_leader".into(),
            },
            tracking_state: state,
            calibrated: self.snap.vr_pose.calibrated,
            calibration_id: cal_id,
            safety_state: safety,
            ts_ns: now_utc_ns(),
        };
        if self.snap.sim_loopback_active {
            if let Some(session) = &self.zenoh {
                if let Ok(bytes) = serde_json::to_vec(&ts) {
                    let _ = session
                        .put(tracking_status_topic(&self.snap.device_id), bytes)
                        .wait();
                }
            }
        }
        self.snap.tracking_status = Some(ts);
        self.dirty = true;
    }

    fn publish_gesture(&mut self, gesture: SimVrGesture) {
        self.snap.last_gesture = Some(gesture.wire_name().to_string());
        if self.snap.sim_loopback_active {
            if let Some(session) = &self.zenoh {
                let target_type = if gesture == SimVrGesture::BothPalmsStop {
                    "stop"
                } else {
                    "sim_vr"
                };
                let ev = serde_json::json!({
                    "gesture": gesture.wire_name(),
                    "target_type": target_type,
                    "origin": "page_sim",
                    "fired_ns": now_utc_ns(),
                });
                let _ = session
                    .put(xr_gesture_topic(&self.snap.device_id), ev.to_string())
                    .wait();
            }
        }
        self.dirty = true;
    }

    fn refresh_last_published_joint_from_measured(&mut self) {
        let expected_len = profile_control_spec(&self.snap.profile_id)
            .ok()
            .map(|s| s.joint_names.len());
        let seeded = self.live_feed.lock().ok().and_then(|feed| {
            let pos = &feed.measured_joint_positions;
            if pos.is_empty() || !pos.iter().all(|v| v.is_finite()) {
                return None;
            }
            let len_ok = expected_len.is_some_and(|n| pos.len() == n)
                || (!feed.measured_joint_names.is_empty()
                    && feed.measured_joint_names.len() == pos.len());
            if !len_ok {
                return None;
            }
            Some((feed.measured_joint_names.clone(), pos.clone()))
        });
        if let Some((names, pos)) = seeded {
            if !names.is_empty() {
                self.snap.latest_joint_names = names;
            }
            self.snap.latest_joint_positions = pos.clone();
            self.last_published_joint = Some(pos);
            self.needs_measured_joint_seed = false;
        } else {
            self.last_published_joint = None;
            self.needs_measured_joint_seed = true;
        }
    }

    fn send_dsim_joint_and_vr_pose(&mut self, names: &[String], positions: &[f64], include_vr_pose: bool) {
        if self.estop_active() {
            return;
        }
        let Some(dsim) = &mut self.dsim else {
            return;
        };
        let ts_ns = now_utc_ns() as i64;
        let epoch = self.snap.dsim_control_epoch.max(1);
        let vr_pose_teleop = include_vr_pose && is_studio_dsim_backend(&self.snap.dsim_backend_id);
        // Suppress conflicting open-loop TAG_JOINT_COMMAND when DSIM VR-pose IK teleop owns the arm.
        if !vr_pose_teleop && !positions.is_empty() {
            let wire_cmd = WireJointCommand {
                timestamp_ns: ts_ns,
                frame_id: format!("epoch:{epoch}"),
                names: names.to_vec(),
                position: positions.iter().map(|&v| v as f32).collect(),
                velocity: Vec::new(),
                effort: Vec::new(),
                kp: None,
                kd: None,
            };
            match encode_wire_joint_command(&wire_cmd) {
                Ok(ijcm) => {
                    if let Err(e) = send_verified_dsim_frame(dsim, &DsimFrame::new(TAG_JOINT_COMMAND, ijcm, Vec::new())) {
                        self.snap.dsim_connected = false;
                        self.snap.dsim_phase = "error".into();
                        self.dsim = None;
                        self.dsim_control_host_port = None;
                        self.push_trace(format!("DSIM IJCM send failed: {e}"));
                        return;
                    }
                }
                Err(e) => {
                    self.push_trace(format!("DSIM IJCM encode failed: {e}"));
                    return;
                }
            }
        }
        if vr_pose_teleop {
            let vr_msg = serde_json::json!({
                "timestamp_ns": ts_ns,
                "control_epoch": epoch,
                "vr_pose": self.snap.vr_pose,
            });
            if let Ok(meta) = serde_json::to_vec(&vr_msg) {
                if let Err(e) = send_verified_dsim_frame(dsim, &DsimFrame::new(TAG_VR_POSE, meta, Vec::new())) {
                    self.snap.dsim_connected = false;
                    self.snap.dsim_phase = "error".into();
                    self.dsim = None;
                    self.dsim_control_host_port = None;
                    self.push_trace(format!("DSIM TAG_VR_POSE send failed: {e}"));
                }
            }
        }
    }

    fn publish_joint_command(&mut self, names: Vec<String>, positions: Vec<f64>) {
        if self.estop_active() {
            return;
        }
        self.last_published_joint = Some(positions.clone());
        self.snap.latest_joint_names = names.clone();
        self.snap.latest_joint_positions = positions.clone();
        if self.snap.sim_loopback_active {
            if let Some(session) = &self.zenoh {
                let msg = serde_json::json!({
                    "capture_utc_ns": now_utc_ns(),
                    "joint_names": names,
                    "positions": positions,
                });
                if let Ok(bytes) = serde_json::to_vec(&msg) {
                    let _ = session
                        .put(action_joint_topic(&self.snap.device_id), bytes)
                        .wait();
                }
            }
        }
        self.send_dsim_joint_and_vr_pose(&names, &positions, true);
    }

    fn update_workspace_physics(&mut self, pose: &SimVrPose) {
        let ws = &mut self.snap.sim_workspace;
        if let Some(hand) = ws.grasped_by.clone() {
            let (hand_xyz, gripper) = if hand == "right" {
                (pose.right_xyz, pose.right_gripper)
            } else {
                (pose.left_xyz, pose.left_gripper)
            };
            if gripper < GRASP_RELEASE_THRESHOLD {
                ws.grasped_by = None;
                ws.cube_xyz[2] = ws.target_xyz[2];
                if dist_xy(ws.cube_xyz, ws.target_xyz) <= TARGET_PLACE_RADIUS_M {
                    ws.task_success = true;
                }
            } else {
                ws.cube_xyz = [
                    hand_xyz[0].clamp(0.0, 0.9),
                    hand_xyz[1].clamp(-0.55, 0.55),
                    hand_xyz[2].clamp(0.85, 1.45),
                ];
            }
            return;
        }
        if pose.left_grip_held
            && pose.left_gripper >= GRASP_CLOSE_THRESHOLD
            && dist3(pose.left_xyz, ws.cube_xyz) <= GRASP_RADIUS_M
        {
            ws.grasped_by = Some("left".into());
            ws.task_success = false;
            ws.cube_xyz = [
                pose.left_xyz[0].clamp(0.0, 0.9),
                pose.left_xyz[1].clamp(-0.55, 0.55),
                pose.left_xyz[2].clamp(0.85, 1.45),
            ];
        } else if pose.right_grip_held
            && pose.right_gripper >= GRASP_CLOSE_THRESHOLD
            && dist3(pose.right_xyz, ws.cube_xyz) <= GRASP_RADIUS_M
        {
            ws.grasped_by = Some("right".into());
            ws.task_success = false;
            ws.cube_xyz = [
                pose.right_xyz[0].clamp(0.0, 0.9),
                pose.right_xyz[1].clamp(-0.55, 0.55),
                pose.right_xyz[2].clamp(0.85, 1.45),
            ];
        }
    }

    fn home_robot(&mut self) -> Result<(), UnifiedOrchError> {
        self.clear_error();
        if self.estop_active() {
            return Err(self.set_error(UnifiedOrchError::EstopLatched));
        }
        if self.snap.guided_state == GuidedState::Recording {
            return Err(self.set_error(UnifiedOrchError::InvalidState(
                "HOME blocked during active recording (prevents teleport frame in episode)".into(),
            )));
        }
        if !self.snap.vr_pose.calibrated {
            return Err(self.set_error(UnifiedOrchError::InvalidState(
                "Calibrate XR before homing robot".into(),
            )));
        }
        if self.arp.is_none() && !self.snap.dsim_connected {
            return Err(self.set_error(UnifiedOrchError::NotConnected));
        }
        if let Some(arp) = &mut self.arp {
            let mode = select_teleop_mode(arp, &self.snap.profile_id);
            let res = arp
                .stand_up_reset()
                .and_then(|()| arp.enable_teleop(mode));
            let next_state = arp.state();
            if let Err(e) = res {
                return Err(self.set_error(map_arp_error(e)));
            }
            self.snap.arp_state = next_state;
            self.snap.heartbeat_ok = true;
        }
        if let Some(dsim) = &mut self.dsim {
            match dsim.send_control(ControlAction::Reset) {
                Ok(resp) => {
                    self.snap.dsim_phase = resp.snapshot.phase;
                    self.snap.dsim_frames = resp.snapshot.recorded_frames;
                    self.snap.dsim_sim_tick = resp.snapshot.sim_tick;
                    self.snap.dsim_control_epoch = resp.snapshot.control_epoch;
                }
                Err(e) => return Err(self.set_error(map_dsim_error(e))),
            }
        }
        self.prev_left_grip_held = false;
        self.prev_right_grip_held = false;
        let mut neutral_pose = SimVrPose::default();
        neutral_pose.calibrated = self.snap.vr_pose.calibrated;
        neutral_pose.calibration_seq = self.snap.vr_pose.calibration_seq;
        neutral_pose.tracking_state = self.snap.vr_pose.tracking_state;
        self.snap.vr_pose = neutral_pose;
        self.snap.sim_workspace = SimWorkspaceState::default();
        if self.dsim.is_some() {
            // Do NOT blast all-0.0 neutral_joint_state after DSIM Reset; wait for measured home TAG_JOINT_STATE.
            if let Ok(mut feed) = self.live_feed.lock() {
                feed.measured_joint_positions.clear();
            }
            self.last_published_joint = None;
            self.needs_measured_joint_seed = true;
        } else if let Ok((names, positions)) = SimVrPose::neutral_joint_state(&self.snap.profile_id) {
            self.publish_joint_command(names, positions);
        }
        self.snap.home_seq = self.snap.home_seq.saturating_add(1);
        self.refresh_start_gate_authority();
        self.publish_gesture(SimVrGesture::Home);
        self.snap.status = format!("HOME -> neutral pose restored (home_seq={})", self.snap.home_seq);
        self.push_trace(format!("HOME -> neutral pose restored (home_seq={})", self.snap.home_seq));
        self.dirty = true;
        Ok(())
    }

    fn handle_next_episode(&mut self) -> Result<(), UnifiedOrchError> {
        self.clear_error();
        if self.estop_active() {
            return Err(self.set_error(UnifiedOrchError::EstopLatched));
        }
        if self.guided.is_none() {
            return Err(self.set_error(UnifiedOrchError::NotConnected));
        }
        self.publish_gesture(SimVrGesture::NextEpisode);
        match self.snap.guided_state {
            GuidedState::Idle | GuidedState::Uploaded => {
                self.home_robot()?;
                self.handle_gesture(SimVrGesture::StartEpisode)
            }
            GuidedState::ReviewReady => {
                self.snap.pending_next_episode = true;
                self.push_trace("NEXT_EPISODE queued -> saving current episode first");
                self.handle_gesture(SimVrGesture::KeepAndSave)
            }
            GuidedState::Recording => {
                if self.guided.as_ref().is_some_and(|g| g.next_step().is_some()) {
                    self.handle_gesture(SimVrGesture::MarkStep)
                } else {
                    Err(self.set_error(UnifiedOrchError::InvalidState(
                        "All steps marked; stop current episode before starting next".into(),
                    )))
                }
            }
            other => Err(self.set_error(UnifiedOrchError::InvalidState(format!(
                "Cannot advance to next episode while {other:?}"
            )))),
        }
    }

    fn start_skill_sequence(
        &mut self,
        name: String,
        steps: Vec<UnifiedSequenceStep>,
        timeout_sim_s: f64,
    ) -> Result<(), UnifiedOrchError> {
        self.clear_error();
        if self.estop_active() {
            return Err(self.set_error(UnifiedOrchError::EstopLatched));
        }
        if self.active_sequence.is_some()
            || self.snap.sequence_run.phase == SequenceRunPhase::Running
        {
            return Err(self.set_error(UnifiedOrchError::InvalidState(
                "A skill sequence is already running".into(),
            )));
        }
        if steps.is_empty() {
            return Err(self.set_error(UnifiedOrchError::InvalidConfig(
                "Skill sequence must contain at least one step".into(),
            )));
        }
        if !timeout_sim_s.is_finite() || !(0.0 < timeout_sim_s && timeout_sim_s <= 3600.0) {
            return Err(self.set_error(UnifiedOrchError::InvalidConfig(
                "timeout_sim_s must be finite and in (0, 3600]".into(),
            )));
        }
        if steps.iter().any(|s| !s.arguments.is_object()) {
            return Err(self.set_error(UnifiedOrchError::InvalidConfig(
                "Every sequence step arguments value must be a JSON object".into(),
            )));
        }
        let robot = RobotProfileId::from_profile_id(&self.snap.profile_id).ok_or_else(|| {
            self.set_error(UnifiedOrchError::InvalidConfig(format!(
                "Unsupported robot profile_id: {:?}",
                self.snap.profile_id
            )))
        })?;
        for step in &steps {
            if step.simulation_stub || step.action_kind == "navigation_stub" {
                continue;
            }
            if matches!(
                step.action_kind.as_str(),
                "reach_cube" | "grasp_cube" | "place_target" | "open_gripper" | "skill_invoke"
            ) && !robot.has_real_hands()
            {
                return Err(self.set_error(UnifiedOrchError::HandlessProfileBlocked(format!(
                    "{} cannot execute manipulation step {}",
                    self.snap.profile_id, step.skill_id
                ))));
            }
        }
        for step in &steps {
            if step.simulation_stub || step.action_kind == "navigation_stub" {
                continue;
            }
            match self.snap.engine {
                ExecutionEngineKind::ArpZenohSim => {
                    if self.snap.arp_state != ArpState::TeleopEnabled {
                        return Err(self.set_error(UnifiedOrchError::LeaseNotHeld));
                    }
                }
                ExecutionEngineKind::SimProtocolDsim => {
                    if !self.snap.dsim_connected {
                        return Err(self.set_error(UnifiedOrchError::NotConnected));
                    }
                }
                ExecutionEngineKind::NativeWorkbench | ExecutionEngineKind::NexusSim => {}
            }
        }

        let run_id = format!("seq-{}", Uuid::new_v4().simple());
        let label = if name.trim().is_empty() {
            "unified-sequence".to_string()
        } else {
            name.trim().to_string()
        };
        let total_steps = steps.len();
        self.snap.sequence_run = super::UnifiedSequenceRun {
            run_id: run_id.clone(),
            name: label.clone(),
            engine: self.snap.engine,
            profile_id: self.snap.profile_id.clone(),
            phase: SequenceRunPhase::Running,
            total_steps,
            completed_steps: 0,
            receipts: Vec::new(),
            error: None,
        };
        self.active_sequence = Some(ActiveSequence {
            steps,
            next_index: 0,
            started_at: Instant::now(),
            timeout: Duration::from_secs_f64(timeout_sim_s),
            next_step_at: Instant::now(),
        });
        self.snap.status = format!("Sequence {label} running (0/{total_steps})");
        self.push_trace(format!("sequence started id={run_id} steps={total_steps}"));
        self.dirty = true;
        Ok(())
    }

    fn cancel_skill_sequence(&mut self) -> Result<(), UnifiedOrchError> {
        if self.active_sequence.take().is_some()
            || self.snap.sequence_run.phase == SequenceRunPhase::Running
        {
            self.snap.sequence_run.phase = SequenceRunPhase::Cancelled;
            self.snap.sequence_run.error =
                Some("Sequence cancelled; no further steps dispatched".into());
            self.snap.status = "Skill sequence cancelled".into();
            self.push_trace("sequence cancelled");
            self.dirty = true;
        }
        Ok(())
    }

    fn step_active_sequence(&mut self) {
        let Some(mut active) = self.active_sequence.take() else {
            return;
        };
        if self.estop_active() {
            self.snap.sequence_run.phase = SequenceRunPhase::Cancelled;
            self.snap.sequence_run.error = Some("Halted by E-STOP".into());
            self.push_trace("sequence halted by E-STOP");
            self.dirty = true;
            return;
        }
        if active.started_at.elapsed() > active.timeout {
            let err = self.set_error(UnifiedOrchError::Timeout(
                "Skill sequence exceeded timeout_sim_s".into(),
            ));
            self.snap.sequence_run.phase = SequenceRunPhase::Failed;
            self.snap.sequence_run.error = Some(err.to_string());
            self.dirty = true;
            return;
        }
        if Instant::now() < active.next_step_at {
            self.active_sequence = Some(active);
            return;
        }
        let idx = active.next_index;
        let Some(step) = active.steps.get(idx).cloned() else {
            self.snap.sequence_run.phase = SequenceRunPhase::Completed;
            self.dirty = true;
            return;
        };

        let step_t0 = Instant::now();
        let (observed_success, message) = if step.simulation_stub
            || step.action_kind == "navigation_stub"
        {
            (
                None,
                "Logical navigation stub (no actuation or arrival evidence)".to_string(),
            )
        } else {
            match step.action_kind.as_str() {
                "home" => match self.home_robot() {
                    Ok(()) => (Some(true), "HOME restored neutral pose".to_string()),
                    Err(e) => (Some(false), e.to_string()),
                },
                "reach_cube" => {
                    if !self.snap.vr_pose.calibrated {
                        let e = self.set_error(UnifiedOrchError::InvalidState(
                            "Calibrate virtual XR before sequence actuation".into(),
                        ));
                        (Some(false), e.to_string())
                    } else {
                        let c = self.snap.sim_workspace.cube_xyz;
                        let mut pose = self.snap.vr_pose.clone();
                        pose.left_xyz = [c[0], c[1], (c[2] + 0.04).clamp(0.6, 1.4)];
                        pose.left_grip_held = true;
                        pose.left_gripper = 0.0;
                        match self.handle_intent(UnifiedOrchIntent::SimVrUpdatePose(pose)) {
                            Ok(()) => (Some(true), format!("Reached above cube [{:.2},{:.2},{:.2}]", c[0], c[1], c[2])),
                            Err(e) => (Some(false), e.to_string()),
                        }
                    }
                }
                "grasp_cube" => {
                    let c = self.snap.sim_workspace.cube_xyz;
                    let mut pose = self.snap.vr_pose.clone();
                    pose.left_xyz = [c[0], c[1], (c[2] + 0.02).clamp(0.6, 1.4)];
                    pose.left_grip_held = true;
                    pose.left_gripper = 0.95;
                    match self.handle_intent(UnifiedOrchIntent::SimVrUpdatePose(pose)) {
                        Ok(()) => {
                            let grasped = self.snap.sim_workspace.grasped_by.is_some();
                            if grasped {
                                (Some(true), "Cube grasped".to_string())
                            } else {
                                (Some(false), "Grasp failed: cube not secured".to_string())
                            }
                        }
                        Err(e) => (Some(false), e.to_string()),
                    }
                }
                "place_target" => {
                    let t = self.snap.sim_workspace.target_xyz;
                    let use_right = self.snap.sim_workspace.grasped_by.as_deref() == Some("right");
                    let mut move_pose = self.snap.vr_pose.clone();
                    let target_pos = [t[0], t[1], (t[2] + 0.05).clamp(0.6, 1.4)];
                    if use_right {
                        move_pose.right_xyz = target_pos;
                        move_pose.right_grip_held = true;
                        move_pose.right_gripper = 0.95;
                    } else {
                        move_pose.left_xyz = target_pos;
                        move_pose.left_grip_held = true;
                        move_pose.left_gripper = 0.95;
                    }
                    let mut release_pose = move_pose.clone();
                    if use_right {
                        release_pose.right_gripper = 0.1;
                    } else {
                        release_pose.left_gripper = 0.1;
                    }
                    match self
                        .handle_intent(UnifiedOrchIntent::SimVrUpdatePose(move_pose))
                        .and_then(|()| {
                            self.handle_intent(UnifiedOrchIntent::SimVrUpdatePose(release_pose))
                        }) {
                        Ok(()) => {
                            if self.snap.sim_workspace.task_success {
                                (Some(true), "Placed cube on target (TASK SUCCESS)".to_string())
                            } else {
                                (Some(false), "Place failed: cube outside target zone".to_string())
                            }
                        }
                        Err(e) => (Some(false), e.to_string()),
                    }
                }
                "open_gripper" => {
                    let mut pose = self.snap.vr_pose.clone();
                    pose.left_gripper = 0.0;
                    pose.right_gripper = 0.0;
                    if pose.grip_held() {
                        match self.handle_intent(UnifiedOrchIntent::SimVrUpdatePose(pose)) {
                            Ok(()) => (Some(true), "Grippers opened".to_string()),
                            Err(e) => (Some(false), e.to_string()),
                        }
                    } else {
                        self.snap.vr_pose = pose;
                        (Some(true), "Grippers set open (grip enable idle)".to_string())
                    }
                }
                "dsim_step" => match self.handle_intent(UnifiedOrchIntent::SendDsimControl("step".into())) {
                    Ok(()) => (Some(true), format!("DSIM stepped to tick {}", self.snap.dsim_sim_tick)),
                    Err(e) => (Some(false), e.to_string()),
                },
                _ => match self.snap.engine {
                    ExecutionEngineKind::SimProtocolDsim => {
                        match self.handle_intent(UnifiedOrchIntent::SendDsimControl("step".into())) {
                            Ok(()) => (Some(true), format!("DSIM skill step tick={}", self.snap.dsim_sim_tick)),
                            Err(e) => (Some(false), e.to_string()),
                        }
                    }
                    ExecutionEngineKind::ArpZenohSim => {
                        let offset_x = step
                            .arguments
                            .get("offset_x")
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(0.0) as f32;
                        let mut pose = self.snap.vr_pose.clone();
                        pose.left_xyz[0] = (pose.left_xyz[0] + offset_x).clamp(-1.0, 1.5);
                        pose.left_grip_held = true;
                        match self.handle_intent(UnifiedOrchIntent::SimVrUpdatePose(pose)) {
                            Ok(()) => (Some(true), format!("Skill {} invoked over ARP+Zenoh", step.skill_id)),
                            Err(e) => (Some(false), e.to_string()),
                        }
                    }
                    ExecutionEngineKind::NativeWorkbench | ExecutionEngineKind::NexusSim => (
                        None,
                        "Queued for native workbench / Nexus execution; outcome unassessed"
                            .to_string(),
                    ),
                },
            }
        };

        let elapsed_ms = step_t0.elapsed().as_millis() as u64;
        let failed = observed_success == Some(false);
        let receipt = SequenceStepReceipt {
            index: idx,
            skill_id: step.skill_id.clone(),
            label: step.label.clone(),
            simulation_stub: step.simulation_stub || step.action_kind == "navigation_stub",
            observed_success,
            message: message.clone(),
            elapsed_ms,
        };
        self.push_trace(format!(
            "seq[{}/{}] {} -> {:?}: {}",
            idx + 1,
            active.steps.len(),
            step.skill_id,
            observed_success,
            message
        ));
        self.snap.sequence_run.receipts.push(receipt);
        active.next_index = idx + 1;
        self.snap.sequence_run.completed_steps = active.next_index;
        self.dirty = true;

        if failed {
            self.snap.sequence_run.phase = SequenceRunPhase::Failed;
            self.snap.sequence_run.error = Some(message.clone());
            self.snap.status = format!("Sequence failed at step {}: {message}", idx + 1);
            return;
        }
        if active.next_index >= active.steps.len() {
            self.snap.sequence_run.phase = SequenceRunPhase::Completed;
            self.snap.status = format!(
                "Sequence {} completed ({}/{})",
                self.snap.sequence_run.name,
                active.next_index,
                active.steps.len()
            );
            self.push_trace("sequence completed");
            return;
        }
        self.snap.status = format!(
            "Sequence {} running ({}/{})",
            self.snap.sequence_run.name,
            active.next_index,
            active.steps.len()
        );
        if self.dsim.is_some() {
            active.next_step_at = Instant::now() + Duration::from_millis(650);
        }
        self.active_sequence = Some(active);
    }

    fn drain_robot_state_inbox(&mut self) {
        let pending = if let Some((_, inbox)) = &self.robot_state_sub {
            inbox.lock().unwrap_or_else(|e| e.into_inner()).drain_all()
        } else {
            Vec::new()
        };
        if !pending.is_empty() {
            self.apply_robot_state_updates(pending);
        }
    }

    fn sync_arp_heartbeat_estop_if_needed(&mut self) -> Result<(), UnifiedOrchError> {
        // Synchronize any vendor heartbeat failure that tripped between ticks BEFORE
        // checking `stop_confirmed` or invoking `rearm_disarmed` so a racing rearm never
        // no-ops over an unconfirmed heartbeat-loss E-STOP.
        if self.arp.as_ref().is_some_and(|a| a.state() == ArpState::Estopped)
            && self.snap.arp_state != ArpState::Estopped
        {
            self.sync_arp_lease_and_heartbeat();
            self.publish_tracking(self.snap.vr_pose.tracking_state, SafetyState::Estopped);
            self.dirty = true;
            return Err(if !self.snap.stop_confirmed {
                self.set_error(UnifiedOrchError::StopUnconfirmed(
                    "ARP heartbeat loss emergency stop unconfirmed".into(),
                ))
            } else {
                self.set_error(UnifiedOrchError::EstopLatched)
            });
        }
        Ok(())
    }

    fn is_backend_estopped(&self) -> bool {
        self.snap.arp_state == ArpState::Estopped
            || self.arp.as_ref().is_some_and(|a| a.state() == ArpState::Estopped)
            || self.snap.dsim_phase == "estopped"
    }

    fn sync_backend_estop_epoch(&mut self) {
        let now = self.is_backend_estopped();
        if now && !self.prev_backend_estopped {
            self.backend_estop_epoch = self.backend_estop_epoch.wrapping_add(1);
        }
        self.prev_backend_estopped = now;
    }

    fn has_concurrent_estop_during_rearm(
        &self,
        authorized_host_epoch: Option<u64>,
        host_epoch_before_rpc: u64,
        host_latched_before_rpc: bool,
    ) -> bool {
        if self.estop_pending.load(Ordering::SeqCst) {
            return true;
        }
        let cur_epoch = dorobot_studio_core::whole_body::host_estop_epoch();
        let cur_latched = dorobot_studio_core::whole_body::is_host_estop_latched();
        let epoch_changed = match authorized_host_epoch {
            Some(expected_epoch) => cur_epoch != expected_epoch,
            None => cur_epoch != host_epoch_before_rpc,
        };
        epoch_changed || (!host_latched_before_rpc && cur_latched)
    }

    fn abort_rearm_on_concurrent_estop(&mut self, stage: &str) -> UnifiedOrchError {
        self.snap.vr_pose.calibrated = false;
        self.snap.vr_pose.left_grip_held = false;
        self.snap.vr_pose.right_grip_held = false;
        self.prev_left_grip_held = false;
        self.prev_right_grip_held = false;
        let stop_res = self.trigger_estop_internal();
        self.publish_tracking(self.snap.vr_pose.tracking_state, SafetyState::Estopped);
        self.refresh_start_gate_authority();
        self.push_trace(format!(
            "rearm aborted: concurrent E-STOP latched {stage} (stop_confirmed={})",
            self.snap.stop_confirmed
        ));
        self.dirty = true;
        match stop_res {
            Err(err) => err,
            Ok(()) => {
                let err = self.set_error(UnifiedOrchError::EstopLatched);
                self.snap.status =
                    format!("[E_ESTOP_LATCHED] Rearm aborted: concurrent E-STOP latched {stage}");
                err
            }
        }
    }

    fn handle_tracked_rearm(&mut self, mode: TrackedRearmMode) -> Result<(), UnifiedOrchError> {
        let res = match mode {
            TrackedRearmMode::HostEpoch {
                expected_epoch,
                expected_backend_epoch,
            } => {
                let inner = (|| {
                    self.sync_arp_heartbeat_estop_if_needed()?;
                    self.drain_robot_state_inbox();
                    self.sync_backend_estop_epoch();
                    if self.estop_pending.load(Ordering::SeqCst) {
                        return Err(self.set_error(UnifiedOrchError::EstopLatched));
                    }
                    if !self.snap.stop_confirmed {
                        return Err(self.set_error(UnifiedOrchError::StopUnconfirmed(
                            "Cannot rearm before backend confirms E-STOP".into(),
                        )));
                    }
                    if self.backend_estop_epoch != expected_backend_epoch {
                        return Err(self.set_error(UnifiedOrchError::EstopLatched));
                    }
                    self.handle_rearm_intent(Some(expected_epoch))
                })();
                inner
            }
            TrackedRearmMode::BackendOnlyIfEstopped {
                expected_host_epoch,
                expected_backend_epoch,
            } => {
                let inner = (|| {
                    self.sync_arp_heartbeat_estop_if_needed()?;
                    self.drain_robot_state_inbox();
                    self.sync_backend_estop_epoch();
                    if self.estop_pending.load(Ordering::SeqCst) {
                        return Err(self.set_error(UnifiedOrchError::EstopLatched));
                    }
                    if dorobot_studio_core::whole_body::is_host_estop_latched()
                        || dorobot_studio_core::whole_body::host_estop_epoch()
                            != expected_host_epoch
                    {
                        return Err(self.set_error(UnifiedOrchError::EstopLatched));
                    }
                    if !self.snap.stop_confirmed {
                        return Err(self.set_error(UnifiedOrchError::StopUnconfirmed(
                            "Cannot rearm before backend confirms E-STOP".into(),
                        )));
                    }
                    if self.backend_estop_epoch != expected_backend_epoch {
                        return Err(self.set_error(UnifiedOrchError::EstopLatched));
                    }
                    if !self.is_backend_estopped() {
                        self.push_trace("rearm skipped: backend already cleared");
                        return Ok(());
                    }
                    self.handle_rearm_intent(None)
                })();
                inner
            }
            TrackedRearmMode::VerifyAlreadyCleared {
                expected_host_epoch,
                expected_backend_epoch,
            } => {
                let inner = (|| {
                    self.sync_arp_heartbeat_estop_if_needed()?;
                    self.drain_robot_state_inbox();
                    self.sync_backend_estop_epoch();
                    if !self.snap.stop_confirmed {
                        return Err(self.set_error(UnifiedOrchError::StopUnconfirmed(
                            "Cannot rearm before backend confirms E-STOP".into(),
                        )));
                    }
                    if dorobot_studio_core::whole_body::is_host_estop_latched()
                        || dorobot_studio_core::whole_body::host_estop_epoch()
                            != expected_host_epoch
                        || self.backend_estop_epoch != expected_backend_epoch
                        || self.is_backend_estopped()
                        || self.estop_pending.load(Ordering::SeqCst)
                    {
                        return Err(self.set_error(UnifiedOrchError::EstopLatched));
                    }
                    self.push_trace("rearm skipped: host and backend already cleared");
                    Ok(())
                })();
                inner
            }
        };
        self.snap.rearm_seq = self.snap.rearm_seq.wrapping_add(1);
        self.snap.last_rearm_error = res
            .as_ref()
            .err()
            .map(|e| format!("[{}] {e}", e.contract().1));
        self.dirty = true;
        res
    }

    fn handle_rearm_intent(
        &mut self,
        authorized_host_epoch: Option<u64>,
    ) -> Result<(), UnifiedOrchError> {
        self.sync_arp_heartbeat_estop_if_needed()?;
        if self.estop_pending.load(Ordering::SeqCst) {
            return Err(self.set_error(UnifiedOrchError::EstopLatched));
        }
        if !self.snap.stop_confirmed {
            return Err(self.set_error(UnifiedOrchError::StopUnconfirmed(
                "Cannot rearm before backend confirms E-STOP; retry E-STOP or verify physical remote".into(),
            )));
        }
        let mut host_estop_latched = dorobot_studio_core::whole_body::is_host_estop_latched();
        let host_latched_before_rpc = host_estop_latched;
        let host_epoch_before_rpc = dorobot_studio_core::whole_body::host_estop_epoch();
        let backend_epoch_before_rpc = self.backend_estop_epoch;
        if let Some(expected_epoch) = authorized_host_epoch {
            if host_estop_latched {
                if host_epoch_before_rpc != expected_epoch {
                    return Err(self.set_error(UnifiedOrchError::EstopLatched));
                }
            } else {
                self.drain_robot_state_inbox();
                self.sync_backend_estop_epoch();
                if !self.snap.stop_confirmed {
                    return Err(self.set_error(UnifiedOrchError::StopUnconfirmed(
                        "Cannot rearm before backend confirms E-STOP".into(),
                    )));
                }
                let backend_estopped = self.is_backend_estopped();
                if host_epoch_before_rpc == expected_epoch
                    && !backend_estopped
                    && !self.estop_pending.load(Ordering::SeqCst)
                {
                    self.push_trace(&format!(
                        "rearm skipped: host epoch {expected_epoch} already cleared"
                    ));
                    self.dirty = true;
                    return Ok(());
                }
                return Err(self.set_error(UnifiedOrchError::EstopLatched));
            }
        } else if host_estop_latched
            && (self.snap.sim_loopback_active || self.dsim.is_some() || self.arp.is_some())
        {
            return Err(self.set_error(UnifiedOrchError::EstopLatched));
        }
        self.clear_error();
        if self.dsim.is_some() {
            let rearm_res = self
                .dsim
                .as_mut()
                .unwrap()
                .send_control(ControlAction::Rearm);
            match rearm_res {
                Ok(resp) => {
                    self.snap.dsim_phase = resp.snapshot.phase;
                    self.snap.dsim_frames = resp.snapshot.recorded_frames;
                    self.snap.dsim_sim_tick = resp.snapshot.sim_tick;
                    self.snap.dsim_control_epoch = resp.snapshot.control_epoch;
                }
                Err(e) => return Err(self.set_error(map_dsim_error(e))),
            }
            if self.has_concurrent_estop_during_rearm(
                authorized_host_epoch,
                host_epoch_before_rpc,
                host_latched_before_rpc,
            ) {
                return Err(self.abort_rearm_on_concurrent_estop("after DSIM rearm"));
            }
            let reset_res = self
                .dsim
                .as_mut()
                .unwrap()
                .send_control(ControlAction::Reset);
            match reset_res {
                Ok(resp) => {
                    self.snap.dsim_phase = resp.snapshot.phase;
                    self.snap.dsim_frames = resp.snapshot.recorded_frames;
                    self.snap.dsim_sim_tick = resp.snapshot.sim_tick;
                    self.snap.dsim_control_epoch = resp.snapshot.control_epoch;
                }
                Err(e) => return Err(self.set_error(map_dsim_error(e))),
            }
            if self.has_concurrent_estop_during_rearm(
                authorized_host_epoch,
                host_epoch_before_rpc,
                host_latched_before_rpc,
            ) {
                return Err(self.abort_rearm_on_concurrent_estop("after DSIM reset"));
            }
        }
        let before_rearm = Instant::now();
        let mut rearmed_at: Option<Instant> = None;
        let mut skipped_noop_external = false;
        let is_loopback_arp = self.arp.is_some()
            && !self.arp_is_external
            && self.snap.sim_loopback_active;
        if is_loopback_arp {
            let (mode, stand_res, state_after_stand) = {
                let arp = self.arp.as_mut().unwrap();
                let mode = select_teleop_mode(arp, &self.snap.profile_id);
                let stand_res = arp.stand_up_reset();
                (mode, stand_res, arp.state())
            };
            self.snap.arp_state = state_after_stand;
            if let Err(e) = stand_res {
                self.snap.heartbeat_ok = false;
                return Err(self.set_error(map_arp_error(e)));
            }
            if self.has_concurrent_estop_during_rearm(
                authorized_host_epoch,
                host_epoch_before_rpc,
                host_latched_before_rpc,
            ) {
                return Err(self.abort_rearm_on_concurrent_estop("after stand_up_reset"));
            }
            let (enable_res, state_after_enable) = {
                let arp = self.arp.as_mut().unwrap();
                let enable_res = arp.enable_teleop(mode);
                (enable_res, arp.state())
            };
            self.snap.arp_state = state_after_enable;
            if let Err(e) = enable_res {
                self.snap.heartbeat_ok = false;
                return Err(self.set_error(map_arp_error(e)));
            }
            self.snap.heartbeat_ok = true;
            rearmed_at = Some(Instant::now());
        } else if let Some(arp) = &mut self.arp {
            if arp.state() == ArpState::Estopped || self.snap.arp_state == ArpState::Estopped {
                // External physical ARP: call backend rearm into disarmed Connected state only.
                // Never auto-stand or auto-enable teleop; operator must explicitly re-enable.
                if let Err(e) = arp.rearm_disarmed("Studio operator rearm") {
                    self.snap.arp_state = arp.state();
                    self.snap.heartbeat_ok = false;
                    return Err(self.set_error(map_arp_error(e)));
                }
                self.snap.arp_state = arp.state();
                self.snap.heartbeat_ok = false;
                rearmed_at = Some(Instant::now());
            } else {
                // External ARP is not estopped: never treat no-op rearm_disarmed as a reset
                // boundary (would otherwise swallow queued remote E-STOP frames).
                skipped_noop_external = true;
            }
        } else {
            self.snap.arp_state = ArpState::Disconnected;
        }
        // Update `prev_backend_estopped` once DSIM and ARP have transitioned out of Estopped so
        // any trailing remote ESTOPPED re-latch bumps `backend_estop_epoch` cleanly.
        self.sync_backend_estop_epoch();
        if skipped_noop_external {
            #[cfg(test)]
            if let Some(hook) = self
                .noop_external_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                hook();
            }
            let pending = if let Some((_, inbox)) = &self.robot_state_sub {
                inbox.lock().unwrap_or_else(|e| e.into_inner()).drain_all()
            } else {
                Vec::new()
            };
            self.apply_robot_state_updates(pending);
            if self.snap.arp_state == ArpState::Estopped {
                if self.backend_estop_epoch == backend_epoch_before_rpc {
                    self.backend_estop_epoch = self.backend_estop_epoch.wrapping_add(1);
                }
                self.prev_backend_estopped = true;
                return Err(self.set_error(UnifiedOrchError::EstopLatched));
            }
            if !self.snap.stop_confirmed {
                return Err(self.set_error(UnifiedOrchError::StopUnconfirmed(
                    "Cannot clear host E-STOP before backend confirms E-STOP".into(),
                )));
            }
            if host_estop_latched
                && matches!(
                    self.snap.arp_state,
                    ArpState::TeleopEnabled | ArpState::LeaseHeld | ArpState::ReleasePending
                )
            {
                self.trigger_estop_internal()?;
                return Err(self.set_error(UnifiedOrchError::EstopLatched));
            }
            if self.has_concurrent_estop_during_rearm(
                authorized_host_epoch,
                host_epoch_before_rpc,
                host_latched_before_rpc,
            ) {
                return Err(self.abort_rearm_on_concurrent_estop("during no-op rearm"));
            }
            self.snap.vr_pose.calibrated = false;
            self.snap.vr_pose.left_grip_held = false;
            self.snap.vr_pose.right_grip_held = false;
            self.prev_left_grip_held = false;
            self.prev_right_grip_held = false;
            if let Some(expected_epoch) = authorized_host_epoch {
                if dorobot_studio_core::whole_body::is_host_estop_latched() {
                    if dorobot_studio_core::whole_body::clear_host_estop_if_epoch(expected_epoch) {
                        host_estop_latched = false;
                    } else {
                        self.trigger_estop_internal()?;
                        return Err(self.set_error(UnifiedOrchError::EstopLatched));
                    }
                } else {
                    host_estop_latched = false;
                }
            }
            let kept_tracking = self.snap.vr_pose.tracking_state;
            let safety = if host_estop_latched {
                SafetyState::Estopped
            } else if kept_tracking == TrackingState::Ok {
                SafetyState::Active
            } else {
                SafetyState::FrozenLost
            };
            self.publish_tracking(kept_tracking, safety);
            self.sync_backend_estop_epoch();
            self.dirty = true;
            return Ok(());
        }
        // Record freshness baseline from pre-rearm samples only. Frames with
        // `received > after_rearm` remain queued for evaluation against `rearm_fence`;
        // within the RPC window, drain through the LAST candidate post-rearm non-ESTOPPED
        // marker so `[IDLE(pre), ESTOPPED(pre), IDLE(post)]` does not falsely latch while
        // any trailing `ESTOPPED(post)` after that marker latches immediately.
        if let Some(after_rearm) = rearmed_at {
            let drain = if let Some((_, inbox)) = &self.robot_state_sub {
                let mut guard = inbox.lock().unwrap_or_else(|e| e.into_inner());
                guard.drain_pre_rearm(before_rearm, after_rearm)
            } else {
                RearmDrainResult {
                    pre_rearm: Vec::new(),
                    post_marker_in_rpc: Vec::new(),
                    post_marker_same_host_at: None,
                }
            };
            for sample in drain.pre_rearm {
                let release_on = sample.msg.mode.release_stop.text() == Some("on");
                if self.snap.release_stop_enabled != release_on {
                    self.snap.release_stop_enabled = release_on;
                }
                if let Some(sent) = sample.msg.sent() {
                    self.last_robot_state_sent = Some(sent.clone());
                }
                if let Some(report) = &sample.msg.robot {
                    self.last_robot_stop_confirmed = Some(report.stop_confirmed);
                }
            }
            if drain.post_marker_in_rpc.is_empty() {
                self.rearm_fence = Some(RearmFence {
                    rearmed_at: drain.post_marker_same_host_at.unwrap_or(after_rearm),
                    last_sent_before_rearm: self.last_robot_state_sent.clone(),
                    last_stop_confirmed_before_rearm: self.last_robot_stop_confirmed,
                });
            } else {
                // A trailing ESTOPPED arrived strictly after the last non-ESTOPPED marker
                // inside the RPC window: apply immediately without fencing against after_rearm.
                self.rearm_fence = None;
                self.apply_robot_state_updates(drain.post_marker_in_rpc);
                if self.snap.arp_state == ArpState::Estopped {
                    if self.backend_estop_epoch == backend_epoch_before_rpc {
                        self.backend_estop_epoch = self.backend_estop_epoch.wrapping_add(1);
                    }
                    self.prev_backend_estopped = true;
                    self.snap.vr_pose.calibrated = false;
                    self.snap.vr_pose.left_grip_held = false;
                    self.snap.vr_pose.right_grip_held = false;
                    self.prev_left_grip_held = false;
                    self.prev_right_grip_held = false;
                    self.publish_tracking(
                        self.snap.vr_pose.tracking_state,
                        SafetyState::Estopped,
                    );
                    self.refresh_start_gate_authority();
                    self.push_trace("rearm aborted: E-STOP re-latched inside RPC window");
                    let err = self.set_error(UnifiedOrchError::EstopLatched);
                    self.snap.status =
                        "[E_ESTOP_LATCHED] E-STOP re-latched during rearm · Resolve fault before rearming"
                            .into();
                    self.dirty = true;
                    return Err(err);
                }
            }
        } else {
            self.rearm_fence = None;
        }
        if self.has_concurrent_estop_during_rearm(
            authorized_host_epoch,
            host_epoch_before_rpc,
            host_latched_before_rpc,
        ) {
            return Err(self.abort_rearm_on_concurrent_estop("during RPC"));
        }
        if let Some(expected_epoch) = authorized_host_epoch {
            if dorobot_studio_core::whole_body::is_host_estop_latched() {
                if dorobot_studio_core::whole_body::clear_host_estop_if_epoch(expected_epoch) {
                    host_estop_latched = false;
                } else {
                    let stop_res = self.trigger_estop_internal();
                    self.push_trace(format!(
                        "rearm aborted: host E-STOP epoch changed during RPC (expected={expected_epoch}, stop_confirmed={})",
                        self.snap.stop_confirmed
                    ));
                    match stop_res {
                        Err(err) => return Err(err),
                        Ok(()) => {
                            let err = self.set_error(UnifiedOrchError::EstopLatched);
                            self.snap.status = format!(
                                "[E_ESTOP_LATCHED] Rearm aborted: newer host E-STOP confirmed ({})",
                                self.snap.last_stop_id.as_deref().unwrap_or("unknown")
                            );
                            self.dirty = true;
                            return Err(err);
                        }
                    }
                }
            } else {
                host_estop_latched = false;
            }
        }
        // Always invalidate calibration on rearm and NEVER overwrite real tracking LOST with OK!
        self.snap.vr_pose.calibrated = false;
        self.snap.vr_pose.left_grip_held = false;
        self.snap.vr_pose.right_grip_held = false;
        self.prev_left_grip_held = false;
        self.prev_right_grip_held = false;
        let kept_tracking = self.snap.vr_pose.tracking_state;
        let safety = if host_estop_latched {
            SafetyState::Estopped
        } else if kept_tracking == TrackingState::Ok {
            SafetyState::Active
        } else {
            SafetyState::FrozenLost
        };
        self.publish_tracking(kept_tracking, safety);
        if let Some(guided) = &mut self.guided {
            if guided.state() == GuidedState::Error {
                let _ = guided.discard();
                self.snap.guided_state = guided.state();
            }
        }
        if let Ok((names, neutral)) = SimVrPose::neutral_joint_state(&self.snap.profile_id) {
            let feed = self.live_feed.lock().unwrap_or_else(|e| e.into_inner());
            if feed.measured_joint_names == names
                && feed.measured_joint_positions.len() == names.len()
                && feed.measured_joint_positions.iter().all(|v| v.is_finite())
            {
                self.last_published_joint = Some(feed.measured_joint_positions.clone());
            } else {
                self.last_published_joint = Some(neutral);
            }
        } else {
            self.last_published_joint = None;
        }
        self.snap.status = "Rearmed & reset · Re-calibrate XR before moving".into();
        self.snap.home_seq = self.snap.home_seq.saturating_add(1);
        self.snap.capture_stage = CaptureStage::Idle;
        self.refresh_start_gate_authority();
        self.push_trace("rearm & reset complete (calibration cleared; tracking preserved)");
        // Never clear the global host E-STOP latch from orchestration.
        self.sync_backend_estop_epoch();
        self.dirty = true;
        Ok(())
    }

    fn trigger_estop_internal(&mut self) -> Result<(), UnifiedOrchError> {
        let stop_id = new_stop_id();
        self.snap.last_stop_id = Some(stop_id.clone());
        self.rearm_fence = None;
        self.snap.pending_next_episode = false;
        self.review_ready_since = None;
        self.snap.review_settle_remaining_ms = 0;
        self.snap.vr_pose.left_grip_held = false;
        self.snap.vr_pose.right_grip_held = false;
        self.snap.vr_pose.calibrated = false;
        self.prev_left_grip_held = false;
        self.prev_right_grip_held = false;
        self.snap.heartbeat_ok = false;
        self.snap.capture_stage = CaptureStage::Idle;
        self.refresh_start_gate_authority();
        if self.active_sequence.take().is_some()
            || self.snap.sequence_run.phase == SequenceRunPhase::Running
        {
            self.snap.sequence_run.phase = SequenceRunPhase::Cancelled;
            self.snap.sequence_run.error = Some("Halted by E-STOP".into());
        }
        self.publish_gesture(SimVrGesture::BothPalmsStop);
        let mut unconfirmed_reasons: Vec<String> = Vec::new();
        let mut had_backend = false;
        if let Some(arp) = &mut self.arp {
            had_backend = true;
            if let Err(e) = arp.operator_stop(&stop_id, None) {
                unconfirmed_reasons.push(format!("ARP: {e}"));
            }
            self.snap.arp_state = ArpState::Estopped;
        } else {
            self.snap.arp_state = ArpState::Estopped;
        }
        self.backend_estop_epoch = self.backend_estop_epoch.wrapping_add(1);
        self.prev_backend_estopped = true;
        if let Some(dsim) = &mut self.dsim {
            had_backend = true;
            match dsim.send_control(ControlAction::Estop) {
                Ok(resp) => {
                    self.snap.dsim_phase = resp.snapshot.phase;
                    self.snap.dsim_sim_tick = resp.snapshot.sim_tick;
                    self.snap.dsim_control_epoch = resp.snapshot.control_epoch;
                    if !resp.ok || !resp.snapshot.estop_latched {
                        unconfirmed_reasons.push(
                            "DSIM returned ok=false or estop_latched=false".into(),
                        );
                    }
                }
                Err(e) => {
                    unconfirmed_reasons.push(format!("DSIM: {e}"));
                }
            }
        }
        if !had_backend && !self.snap.stop_confirmed {
            unconfirmed_reasons.push(
                "previous backend stop remains unconfirmed (STOP_UNVERIFIED)".into(),
            );
        }
        self.publish_tracking(self.snap.vr_pose.tracking_state, SafetyState::Estopped);
        if unconfirmed_reasons.is_empty() {
            self.snap.stop_confirmed = true;
            self.clear_error();
            self.snap.status = if had_backend {
                format!("E-STOP latched & confirmed ({stop_id})")
            } else {
                format!(
                    "E-STOP latched ({stop_id}, local idle — no active robot/sim backend connected)"
                )
            };
            self.push_trace(format!(
                "E-STOP latched id={stop_id} confirmed=true had_backend={had_backend}"
            ));
            self.dirty = true;
            Ok(())
        } else {
            self.snap.stop_confirmed = false;
            let detail = unconfirmed_reasons.join("; ");
            let err = self.set_error(UnifiedOrchError::StopUnconfirmed(format!(
                "stop_id={stop_id}: {detail}"
            )));
            self.snap.status = format!(
                "E-STOP latched (STOP UNCONFIRMED — verify physical remote): {detail}"
            );
            self.dirty = true;
            Err(err)
        }
    }

    fn handle_intent(&mut self, intent: UnifiedOrchIntent) -> Result<(), UnifiedOrchError> {
        match intent {
            UnifiedOrchIntent::SelectEngine(engine) => {
                self.snap.engine = engine;
                self.clear_error();
                self.push_trace(format!("engine -> {engine:?}"));
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::SelectVrSource(source) => {
                self.snap.vr_source = source;
                self.clear_error();
                self.push_trace(format!("vr_source -> {source:?}"));
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::SetSerialLeaderConfig(cfg) => {
                self.snap.serial_leader = cfg;
                self.clear_error();
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::SelectProfile {
                profile_id,
                device_id,
            } => {
                if self.snap.sim_loopback_active || self.arp.is_some() || self.dsim.is_some() {
                    return Err(self.set_error(UnifiedOrchError::InvalidState(
                        "Disconnect active session before switching robot profile".into(),
                    )));
                }
                let exact = profile_id.trim();
                let Some(robot) = RobotProfileId::from_profile_id(exact) else {
                    return Err(self.set_error(UnifiedOrchError::InvalidConfig(format!(
                        "Unsupported robot profile_id: {exact:?}"
                    ))));
                };
                if device_id.trim().is_empty() {
                    return Err(self.set_error(UnifiedOrchError::InvalidConfig(
                        "device_id must not be empty".into(),
                    )));
                }
                self.snap.profile_id = exact.to_string();
                self.snap.device_id = device_id.trim().to_string();
                self.clear_error();
                if !robot.has_real_hands() {
                    self.snap.status = format!(
                        "Profile {exact} selected (handless: manipulation gated to VLM/Nav stubs)"
                    );
                }
                self.push_trace(format!(
                    "profile -> {} ({})",
                    self.snap.profile_id, self.snap.device_id
                ));
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::SetWebVrPort(port) => {
                self.preferred_web_vr_port = port;
                self.clear_error();
                self.push_trace(format!("web_vr_port -> {port}"));
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::SetPico4WebXrEndpoint {
                url,
                headset_connected,
                client_label,
                start_gate,
                synced_home_seq,
                enforce_start_gate,
            } => {
                if let Some(ref u) = url {
                    if let Err(err) = super::validate_webxr_url(u) {
                        return Err(self.set_error(err));
                    }
                }
                let clean_client = client_label.map(|s| {
                    s.chars()
                        .filter(|c| !c.is_control())
                        .take(64)
                        .collect::<String>()
                });
                let was_connected = self.snap.xr_headset_connected;
                if let Some(ref u) = url {
                    let sanitized = UnifiedOrchSnapshot::sanitize_public_pico4_url(u);
                    self.snap.pico4_webxr_url = Some(sanitized);
                } else if !headset_connected && start_gate.is_none() {
                    self.snap.pico4_webxr_url = None;
                }
                self.snap.xr_headset_connected = headset_connected;
                if clean_client.is_some() || !headset_connected {
                    self.snap.xr_headset_client = clean_client.clone();
                }
                if let Some(enforced) = enforce_start_gate {
                    self.snap.start_gate_enforced = enforced;
                }
                if let Some(seq) = synced_home_seq {
                    self.synced_home_seq = seq;
                }
                if let Some(gate) = start_gate {
                    self.snap.start_gate = gate.sanitized();
                }
                if headset_connected && !was_connected {
                    self.snap.vr_source = VrInputSource::LiveTelevuer;
                    // P1-7: Always require fresh XR calibration when a live PICO 4 connects.
                    self.snap.vr_pose.calibrated = false;
                    self.snap.vr_pose.left_grip_held = false;
                    self.snap.vr_pose.right_grip_held = false;
                    self.prev_left_grip_held = false;
                    self.prev_right_grip_held = false;
                    self.snap.capture_stage = CaptureStage::Idle;
                    let label = clean_client.as_deref().unwrap_or("pico4-webxr");
                    self.push_trace(format!("PICO 4 WebXR headset connected ({label}; re-calibration required)"));
                } else if !headset_connected && was_connected {
                    self.snap.vr_pose.calibrated = false;
                    self.snap.vr_pose.left_grip_held = false;
                    self.snap.vr_pose.right_grip_held = false;
                    self.prev_left_grip_held = false;
                    self.prev_right_grip_held = false;
                    self.snap.start_gate = StartGateStatus::default();
                    self.synced_home_seq = 0;
                    self.snap.capture_stage = CaptureStage::Idle;
                    self.push_trace("PICO 4 WebXR headset disconnected (calibration invalidated)");
                } else if let Some(ref u) = url {
                    let sanitized = UnifiedOrchSnapshot::sanitize_public_pico4_url(u);
                    self.push_trace(format!("PICO 4 WebXR endpoint -> {sanitized}"));
                }
                self.refresh_start_gate_authority();
                self.clear_error();
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::StartSimLoopback {
                output_root,
                task_title,
                steps,
                target_episodes,
            } => {
                if self.estop_active() {
                    return Err(self.set_error(UnifiedOrchError::EstopLatched));
                }
                self.disconnect_all();
                self.clear_error();
                let profile_id = self.snap.profile_id.clone();
                let device_id = self.snap.device_id.clone();
                let (joint_names, neutral) = match SimVrPose::neutral_joint_state(&profile_id) {
                    Ok(v) => v,
                    Err(err) => return Err(self.set_error(err)),
                };
                let step_labels = steps;
                let clean_task = sanitize_id(&task_title);
                let task_id = if clean_task.starts_with("sim-vr-") {
                    clean_task
                } else {
                    format!("sim-vr-{clean_task}")
                };
                let mut task = match CollectionTask::local(
                    &task_id,
                    &device_id,
                    &profile_id,
                    vec!["head".into()],
                    &step_labels,
                ) {
                    Ok(t) => t,
                    Err(e) => return Err(self.set_error(UnifiedOrchError::InvalidConfig(e))),
                };
                task.target_episodes = target_episodes.max(1);

                let host = match SimLoopbackHost::start(
                    &device_id,
                    &device_id,
                    &profile_id,
                    output_root.clone(),
                    joint_names.clone(),
                    Arc::clone(&self.live_feed),
                ) {
                    Ok(h) => h,
                    Err(err) => return Err(self.set_error(err)),
                };
                let ep = host.endpoints.clone();
                let session = match Self::open_zenoh_client(&ep.zenoh_endpoint) {
                    Ok(s) => s,
                    Err(err) => return Err(self.set_error(err)),
                };
                if let Err(err) = self.attach_zenoh_subs(&session, &device_id, &device_id) {
                    return Err(self.set_error(err));
                }
                let ws_client = match ArpWsClient::new(
                    &ep.arp_ws_url,
                    &ep.arp_token,
                    &ep.robot_id,
                    session.clone(),
                ) {
                    Ok(c) => c,
                    Err(e) => {
                        return Err(
                            self.set_error(UnifiedOrchError::TransportUnreachable(e.to_string()))
                        );
                    }
                };
                let mut arp = ArpRemoteBackend::new(ws_client);
                if let Err(e) = arp.connect().and_then(|()| arp.open_and_claim_lease()) {
                    return Err(self.set_error(UnifiedOrchError::TransportUnreachable(format!(
                        "ARP handshake failed: {e}"
                    ))));
                }
                let mode = select_teleop_mode(&arp, &profile_id);
                if let Err(e) = arp.enable_teleop(mode) {
                    return Err(self.set_error(UnifiedOrchError::TransportUnreachable(format!(
                        "ARP enable_teleop failed: {e}"
                    ))));
                }

                let web_vr = match WebVrServer::start(
                    self.preferred_web_vr_port,
                    Arc::clone(&self.shared_snap),
                    self.cmd_tx.clone(),
                ) {
                    Ok(s) => s,
                    Err(err) => return Err(self.set_error(err)),
                };
                let web_vr_url = web_vr.url().to_string();

                self.snap.arp_endpoint = ep.arp_ws_url;
                self.snap.zenoh_endpoint = ep.zenoh_endpoint;
                self.snap.web_vr_url = Some(web_vr_url.clone());
                self.snap.sim_loopback_active = true;
                self.snap.engine = ExecutionEngineKind::ArpZenohSim;
                self.snap.arp_state = arp.state();
                self.snap.heartbeat_ok = true;
                self.snap.latest_joint_names = joint_names;
                self.snap.latest_joint_positions = neutral.clone();
                self.last_published_joint = Some(neutral);
                self.snap.active_step_index = 0;
                self.snap.completed_episodes = 0;
                self.snap.vr_pose = SimVrPose::default();
                self.snap.sim_workspace = SimWorkspaceState::default();
                self.snap.review_settle_remaining_ms = 0;
                self.snap.pending_next_episode = false;
                self.review_ready_since = None;
                self.guided = Some(GuidedCollectionSession::new(
                    &task.task_id,
                    &task.dataset_id,
                    task.atomic_steps.clone(),
                ));
                self.snap.guided_state = GuidedState::Idle;
                self.snap.capture_stage = CaptureStage::Idle;
                self.snap.home_seq = 1;
                self.synced_home_seq = 0;
                self.snap.start_gate = StartGateStatus::default();
                self.snap.task = Some(task);
                self.output_root = Some(output_root);
                self.arp = Some(arp);
                self.arp_is_external = false;
                self.zenoh = Some(session);
                self.loopback = Some(host);
                self.web_vr = Some(web_vr);
                self.publish_tracking(TrackingState::Ok, SafetyState::Active);
                self.snap.status = format!(
                    "Sim loopback ready · ARP={} · {} · Web VR={web_vr_url}",
                    self.snap.arp_state_label(),
                    self.snap.profile_id
                );
                self.push_trace(format!(
                    "sim loopback started: ARP TeleopEnabled(lowcmd_sim) + Zenoh + Web VR {web_vr_url}"
                ));
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::ConnectExternal {
                dsim_endpoint,
                arp_ws_url,
                arp_token,
                zenoh_endpoint,
                robot_id,
            } => {
                self.clear_error();
                if self.estop_active() {
                    return Err(self.set_error(UnifiedOrchError::EstopLatched));
                }
                if let Some(ep) = dsim_endpoint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let parsed_ep = parse_dsim_endpoint(ep);
                    let ctrl_hp = parsed_ep
                        .as_ref()
                        .ok()
                        .map(|(h, cp, _)| ((*h).to_string(), *cp));
                    match parsed_ep.and_then(|(host, ctrl_port, data_port)| {
                        StudioSimClient::connect(host, data_port, ctrl_port, Duration::from_secs(3))
                            .map_err(|e| UnifiedOrchError::TransportUnreachable(e.to_string()))
                    }) {
                        Ok(mut client) => {
                            let desc = client.descriptor().clone();
                            self.snap.dsim_endpoint = ep.to_string();
                            self.snap.dsim_backend_id = desc.backend_id.clone();
                            self.snap.dsim_connected = true;
                            self.snap.home_seq = self.snap.home_seq.max(1);
                            let initial_phase = client
                                .get_status()
                                .map(|s| s.phase)
                                .unwrap_or_else(|_| "connected".into());
                            if matches!(initial_phase.as_str(), "stopped" | "reset_required") {
                                match client.send_control(ControlAction::Reset) {
                                    Ok(resp) => {
                                        self.snap.dsim_phase = resp.snapshot.phase;
                                        self.snap.dsim_frames = resp.snapshot.recorded_frames;
                                        self.snap.dsim_sim_tick = resp.snapshot.sim_tick;
                                        self.snap.dsim_control_epoch = resp.snapshot.control_epoch;
                                    }
                                    Err(_) => {
                                        self.snap.dsim_phase = initial_phase;
                                    }
                                }
                            } else {
                                self.snap.dsim_phase = initial_phase;
                            }
                            let cam_info = ctrl_hp
                                .as_ref()
                                .and_then(|(h, cp)| get_camera_info(h, *cp, Duration::from_millis(500)).ok().flatten());
                            if let Some(info) = cam_info {
                                let def_state = DsimOrbitState {
                                    azimuth: info.default_orbit.azimuth,
                                    elevation: info.default_orbit.elevation,
                                    distance: info.default_orbit.distance,
                                    lookat: info.default_orbit.lookat,
                                };
                                let act_state = DsimOrbitState {
                                    azimuth: info.active_orbit.azimuth,
                                    elevation: info.active_orbit.elevation,
                                    distance: info.active_orbit.distance,
                                    lookat: info.active_orbit.lookat,
                                };
                                self.snap.dsim_default_orbit = Some(def_state);
                                self.snap.dsim_active_orbit = Some(act_state);
                                self.snap.dsim_orbit_supported = true;
                            } else {
                                self.snap.dsim_default_orbit = None;
                                self.snap.dsim_active_orbit = None;
                                self.snap.dsim_orbit_supported = false;
                            }
                            let pub_hz = cam_info
                                .and_then(|i| i.publish_hz)
                                .or_else(|| {
                                    ctrl_hp.as_ref().and_then(|(h, cp)| {
                                        get_health_publish_hz(h, *cp, Duration::from_millis(500))
                                    })
                                });
                            if let Ok(mut feed) = self.live_feed.lock() {
                                feed.dsim_publish_hz = pub_hz;
                            }
                            if !self.snap.sim_loopback_active {
                                self.snap.engine = ExecutionEngineKind::SimProtocolDsim;
                            }
                            self.snap.status = format!(
                                "Connected DSIM backend {} ({})",
                                desc.backend_id, desc.robot_id
                            );
                            self.push_trace(format!(
                                "DSIM connected: {} ({} joints)",
                                desc.backend_id,
                                desc.joint_names.len()
                            ));
                            self.dsim = Some(client);
                            self.dsim_control_host_port = ctrl_hp;
                            self.refresh_last_published_joint_from_measured();
                            self.dirty = true;
                        }
                        Err(err) => return Err(self.set_error(err)),
                    }
                }
                if let (Some(ws), Some(tok), Some(z_ep)) = (
                    arp_ws_url.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    arp_token.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    zenoh_endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                ) {
                    if let Some(mut old_arp) = self.arp.take() {
                        if let Err(e) = old_arp.release_lease() {
                            self.snap.arp_state = old_arp.state();
                            self.snap.heartbeat_ok = false;
                            self.arp = Some(old_arp);
                            return Err(self.set_error(map_arp_error(e)));
                        }
                        self.snap.arp_state = ArpState::Disconnected;
                        self.snap.heartbeat_ok = false;
                    }
                    // Cancel any in-flight sequence and reset XR/home state before switching ARP target
                    // so stale sim actions can never dispatch stand_up/reset onto the new robot.
                    if self.active_sequence.take().is_some()
                        || self.snap.sequence_run.phase == SequenceRunPhase::Running
                    {
                        self.snap.sequence_run.phase = SequenceRunPhase::Cancelled;
                        self.snap.sequence_run.error =
                            Some("Cancelled: ARP target switched".into());
                    }
                    self.snap.vr_pose.calibrated = false;
                    self.snap.vr_pose.left_grip_held = false;
                    self.snap.vr_pose.right_grip_held = false;
                    self.prev_left_grip_held = false;
                    self.prev_right_grip_held = false;
                    self.last_published_joint = None;
                    self.snap.home_seq = 0;
                    self.synced_home_seq = 0;
                    self.rearm_fence = None;
                    self.last_robot_state_sent = None;
                    self.last_robot_stop_confirmed = None;
                    self.snap.start_gate = StartGateStatus::default();
                    self.refresh_start_gate_authority();
                    if self.snap.sim_loopback_active {
                        if let Some(web_vr) = self.web_vr.take() {
                            drop(web_vr);
                        }
                        self.snap.web_vr_url = None;
                        self.loopback = None;
                        self.guided = None;
                        self.recorder_status_sub = None;
                        self.joint_state_sub = None;
                        self.robot_state_sub = None;
                        self.zenoh = None;
                        self.snap.sim_loopback_active = false;
                        self.snap.guided_state = GuidedState::Idle;
                        self.snap.capture_stage = CaptureStage::Idle;
                    }
                    self.arp_is_external = false;
                    let rid = if robot_id.trim().is_empty() {
                        self.snap.device_id.clone()
                    } else {
                        robot_id.trim().to_string()
                    };
                    let session = match Self::open_zenoh_client(z_ep) {
                        Ok(s) => s,
                        Err(err) => return Err(self.set_error(err)),
                    };
                    if let Err(err) = self.attach_zenoh_subs(&session, &rid, &rid) {
                        return Err(self.set_error(err));
                    }
                    let ws_client = match ArpWsClient::new(ws, tok, &rid, session.clone()) {
                        Ok(c) => c,
                        Err(e) => {
                            return Err(self.set_error(UnifiedOrchError::InvalidConfig(e.to_string())));
                        }
                    };
                    let mut arp = ArpRemoteBackend::new(ws_client);
                    if let Err(e) = arp.connect().and_then(|()| arp.open_and_claim_lease()) {
                        return Err(
                            self.set_error(UnifiedOrchError::TransportUnreachable(e.to_string()))
                        );
                    }
                    let mode = select_teleop_mode(&arp, &self.snap.profile_id);
                    if let Err(e) = arp.enable_teleop(mode) {
                        return Err(
                            self.set_error(UnifiedOrchError::TransportUnreachable(e.to_string()))
                        );
                    }
                    self.snap.arp_endpoint = ws.to_string();
                    self.snap.zenoh_endpoint = z_ep.to_string();
                    self.snap.device_id = rid;
                    self.snap.arp_state = arp.state();
                    self.snap.heartbeat_ok = true;
                    self.arp = Some(arp);
                    self.arp_is_external = true;
                    self.zenoh = Some(session);
                    self.push_trace("external ARP + Zenoh connected");
                    self.dirty = true;
                }
                Ok(())
            }
            UnifiedOrchIntent::Disconnect => {
                self.disconnect_all();
                Ok(())
            }
            UnifiedOrchIntent::SimVrUpdatePose(pose) => {
                if self.estop_active() {
                    return Err(self.set_error(UnifiedOrchError::EstopLatched));
                }
                let mut clean = pose.sanitized();
                // Keep server-owned tracking/calibration flags authoritative.
                clean.tracking_state = self.snap.vr_pose.tracking_state;
                clean.calibrated = self.snap.vr_pose.calibrated;
                clean.calibration_seq = self.snap.vr_pose.calibration_seq;
                let left_released = self.prev_left_grip_held && !clean.left_grip_held;
                let right_released = self.prev_right_grip_held && !clean.right_grip_held;
                self.prev_left_grip_held = clean.left_grip_held;
                self.prev_right_grip_held = clean.right_grip_held;
                self.snap.vr_pose = clean.clone();
                self.refresh_start_gate_authority();
                let active_grip = profile_control_spec(&self.snap.profile_id)
                    .ok()
                    .and_then(|s| s.teleop_hand)
                    == Some("right");
                let grip_active = if active_grip {
                    clean.right_grip_held
                } else {
                    clean.grip_held()
                };
                if !grip_active {
                    if left_released || right_released {
                        let names = self.snap.latest_joint_names.clone();
                        let pos = self.snap.latest_joint_positions.clone();
                        self.send_dsim_joint_and_vr_pose(&names, &pos, true);
                    }
                    self.snap.status = "Grip enable released -> holding last safe pose".into();
                    self.push_trace("grip enable released -> hold");
                    self.dirty = true;
                    return Ok(());
                }
                if self.arp_is_external && self.dsim.is_none() {
                    return Err(self.set_error(UnifiedOrchError::CapabilityUnsupported(
                        "Direct VR pose streaming is disabled on external ARP targets; use onboard teleop pipeline".into(),
                    )));
                }
                if !clean.calibrated {
                    return Err(self.set_error(UnifiedOrchError::InvalidState(
                        "Calibrate virtual XR before sending motion".into(),
                    )));
                }
                if clean.tracking_state != TrackingState::Ok {
                    return Err(self.set_error(UnifiedOrchError::InvalidState(
                        "XR tracking is not OK; motion frozen".into(),
                    )));
                }
                let standalone_dsim = self.dsim.is_some() && self.arp.is_none();
                if !standalone_dsim && self.snap.arp_state != ArpState::TeleopEnabled {
                    return Err(self.set_error(UnifiedOrchError::LeaseNotHeld));
                }
                let (names, positions) = match clean.to_joint_command_clamped(
                    &self.snap.profile_id,
                    self.last_published_joint.as_deref(),
                ) {
                    Ok(v) => v,
                    Err(err) => return Err(self.set_error(err)),
                };
                self.clear_error();
                self.update_workspace_physics(&clean);
                self.publish_joint_command(names, positions);
                self.snap.status = format!(
                    "Streaming action_joint · L=({:.2},{:.2},{:.2}) g={:.2}",
                    clean.left_xyz[0], clean.left_xyz[1], clean.left_xyz[2], clean.left_gripper
                );
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::SimVrSetTrackingState(state) => {
                if state == TrackingState::Lost {
                    self.snap.vr_pose.calibrated = false;
                    self.snap.vr_pose.left_grip_held = false;
                    self.snap.vr_pose.right_grip_held = false;
                    if (self.prev_left_grip_held || self.prev_right_grip_held) && !self.estop_active() {
                        let names = self.snap.latest_joint_names.clone();
                        let pos = self.snap.latest_joint_positions.clone();
                        self.send_dsim_joint_and_vr_pose(&names, &pos, true);
                    }
                    self.prev_left_grip_held = false;
                    self.prev_right_grip_held = false;
                    if !matches!(
                        self.snap.guided_state,
                        GuidedState::Recording | GuidedState::ReviewReady
                    ) {
                        self.snap.capture_stage = CaptureStage::Idle;
                    }
                }
                self.refresh_start_gate_authority();
                let safety = if self.estop_active() {
                    SafetyState::Estopped
                } else {
                    match state {
                        TrackingState::Ok => SafetyState::Active,
                        TrackingState::Degraded => SafetyState::Clamped,
                        TrackingState::Lost => SafetyState::FrozenLost,
                    }
                };
                self.publish_tracking(state, safety);
                self.push_trace(format!("tracking -> {state:?} ({safety:?})"));
                self.snap.status = format!("XR tracking: {state:?} ({safety:?})");
                self.dirty = true;
                Ok(())
            }
            UnifiedOrchIntent::SimVrTriggerGesture(gesture) => self.handle_gesture(gesture),
            UnifiedOrchIntent::HomeRobot => self.home_robot(),
            UnifiedOrchIntent::NextEpisode => self.handle_next_episode(),
            UnifiedOrchIntent::ControllerDiscard { pressed_early } => {
                self.clear_error();
                if self.estop_active() {
                    return Err(self.set_error(UnifiedOrchError::EstopLatched));
                }
                if self.guided.is_none() {
                    return Err(self.set_error(UnifiedOrchError::NotConnected));
                }
                if self.snap.guided_state != GuidedState::ReviewReady {
                    return Err(self.set_error(UnifiedOrchError::InvalidState(format!(
                        "Controller discard only allowed in ReviewReady (got {:?})",
                        self.snap.guided_state
                    ))));
                }
                if pressed_early {
                    return Err(self.set_error(UnifiedOrchError::InvalidState(
                        "DISCARD REFUSED: PRESSED TOO EARLY (release and press again after 2s settle)".into(),
                    )));
                }
                let elapsed = self
                    .review_ready_since
                    .map(|since| since.elapsed())
                    .unwrap_or_default();
                if elapsed < DISCARD_SETTLE_DURATION {
                    self.snap.review_settle_remaining_ms = DISCARD_SETTLE_DURATION
                        .saturating_sub(elapsed)
                        .as_millis() as u64;
                    return Err(self.set_error(UnifiedOrchError::InvalidState(
                        "DISCARD REFUSED: PRESSED TOO EARLY".into(),
                    )));
                }
                self.review_ready_since = None;
                self.snap.review_settle_remaining_ms = 0;
                self.snap.pending_next_episode = false;
                self.handle_gesture(SimVrGesture::DiscardEpisode)
            }
            UnifiedOrchIntent::RunSkillSequence {
                name,
                steps,
                timeout_sim_s,
            } => self.start_skill_sequence(name, steps, timeout_sim_s),
            UnifiedOrchIntent::CancelSkillSequence => self.cancel_skill_sequence(),
            UnifiedOrchIntent::TriggerEstop => self.trigger_estop_internal(),
            UnifiedOrchIntent::RearmAndReset
            | UnifiedOrchIntent::RearmWithHostEpoch { .. } => {
                let authorized_host_epoch = match intent {
                    UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch } => {
                        Some(expected_epoch)
                    }
                    _ => None,
                };
                let res = self.handle_rearm_intent(authorized_host_epoch);
                self.snap.rearm_seq = self.snap.rearm_seq.wrapping_add(1);
                self.snap.last_rearm_error = res
                    .as_ref()
                    .err()
                    .map(|e| format!("[{}] {e}", e.contract().1));
                self.dirty = true;
                res
            }
            UnifiedOrchIntent::SendDsimControl(action_str) => {
                if self.dsim.is_none() {
                    return Err(self.set_error(UnifiedOrchError::NotConnected));
                }
                let action = match action_str.trim() {
                    "reset" => ControlAction::Reset,
                    "pause" => ControlAction::Pause,
                    "resume" => ControlAction::Resume,
                    "step" => ControlAction::Step(1),
                    "record" => ControlAction::Record,
                    "finish" => ControlAction::Finish,
                    "save" => ControlAction::Save,
                    "discard" => ControlAction::Discard,
                    "estop" => ControlAction::Estop,
                    "rearm" => ControlAction::Rearm,
                    "stop" => ControlAction::Stop,
                    other => {
                        return Err(self.set_error(UnifiedOrchError::InvalidConfig(format!(
                            "Unknown DSIM control action: {other}"
                        ))));
                    }
                };
                if matches!(action, ControlAction::Rearm)
                    && (!self.snap.stop_confirmed
                        || dorobot_studio_core::whole_body::is_host_estop_latched())
                {
                    return Err(self.set_error(if !self.snap.stop_confirmed {
                        UnifiedOrchError::StopUnconfirmed(
                            "Cannot rearm DSIM before E-STOP is confirmed".into(),
                        )
                    } else {
                        UnifiedOrchError::EstopLatched
                    }));
                }
                if self.estop_active()
                    && !matches!(
                        action,
                        ControlAction::Estop
                            | ControlAction::Stop
                            | ControlAction::Pause
                            | ControlAction::Rearm
                    )
                {
                    return Err(self.set_error(UnifiedOrchError::EstopLatched));
                }
                let Some(dsim) = &mut self.dsim else {
                    return Err(self.set_error(UnifiedOrchError::NotConnected));
                };
                let result = match dsim.send_control(action) {
                    Ok(resp) => {
                        self.clear_error();
                        self.snap.dsim_phase = resp.snapshot.phase;
                        self.snap.dsim_frames = resp.snapshot.recorded_frames;
                        self.snap.dsim_sim_tick = resp.snapshot.sim_tick;
                        self.snap.dsim_control_epoch = resp.snapshot.control_epoch;
                        self.snap.status = format!("DSIM {action_str} -> {}", self.snap.dsim_phase);
                        self.push_trace(format!(
                            "DSIM {action_str} ok (phase={} tick={})",
                            self.snap.dsim_phase, self.snap.dsim_sim_tick
                        ));
                        Ok(())
                    }
                    Err(e) => Err(self.set_error(map_dsim_error(e))),
                };
                self.dirty = true;
                result
            }
            UnifiedOrchIntent::SetDsimOrbit {
                azimuth,
                elevation,
                distance,
                lookat,
                reset,
            } => {
                let orbit_opt = if reset {
                    None
                } else {
                    if ![azimuth, elevation, distance]
                        .iter()
                        .chain(lookat.iter())
                        .all(|v| v.is_finite())
                    {
                        return Err(self.set_orbit_error(UnifiedOrchError::InvalidConfig(
                            "DSIM orbit values must be finite".into(),
                        )));
                    }
                    if !(-89.0..=89.0).contains(&elevation) {
                        return Err(self.set_orbit_error(UnifiedOrchError::InvalidConfig(format!(
                            "DSIM orbit elevation {elevation} out of [-89, 89]"
                        ))));
                    }
                    if !(0.15..=50.0).contains(&distance) {
                        return Err(self.set_orbit_error(UnifiedOrchError::InvalidConfig(format!(
                            "DSIM orbit distance {distance} out of [0.15, 50]"
                        ))));
                    }
                    if lookat.iter().map(|v| v * v).sum::<f64>() > 10000.0_f64.powi(2) {
                        return Err(self.set_orbit_error(UnifiedOrchError::InvalidConfig(
                            "DSIM orbit lookat magnitude exceeds limit".into(),
                        )));
                    }
                    Some(DsimCameraOrbit {
                        azimuth,
                        elevation,
                        distance,
                        lookat,
                    })
                };
                if self.dsim.is_none() {
                    return Err(self.set_orbit_error(UnifiedOrchError::NotConnected));
                }
                let Some((ref host, ctrl_port)) = self.dsim_control_host_port else {
                    return Err(self.set_orbit_error(UnifiedOrchError::NotConnected));
                };
                if !self.snap.dsim_orbit_supported {
                    return Err(self.set_orbit_error(UnifiedOrchError::CapabilityUnsupported(
                        "DSIM backend does not advertise free-camera orbit".into(),
                    )));
                }
                match set_camera_orbit(host, ctrl_port, Duration::from_millis(250), orbit_opt, reset) {
                    Ok(()) => {
                        if self.last_error_from_orbit {
                            self.clear_error();
                        }
                        if reset {
                            self.snap.dsim_active_orbit = self.snap.dsim_default_orbit;
                            self.push_trace("DSIM camera orbit reset");
                        } else if let Some(o) = orbit_opt {
                            self.snap.dsim_active_orbit = Some(DsimOrbitState {
                                azimuth: o.azimuth,
                                elevation: o.elevation,
                                distance: o.distance,
                                lookat: o.lookat,
                            });
                        }
                        self.dirty = true;
                        Ok(())
                    }
                    Err(e) => {
                        let mapped = map_dsim_error(ClientError::Control(e));
                        if matches!(mapped, UnifiedOrchError::CapabilityUnsupported(_)) {
                            self.snap.dsim_orbit_supported = false;
                        }
                        Err(self.set_orbit_error(mapped))
                    }
                }
            }
            UnifiedOrchIntent::StartManagedSimEnvironment {
                output_root,
                task_title,
            } => self.start_managed_sim_environment(output_root, task_title),
            UnifiedOrchIntent::StopManagedSimEnvironment => {
                self.stop_managed_sim_environment();
                Ok(())
            }
            UnifiedOrchIntent::StartManagedPico4Server {
                lan_ip,
                port,
                public_relay_url,
            } => self.start_managed_pico4_server(lan_ip, port, public_relay_url),
            UnifiedOrchIntent::StopManagedPico4Server => {
                self.stop_managed_pico4_server();
                Ok(())
            }
            UnifiedOrchIntent::RotatePico4PairingPin => {
                if let Some(server) = self.pico4_server.as_ref() {
                    let info = server.rotate_pairing_pin("manual");
                    self.snap.pico4_pairing_pin = Some(info.pin_formatted);
                    self.snap.pico4_paired_full_url = Some(server.paired_full_url());
                    self.push_trace("rotated PICO 4 pairing PIN and session token");
                    self.dirty = true;
                    Ok(())
                } else {
                    Err(self.set_error(UnifiedOrchError::NotConnected))
                }
            }
        }
    }

    fn start_managed_sim_environment(
        &mut self,
        output_root: PathBuf,
        task_title: String,
    ) -> Result<(), UnifiedOrchError> {
        self.clear_error();
        if self.estop_active() {
            return Err(self.set_error(UnifiedOrchError::EstopLatched));
        }
        // Gate B S2: fail closed on handless profiles BEFORE spawning any simulator process.
        if let Err(err) = profile_control_spec(&self.snap.profile_id) {
            self.snap.dsim_service.phase = ManagedServicePhase::Failed;
            self.snap.dsim_service.error_zh = Some(format!(
                "当前本体 {} 无真实手部执行器，已阻止启动抓取仿真。",
                self.snap.profile_id
            ));
            self.snap.dsim_service.error_en = Some(err.to_string());
            self.snap.sim_env_starting_step = None;
            self.dirty = true;
            return Err(self.set_error(err));
        }
        if matches!(
            self.snap.dsim_service.phase,
            ManagedServicePhase::Starting | ManagedServicePhase::Probing
        ) {
            return Ok(());
        }
        if self.snap.dsim_connected && self.snap.sim_loopback_active {
            return Ok(());
        }
        self.stop_managed_pico4_server();
        self.disconnect_all();
        if let Some(mut old) = self.managed_dsim.take() {
            old.stop_graceful(ManagedServiceKind::DsimMujoco.stop_grace());
        }
        self.dsim_start_gen = self.dsim_start_gen.wrapping_add(1);
        let gen = self.dsim_start_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.dsim_start_cancel = Some(Arc::clone(&cancel));
        self.snap.dsim_service.phase = ManagedServicePhase::Starting;
        self.snap.dsim_service.error_zh = None;
        self.snap.dsim_service.error_en = None;
        self.snap.sim_env_starting_step = Some("1/3 正在检查仿真环境与端口…".into());
        self.snap.status = "Starting managed simulation environment...".into();
        self.dirty = true;

        let profile_id = self.snap.profile_id.clone();
        let tx = self.cmd_tx.clone();
        let _ = thread::Builder::new()
            .name("managed-dsim-start".into())
            .spawn(move || {
                let result = launch_or_attach_dsim(&profile_id, &cancel);
                let _ = tx.send(WorkerMsg::ManagedDsimReady {
                    gen,
                    output_root,
                    task_title,
                    result,
                });
            });
        Ok(())
    }

    fn handle_managed_dsim_ready(
        &mut self,
        gen: u64,
        output_root: PathBuf,
        task_title: String,
        result: Result<ManagedDsimLaunch, (String, String, UnifiedOrchError)>,
    ) {
        if gen != self.dsim_start_gen {
            if let Ok(mut launch) = result {
                if let Some(mut child) = launch.child.take() {
                    child.stop_graceful(ManagedServiceKind::DsimMujoco.stop_grace());
                }
            }
            return;
        }
        self.dsim_start_cancel = None;
        if self.estop_active() || self.estop_pending.load(Ordering::SeqCst) {
            if let Ok(mut launch) = result {
                if let Some(mut child) = launch.child.take() {
                    child.stop_graceful(ManagedServiceKind::DsimMujoco.stop_grace());
                }
            }
            self.snap.dsim_service.phase = ManagedServicePhase::Stopped;
            self.snap.sim_env_starting_step = None;
            let _ = self.set_error(UnifiedOrchError::EstopLatched);
            self.dirty = true;
            return;
        }
        match result {
            Ok(mut launch) => {
                let ep = launch.endpoint.clone();
                let owned_child = launch.child.take();
                let ownership = launch.ownership;
                let pid = launch.pid;
                self.snap.sim_env_starting_step = Some("2/3 正在启动回环与网页 VR…".into());
                let loop_res = self.handle_intent(UnifiedOrchIntent::StartSimLoopback {
                    output_root,
                    task_title,
                    steps: vec![
                        "reach_target".into(),
                        "grasp_object".into(),
                        "place_and_release".into(),
                    ],
                    target_episodes: 1,
                });
                if let Err(err) = loop_res {
                    if let Some(mut c) = owned_child {
                        c.stop_graceful(ManagedServiceKind::DsimMujoco.stop_grace());
                    }
                    self.snap.dsim_service.phase = ManagedServicePhase::Failed;
                    self.snap.dsim_service.error_zh = Some(format!("启动回环失败: {err}"));
                    self.snap.dsim_service.error_en = Some(err.to_string());
                    self.snap.sim_env_starting_step = None;
                    self.dirty = true;
                    return;
                }
                self.snap.sim_env_starting_step = Some("3/3 正在连接 MuJoCo DSIM…".into());
                let device_id = self.snap.device_id.clone();
                let conn_res = self.handle_intent(UnifiedOrchIntent::ConnectExternal {
                    dsim_endpoint: Some(ep.clone()),
                    arp_ws_url: None,
                    arp_token: None,
                    zenoh_endpoint: None,
                    robot_id: device_id,
                });
                if let Err(err) = conn_res {
                    if let Some(mut c) = owned_child {
                        c.stop_graceful(ManagedServiceKind::DsimMujoco.stop_grace());
                    }
                    self.disconnect_all();
                    self.snap.dsim_service.phase = ManagedServicePhase::Failed;
                    self.snap.dsim_service.error_zh = Some(format!("连接 DSIM 失败: {err}"));
                    self.snap.dsim_service.error_en = Some(err.to_string());
                    self.snap.sim_env_starting_step = None;
                    self.dirty = true;
                    return;
                }
                self.managed_dsim = owned_child;
                self.refresh_last_published_joint_from_measured();
                self.snap.dsim_service.phase = ManagedServicePhase::Running;
                self.snap.dsim_service.ownership = ownership;
                self.snap.dsim_service.endpoint = Some(ep);
                self.snap.dsim_service.pid = pid;
                self.snap.dsim_service.error_zh = None;
                self.snap.dsim_service.error_en = None;
                self.snap.sim_env_starting_step = None;
                let cands = list_lan_ipv4_candidates(self.snap.pico4_relay_mode);
                if self.snap.pico4_selected_lan_ip.as_deref().is_none_or(|sel| !cands.iter().any(|c| c.ip == sel)) {
                    self.snap.pico4_selected_lan_ip = cands.first().map(|c| c.ip.clone());
                }
                self.snap.pico4_lan_candidates = cands;
                self.dirty = true;
            }
            Err((zh, en, err)) => {
                self.snap.dsim_service.phase = ManagedServicePhase::Failed;
                self.snap.dsim_service.ownership = ServiceOwnership::None;
                self.snap.dsim_service.endpoint = None;
                self.snap.dsim_service.pid = None;
                self.snap.dsim_service.error_zh = Some(zh);
                self.snap.dsim_service.error_en = Some(en);
                self.snap.sim_env_starting_step = None;
                let _ = self.set_error(err);
                self.dirty = true;
            }
        }
    }

    fn stop_managed_sim_environment(&mut self) {
        self.dsim_start_gen = self.dsim_start_gen.wrapping_add(1);
        if let Some(cancel) = self.dsim_start_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.stop_managed_pico4_server();
        self.disconnect_all();
        if let Some(mut child) = self.managed_dsim.take() {
            child.stop_graceful(ManagedServiceKind::DsimMujoco.stop_grace());
        }
        self.snap.dsim_service.phase = ManagedServicePhase::Stopped;
        self.snap.dsim_service.ownership = ServiceOwnership::None;
        self.snap.dsim_service.endpoint = None;
        self.snap.dsim_service.pid = None;
        self.snap.dsim_service.error_zh = None;
        self.snap.dsim_service.error_en = None;
        self.snap.sim_env_starting_step = None;
        self.dirty = true;
    }

    fn start_managed_pico4_server(
        &mut self,
        lan_ip: Option<String>,
        port: u16,
        public_relay_url: Option<String>,
    ) -> Result<(), UnifiedOrchError> {
        self.clear_error();
        if !self.snap.sim_loopback_active
            && !self.snap.dsim_connected
            && self.snap.web_vr_url.is_none()
        {
            let err = UnifiedOrchError::InvalidState(
                "Start the simulation environment before pairing PICO 4".into(),
            );
            self.snap.pico4_service.phase = ManagedServicePhase::Failed;
            self.snap.pico4_service.error_zh =
                Some("请先启动上方仿真环境，再启动 PICO 4 配对服务。".into());
            self.snap.pico4_service.error_en = Some(err.to_string());
            self.dirty = true;
            return Err(self.set_error(err));
        }
        let clean_relay = public_relay_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        if let Some(ref relay) = clean_relay {
            if !relay.starts_with("https://") {
                let err = UnifiedOrchError::InvalidConfig(
                    "FRP / relay URL must start with https:// (Fail-Closed)".into(),
                );
                self.snap.pico4_service.phase = ManagedServicePhase::Failed;
                self.snap.pico4_service.error_zh =
                    Some("公网隧道 / FRP 地址必须使用 https://。".into());
                self.snap.pico4_service.error_en = Some(err.to_string());
                self.dirty = true;
                return Err(self.set_error(err));
            }
            if let Err(err) = super::validate_webxr_url(relay) {
                self.snap.pico4_service.phase = ManagedServicePhase::Failed;
                self.snap.pico4_service.error_zh = Some(format!("公网隧道地址无效: {err}"));
                self.snap.pico4_service.error_en = Some(err.to_string());
                self.dirty = true;
                return Err(self.set_error(err));
            }
        }
        let relay_mode = clean_relay.is_some();
        let prev_lan = self.snap.pico4_selected_lan_ip.clone();
        self.stop_managed_pico4_server();

        #[cfg(test)]
        let test_ephemeral = self.pico4_test_loopback_ephemeral;
        #[cfg(not(test))]
        let test_ephemeral = false;

        let target_port = if test_ephemeral && port == 0 {
            0
        } else if port == 0 {
            8012
        } else {
            port
        };
        let cands = list_lan_ipv4_candidates(relay_mode);
        self.snap.pico4_lan_candidates = cands.clone();
        let is_valid_lan = |ip: &str| {
            cands.iter().any(|c| c.ip == ip) || ip.parse::<std::net::Ipv4Addr>().is_ok()
        };
        let chosen_lan = lan_ip
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && (relay_mode || is_valid_lan(s)))
            .or_else(|| {
                prev_lan
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty() && is_valid_lan(s))
            })
            .or_else(|| cands.first().map(|c| c.ip.clone()))
            .unwrap_or_else(|| "127.0.0.1".into());
        self.snap.pico4_selected_lan_ip = Some(chosen_lan.clone());
        self.snap.pico4_relay_mode = relay_mode;
        self.snap.pico4_relay_url = clean_relay.clone();

        let bind_host = if relay_mode || test_ephemeral {
            "127.0.0.1".to_string()
        } else {
            "0.0.0.0".to_string()
        };
        #[cfg(test)]
        let cert_dir = self
            .pico4_test_cert_dir
            .clone()
            .unwrap_or_else(|| dorobot_studio_core::runtime::user_data().join("tls").join("pico4"));
        #[cfg(not(test))]
        let cert_dir = dorobot_studio_core::runtime::user_data().join("tls").join("pico4");
        let cfg = Pico4ServerConfig {
            lan_host: chosen_lan,
            bind_host,
            port: target_port,
            relay_url: clean_relay,
            cert_dir,
            fps: 20.0,
            jpeg_quality: 72,
        };
        let pin_tx = self.cmd_tx.clone();
        match Pico4WebXrServer::start(
            cfg,
            Arc::clone(&self.shared_snap),
            Arc::clone(&self.estop_pending),
            self.cmd_tx.clone(),
            move |info| {
                let _ = pin_tx.send(WorkerMsg::Pico4PinUpdated(Some(info.pin_formatted.clone())));
            },
        ) {
            Ok(server) => {
                let info = server.info.clone();
                self.pico4_server = Some(server);
                self.snap.pico4_service.phase = ManagedServicePhase::Running;
                self.snap.pico4_service.ownership = ServiceOwnership::Managed;
                self.snap.pico4_service.endpoint = Some(info.pairing_url.clone());
                self.snap.pico4_service.pid = Some(std::process::id());
                self.snap.pico4_service.error_zh = None;
                self.snap.pico4_service.error_en = None;
                self.snap.pico4_service.log_tail = vec![format!(
                    "in-process Rust HTTPS/WSS listening on {}:{}",
                    info.bind_host, info.bound_port
                )];
                self.snap.pico4_selected_lan_ip = Some(info.lan_host);
                self.snap.pico4_relay_mode = info.relay_mode;
                self.snap.pico4_relay_url = info.relay_url;
                self.snap.pico4_pairing_url = Some(info.pairing_url.clone());
                self.snap.pico4_paired_full_url = Some(info.paired_full_url);
                self.snap.pico4_webxr_url = Some(info.pairing_url);
                self.snap.pico4_pairing_pin = Some(info.pin_formatted);
                self.push_trace(format!(
                    "PICO 4 in-process Rust HTTPS/WSS ready (bind={}:{})",
                    info.bind_host, info.bound_port
                ));
                self.dirty = true;
                Ok(())
            }
            Err((zh, en)) => {
                let err = UnifiedOrchError::TransportUnreachable(en.clone());
                self.snap.pico4_service.phase = ManagedServicePhase::Failed;
                self.snap.pico4_service.ownership = ServiceOwnership::None;
                self.snap.pico4_service.endpoint = None;
                self.snap.pico4_service.pid = None;
                self.snap.pico4_service.error_zh = Some(zh);
                self.snap.pico4_service.error_en = Some(en);
                self.dirty = true;
                Err(self.set_error(err))
            }
        }
    }

    fn stop_managed_pico4_server(&mut self) {
        if let Some(mut server) = self.pico4_server.take() {
            server.stop();
        }
        self.snap.pico4_service.phase = ManagedServicePhase::Stopped;
        self.snap.pico4_service.ownership = ServiceOwnership::None;
        self.snap.pico4_service.endpoint = None;
        self.snap.pico4_service.pid = None;
        self.snap.pico4_service.error_zh = None;
        self.snap.pico4_service.error_en = None;
        self.snap.pico4_service.log_tail.clear();
        self.snap.pico4_pairing_pin = None;
        self.snap.pico4_pairing_url = None;
        self.snap.pico4_paired_full_url = None;
        self.snap.pico4_webxr_url = None;
        if self.snap.xr_headset_connected {
            self.snap.xr_headset_connected = false;
            self.snap.xr_headset_client = None;
            self.snap.vr_pose.calibrated = false;
            self.snap.vr_pose.left_grip_held = false;
            self.snap.vr_pose.right_grip_held = false;
            self.prev_left_grip_held = false;
            self.prev_right_grip_held = false;
            self.snap.start_gate = StartGateStatus::default();
            self.synced_home_seq = 0;
            self.snap.capture_stage = CaptureStage::Idle;
        }
        self.dirty = true;
    }

    fn handle_gesture(&mut self, gesture: SimVrGesture) -> Result<(), UnifiedOrchError> {
        self.clear_error();
        if self.estop_active() && gesture != SimVrGesture::BothPalmsStop {
            return Err(self.set_error(UnifiedOrchError::EstopLatched));
        }
        let result = match gesture {
            SimVrGesture::CalibrateXr => {
                self.snap.vr_pose.calibrated = true;
                self.snap.vr_pose.calibration_seq =
                    self.snap.vr_pose.calibration_seq.saturating_add(1);
                let safety = if self.snap.vr_pose.tracking_state == TrackingState::Ok {
                    SafetyState::Active
                } else {
                    SafetyState::FrozenLost
                };
                self.publish_tracking(self.snap.vr_pose.tracking_state, safety);
                self.send_recorder_cmd(RecorderCmd::CalibrateXr {
                    source_id: "page_sim_vr".into(),
                });
                if matches!(self.snap.guided_state, GuidedState::Idle | GuidedState::Uploaded) {
                    self.snap.capture_stage = CaptureStage::ReadyToStart;
                }
                self.refresh_start_gate_authority();
                self.publish_gesture(gesture);
                self.snap.status = format!(
                    "Sim XR calibrated (#{})",
                    self.snap.vr_pose.calibration_seq
                );
                self.push_trace(format!(
                    "XR calibrated seq={}",
                    self.snap.vr_pose.calibration_seq
                ));
                Ok(())
            }
            SimVrGesture::Pinch => {
                let any_held = self.snap.vr_pose.grip_held();
                if self.snap.vr_pose.left_grip_held {
                    self.snap.vr_pose.left_gripper = 1.0;
                }
                if self.snap.vr_pose.right_grip_held {
                    self.snap.vr_pose.right_gripper = 1.0;
                }
                self.publish_gesture(gesture);
                let res = if any_held && self.snap.vr_pose.calibrated {
                    let pose = self.snap.vr_pose.clone();
                    self.handle_intent(UnifiedOrchIntent::SimVrUpdatePose(pose))
                } else {
                    Ok(())
                };
                self.push_trace("gesture PINCH -> active-grip gripper=1.0");
                res
            }
            SimVrGesture::OpenPalm => {
                let any_held = self.snap.vr_pose.grip_held();
                if self.snap.vr_pose.left_grip_held {
                    self.snap.vr_pose.left_gripper = 0.0;
                }
                if self.snap.vr_pose.right_grip_held {
                    self.snap.vr_pose.right_gripper = 0.0;
                }
                self.publish_gesture(gesture);
                let res = if any_held && self.snap.vr_pose.calibrated {
                    let pose = self.snap.vr_pose.clone();
                    self.handle_intent(UnifiedOrchIntent::SimVrUpdatePose(pose))
                } else {
                    Ok(())
                };
                self.push_trace("gesture OPEN_PALM -> active-grip gripper=0.0");
                res
            }
            SimVrGesture::BothPalmsStop => self.handle_intent(UnifiedOrchIntent::TriggerEstop),
            SimVrGesture::RecordToggle => {
                self.publish_gesture(gesture);
                match self.snap.guided_state {
                    GuidedState::Idle | GuidedState::Uploaded => {
                        self.handle_gesture(SimVrGesture::StartEpisode)
                    }
                    GuidedState::Recording => self.handle_gesture(SimVrGesture::StopEpisode),
                    GuidedState::ReviewReady => self.handle_gesture(SimVrGesture::KeepAndSave),
                    other => Err(self.set_error(UnifiedOrchError::InvalidState(format!(
                        "RECORD_TOGGLE invalid in state {other:?}"
                    )))),
                }
            }
            SimVrGesture::Home => self.home_robot(),
            SimVrGesture::NextEpisode => self.handle_next_episode(),
            SimVrGesture::StartEpisode => {
                if self.is_start_gate_active() {
                    self.refresh_start_gate_authority();
                    if !self.snap.start_gate.ready {
                        let reason = self
                            .snap
                            .start_gate
                            .block_reason
                            .as_deref()
                            .unwrap_or("NOT_READY");
                        return Err(self.set_error(UnifiedOrchError::InvalidState(format!(
                            "START_GATE_BLOCKED: {reason}"
                        ))));
                    }
                }
                let Some(guided) = &mut self.guided else {
                    return Err(self.set_error(UnifiedOrchError::NotConnected));
                };
                let uuid = Uuid::new_v4().to_string();
                match guided.start(&uuid, false) {
                    Ok(cmd) => {
                        self.snap.guided_state = guided.state();
                        self.snap.capture_stage = CaptureStage::Recording;
                        self.snap.active_step_index = 0;
                        self.review_ready_since = None;
                        self.snap.review_settle_remaining_ms = 0;
                        self.send_recorder_cmd(cmd);
                        self.publish_gesture(gesture);
                        self.snap.status = format!("Recording episode {uuid}");
                        self.push_trace(format!("recorder StartEpisode {uuid}"));
                        Ok(())
                    }
                    Err(e) => Err(self.set_error(UnifiedOrchError::InvalidState(e.to_string()))),
                }
            }
            SimVrGesture::MarkStep => {
                let Some(guided) = &mut self.guided else {
                    return Err(self.set_error(UnifiedOrchError::NotConnected));
                };
                match guided.mark_step(now_utc_ns()) {
                    Ok(cmd) => {
                        self.snap.guided_state = guided.state();
                        self.snap.active_step_index = guided.marked_steps();
                        self.send_recorder_cmd(cmd);
                        self.publish_gesture(gesture);
                        self.snap.status =
                            format!("Marked step {}", self.snap.active_step_index);
                        self.push_trace(format!(
                            "recorder MarkStep index={}",
                            self.snap.active_step_index
                        ));
                        Ok(())
                    }
                    Err(e) => Err(self.set_error(UnifiedOrchError::InvalidState(e.to_string()))),
                }
            }
            SimVrGesture::StopEpisode => {
                let Some(guided) = &mut self.guided else {
                    return Err(self.set_error(UnifiedOrchError::NotConnected));
                };
                match guided.stop() {
                    Ok(cmd) => {
                        self.snap.guided_state = guided.state();
                        self.snap.capture_stage = CaptureStage::Stopping;
                        self.send_recorder_cmd(cmd);
                        self.publish_gesture(gesture);
                        self.snap.status = "Stopping episode -> awaiting ReviewReady".into();
                        self.push_trace("recorder StopEpisode");
                        Ok(())
                    }
                    Err(e) => Err(self.set_error(UnifiedOrchError::InvalidState(e.to_string()))),
                }
            }
            SimVrGesture::KeepAndSave => {
                let Some(guided) = &mut self.guided else {
                    return Err(self.set_error(UnifiedOrchError::NotConnected));
                };
                let local_dest = self
                    .output_root
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                match guided.upload(&local_dest) {
                    Ok(cmd) => {
                        self.snap.guided_state = guided.state();
                        self.snap.capture_stage = CaptureStage::Uploading;
                        self.review_ready_since = None;
                        self.snap.review_settle_remaining_ms = 0;
                        self.send_recorder_cmd(cmd);
                        self.publish_gesture(gesture);
                        self.snap.status = "Saving episode locally as LeRobot v3 (queued for manual upload)".into();
                        self.push_trace("recorder SaveLocalEpisode (LeRobot v3, pending manual upload)");
                        Ok(())
                    }
                    Err(e) => Err(self.set_error(UnifiedOrchError::InvalidState(e.to_string()))),
                }
            }
            SimVrGesture::DiscardEpisode => {
                let Some(guided) = &mut self.guided else {
                    return Err(self.set_error(UnifiedOrchError::NotConnected));
                };
                match guided.discard() {
                    Ok(cmd) => {
                        self.snap.guided_state = guided.state();
                        self.snap.active_step_index = 0;
                        self.review_ready_since = None;
                        self.snap.review_settle_remaining_ms = 0;
                        self.snap.pending_next_episode = false;
                        self.send_recorder_cmd(cmd);
                        self.publish_gesture(gesture);
                        if self.snap.arp_state != ArpState::Estopped && self.snap.vr_pose.calibrated {
                            let _ = self.home_robot();
                            self.snap.capture_stage = CaptureStage::ReadyToStart;
                            self.refresh_start_gate_authority();
                            self.snap.status = "Episode discarded · homed -> ReadyToStart".into();
                        } else {
                            self.snap.capture_stage = CaptureStage::Idle;
                            self.snap.status = "Episode discarded".into();
                        }
                        self.push_trace("recorder DiscardEpisode");
                        Ok(())
                    }
                    Err(e) => Err(self.set_error(UnifiedOrchError::InvalidState(e.to_string()))),
                }
            }
        };
        self.dirty = true;
        result
    }

    fn send_recorder_cmd(&self, cmd: RecorderCmd) {
        if let Some(session) = &self.zenoh {
            if let Ok(bytes) = serde_json::to_vec(&cmd) {
                let _ = session
                    .put(recorder_command_topic(&self.snap.device_id), bytes)
                    .wait();
            }
        }
    }

    fn apply_robot_state_updates(&mut self, robot_state_updates: Vec<ArrivedRobotState>) {
        for sample in robot_state_updates {
            let release_on = sample.msg.mode.release_stop.text() == Some("on");
            if self.snap.release_stop_enabled != release_on {
                self.snap.release_stop_enabled = release_on;
                self.dirty = true;
            }
            if let Some(sent) = sample.msg.sent() {
                self.last_robot_state_sent = Some(sent.clone());
            }
            if let Some(report) = &sample.msg.robot {
                self.last_robot_stop_confirmed = Some(report.stop_confirmed);
            }
            if is_robot_state_estopped(&sample.msg) {
                if let Some(fence) = &self.rearm_fence {
                    if !is_post_rearm_estop_fresh(fence, &sample) {
                        continue;
                    }
                }
                self.rearm_fence = None;
                if let Some(arp) = &mut self.arp {
                    if arp.state() != ArpState::Estopped {
                        arp.mark_remote_estop();
                    }
                }
                if self.snap.arp_state != ArpState::Estopped {
                    self.snap.arp_state = ArpState::Estopped;
                    self.snap.heartbeat_ok = false;
                    self.snap.vr_pose.calibrated = false;
                    self.snap.vr_pose.left_grip_held = false;
                    self.snap.vr_pose.right_grip_held = false;
                    self.prev_left_grip_held = false;
                    self.prev_right_grip_held = false;
                    if self.active_sequence.take().is_some()
                        || self.snap.sequence_run.phase == SequenceRunPhase::Running
                    {
                        self.snap.sequence_run.phase = SequenceRunPhase::Cancelled;
                        self.snap.sequence_run.error = Some("Halted by remote E-STOP".into());
                    }
                    self.snap.capture_stage = CaptureStage::Idle;
                    self.refresh_start_gate_authority();
                    self.sync_backend_estop_epoch();
                    self.dirty = true;
                }
            } else if let Some(fence) = &self.rearm_fence {
                if is_post_rearm_non_estop_fresh(fence, &sample) {
                    self.rearm_fence = None;
                }
            }
        }
    }

    fn sync_arp_lease_and_heartbeat(&mut self) {
        if let Some(arp) = &mut self.arp {
            // Intentionally read `prev_state` from `self.snap.arp_state` (not `arp.state()`):
            // background vendor heartbeat failure transitions `arp.state()` to `Estopped` before
            // `maintain_lease()` runs, whereas worker-initiated transitions (`TriggerEstop`,
            // `apply_robot_state_updates`) already sync `self.snap.arp_state` on this thread.
            // Thus any `arp.state() == Estopped && prev_state != Estopped` edge is a
            // backend-initiated stop (heartbeat/lease loss) that must run full cleanup and record
            // `stop_confirmed = arp.has_confirmed_stop_epoch()` fail-closed.
            let prev_state = self.snap.arp_state;
            let prev_hb = self.snap.heartbeat_ok;
            let hb_res = arp.maintain_lease();
            self.snap.arp_state = arp.state();
            self.snap.heartbeat_ok =
                matches!(self.snap.arp_state, ArpState::LeaseHeld | ArpState::TeleopEnabled)
                    && hb_res.is_ok();
            if self.snap.arp_state == ArpState::Estopped && prev_state != ArpState::Estopped {
                self.rearm_fence = None;
                self.snap.stop_confirmed = arp.has_confirmed_stop_epoch();
                self.snap.vr_pose.calibrated = false;
                self.snap.vr_pose.left_grip_held = false;
                self.snap.vr_pose.right_grip_held = false;
                self.prev_left_grip_held = false;
                self.prev_right_grip_held = false;
                if self.active_sequence.take().is_some()
                    || self.snap.sequence_run.phase == SequenceRunPhase::Running
                {
                    self.snap.sequence_run.phase = SequenceRunPhase::Cancelled;
                    self.snap.sequence_run.error =
                        Some("Halted by ARP heartbeat loss E-STOP".into());
                }
                self.snap.capture_stage = CaptureStage::Idle;
                self.refresh_start_gate_authority();
                if !self.snap.stop_confirmed {
                    self.snap.status =
                        "ARP heartbeat lost — E-STOP UNCONFIRMED (verify physical remote)".into();
                    let _ = self.set_error(UnifiedOrchError::StopUnconfirmed(
                        "ARP heartbeat loss emergency stop unconfirmed".into(),
                    ));
                }
                self.dirty = true;
            }
            if self.snap.arp_state != prev_state || self.snap.heartbeat_ok != prev_hb {
                self.dirty = true;
            }
            self.sync_backend_estop_epoch();
        }
    }

    fn tick(&mut self) {
        let mut dsim_died: Option<Vec<String>> = None;
        if let Some(child) = self.managed_dsim.as_mut() {
            let tail = child.log_tail();
            if tail != self.snap.dsim_service.log_tail {
                self.snap.dsim_service.log_tail = tail.clone();
                self.dirty = true;
            }
            if !child.is_alive() {
                dsim_died = Some(tail);
            }
        }
        if let Some(tail) = dsim_died {
            if let Some(mut child) = self.managed_dsim.take() {
                child.stop_graceful(Duration::from_millis(50));
            }
            self.dsim = None;
            self.dsim_control_host_port = None;
            self.snap.dsim_connected = false;
            self.snap.dsim_phase = "error".into();
            self.snap.dsim_preview = None;
            self.snap.dsim_cameras.clear();
            self.snap.dsim_default_orbit = None;
            self.snap.dsim_active_orbit = None;
            self.snap.dsim_orbit_supported = false;
            self.snap.dsim_service.phase = ManagedServicePhase::Failed;
            self.snap.dsim_service.pid = None;
            let suffix = tail
                .last()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            self.snap.dsim_service.error_zh = Some(format!("MuJoCo DSIM 进程已意外退出{suffix}"));
            self.snap.dsim_service.error_en = Some(format!("MuJoCo DSIM process exited unexpectedly{suffix}"));
            self.dirty = true;
        }
        self.sync_arp_lease_and_heartbeat();

        let mut recorder_updates = Vec::new();
        if let Some(sub) = &self.recorder_status_sub {
            while let Ok(Some(sample)) = sub.try_recv() {
                if let Ok(status) =
                    serde_json::from_slice::<RecorderStatus>(&sample.payload().to_bytes())
                {
                    recorder_updates.push(status);
                }
            }
        }
        let mut auto_next = false;
        let mut uploaded_completed = false;
        for status in recorder_updates {
            let was_uploaded = self
                .snap
                .recorder_status
                .as_ref()
                .is_some_and(|s| s.state == RecorderState::Uploaded);
            let prev_guided = self.snap.guided_state;
            let accepted = if let Some(guided) = &mut self.guided {
                let ok = guided.apply_status(&status);
                self.snap.guided_state = guided.state();
                ok
            } else {
                true
            };
            if !accepted {
                continue;
            }
            self.snap.capture_stage = match self.snap.guided_state {
                GuidedState::Recording => CaptureStage::Recording,
                GuidedState::Stopping => CaptureStage::Stopping,
                GuidedState::ReviewReady => CaptureStage::ReviewReady,
                GuidedState::Uploading => CaptureStage::Uploading,
                GuidedState::Uploaded => CaptureStage::Uploaded,
                GuidedState::Error => CaptureStage::Error,
                GuidedState::Idle => self.snap.capture_stage,
            };
            if self.snap.guided_state == GuidedState::ReviewReady
                && prev_guided != GuidedState::ReviewReady
            {
                self.review_ready_since = Some(Instant::now());
                self.snap.review_settle_remaining_ms = DISCARD_SETTLE_DURATION.as_millis() as u64;
            } else if self.snap.guided_state != GuidedState::ReviewReady {
                self.review_ready_since = None;
                self.snap.review_settle_remaining_ms = 0;
            }
            if status.state == RecorderState::Error {
                self.snap.pending_next_episode = false;
            }
            if status.state == RecorderState::Uploaded && !was_uploaded {
                self.snap.completed_episodes =
                    self.snap.completed_episodes.saturating_add(1);
                if let Some(path) = &status.record_id {
                    let root = PathBuf::from(path);
                    let ep_idx = self.snap.completed_episodes.saturating_sub(1) as u64;
                    self.snap.last_saved_dataset_root = Some(root.clone());
                    self.snap.last_saved_local_episode =
                        Some((root, ep_idx, self.snap.profile_id.clone()));
                }
                if let Some(task) = &mut self.snap.task {
                    task.completed_episodes = self.snap.completed_episodes;
                }
                self.snap.status = format!(
                    "Episode saved (total={}) -> {}",
                    self.snap.completed_episodes,
                    status.record_id.as_deref().unwrap_or("")
                );
                self.push_trace(format!(
                    "episode saved total={} root={}",
                    self.snap.completed_episodes,
                    status.record_id.as_deref().unwrap_or("")
                ));
                uploaded_completed = true;
                if self.snap.pending_next_episode {
                    self.snap.pending_next_episode = false;
                    auto_next = true;
                }
            }
            self.snap.recorder_status = Some(status);
            self.dirty = true;
        }
        if uploaded_completed && self.snap.arp_state != ArpState::Estopped {
            let saved_msg = self.snap.status.clone();
            if self.snap.vr_pose.calibrated {
                let _ = self.home_robot();
            }
            self.snap.capture_stage = CaptureStage::ReadyToStart;
            self.refresh_start_gate_authority();
            self.snap.status = format!("{saved_msg} · homed -> ReadyToStart");
            if auto_next && !self.is_start_gate_active() {
                let _ = self.handle_gesture(SimVrGesture::StartEpisode);
            }
        }
        if self.snap.guided_state == GuidedState::ReviewReady {
            if let Some(since) = self.review_ready_since {
                let rem = DISCARD_SETTLE_DURATION
                    .saturating_sub(since.elapsed())
                    .as_millis() as u64;
                if rem != self.snap.review_settle_remaining_ms {
                    self.snap.review_settle_remaining_ms = rem;
                    self.dirty = true;
                }
            }
        }
        // Process authoritative robot.state safety telemetry BEFORE stepping active sequences
        // so an incoming remote E-STOP always halts the sequence before dispatching another step.
        let robot_state_updates = if let Some((_, inbox)) = &self.robot_state_sub {
            inbox.lock().unwrap_or_else(|e| e.into_inner()).drain_all()
        } else {
            Vec::new()
        };
        self.apply_robot_state_updates(robot_state_updates);

        self.step_active_sequence();

        if let Some(sub) = &self.joint_state_sub {
            while let Ok(Some(sample)) = sub.try_recv() {
                if let Ok(msg) =
                    serde_json::from_slice::<JointTelemetry>(&sample.payload().to_bytes())
                {
                    self.snap.latest_joint_names = msg.joint_names;
                    self.snap.latest_joint_positions = msg.positions;
                    self.dirty = true;
                }
            }
        }

        if let Some(dsim) = &mut self.dsim {
            let mut staged_tick_ns: Option<u64> = None;
            let mut staged_has_state = false;
            for _ in 0..24 {
                match dsim.try_read_next_frame(Duration::from_millis(5)) {
                    Ok(Some(frame)) => {
                        if frame.tag == TAG_TIME {
                            if let Some(t_ns) = dsim.latest_time_ns() {
                                if t_ns > 0 {
                                    let next_ns = t_ns as u64;
                                    if let Ok(mut feed) = self.live_feed.lock() {
                                        if let Some(prev_ns) = staged_tick_ns {
                                            if prev_ns != next_ns && staged_has_state {
                                                feed.push_tick_snapshot(prev_ns);
                                            }
                                        }
                                        feed.sim_time_ns = next_ns;
                                    }
                                    if staged_tick_ns != Some(next_ns) {
                                        staged_tick_ns = Some(next_ns);
                                        staged_has_state = false;
                                    }
                                }
                            }
                        } else if frame.tag == TAG_JOINT_STATE {
                            if let Some(js) = dsim.latest_joint_state() {
                                let pos_f64: Vec<f64> =
                                    js.position.iter().map(|&v| v as f64).collect();
                                self.snap.latest_joint_positions = pos_f64.clone();
                                if !pos_f64.is_empty()
                                    && pos_f64.iter().all(|v| v.is_finite())
                                    && (self.needs_measured_joint_seed || self.last_published_joint.is_none())
                                {
                                    self.last_published_joint = Some(pos_f64.clone());
                                    self.needs_measured_joint_seed = false;
                                }
                                if let Ok(mut feed) = self.live_feed.lock() {
                                    feed.measured_joint_names = js.names.clone();
                                    feed.measured_joint_positions = pos_f64;
                                }
                                staged_has_state = true;
                                self.dirty = true;
                            }
                        } else if frame.tag == TAG_IMAGE {
                            if let Some((meta, blob)) = dsim.latest_image() {
                                let expected = (meta.width as usize)
                                    .checked_mul(meta.height as usize)
                                    .and_then(|px| px.checked_mul(3));
                                if meta.encoding == "rgb8"
                                    && meta.width > 0
                                    && meta.height > 0
                                    && meta.width <= u16::MAX as u32
                                    && meta.height <= u16::MAX as u32
                                    && expected == Some(blob.len())
                                {
                                    self.dsim_preview_seq += 1;
                                    let preview = Arc::new(NexusPreview {
                                        sequence: self.dsim_preview_seq,
                                        width: meta.width as u16,
                                        height: meta.height as u16,
                                        rgb: blob.to_vec(),
                                    });
                                    let cam_name = meta.frame_id.trim();
                                    if !cam_name.is_empty() {
                                        self.snap
                                            .dsim_cameras
                                            .insert(cam_name.to_string(), Arc::clone(&preview));
                                        if let Ok(mut feed) = self.live_feed.lock() {
                                            feed.cameras
                                                .insert(cam_name.to_string(), Arc::clone(&preview));
                                        }
                                    }
                                    if !is_onboard_sensor_camera(cam_name)
                                        && (cam_name.is_empty()
                                            || cam_name == "overview"
                                            || cam_name == "studio_workstation"
                                            || cam_name == "studio_overview"
                                            || self.snap.dsim_preview.is_none())
                                    {
                                        self.snap.dsim_preview = Some(preview);
                                    }
                                    self.dirty = true;
                                }
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        self.snap.dsim_connected = false;
                        self.snap.dsim_preview = None;
                        self.snap.dsim_cameras.clear();
                        self.snap.dsim_default_orbit = None;
                        self.snap.dsim_active_orbit = None;
                        self.snap.dsim_orbit_supported = false;
                        if let Ok(mut feed) = self.live_feed.lock() {
                            feed.dsim_publish_hz = None;
                            feed.sim_time_ns = 0;
                            feed.pending_ticks.clear();
                        }
                        staged_tick_ns = None;
                        staged_has_state = false;
                        self.snap.dsim_phase = "error".into();
                        self.set_error(UnifiedOrchError::TransportUnreachable(e.to_string()));
                        self.dsim = None;
                        self.dsim_control_host_port = None;
                        break;
                    }
                }
            }
            if let Some(final_ns) = staged_tick_ns {
                if staged_has_state {
                    if let Ok(mut feed) = self.live_feed.lock() {
                        feed.push_tick_snapshot(final_ns);
                    }
                }
            }
            if let Some(dsim) = &mut self.dsim {
                if self.last_dsim_poll.elapsed() >= Duration::from_millis(250) {
                    self.last_dsim_poll = Instant::now();
                    if let Ok(ctrl) = dsim.get_status() {
                        self.snap.dsim_phase = ctrl.phase;
                        self.snap.dsim_frames = ctrl.recorded_frames;
                        self.snap.dsim_sim_tick = ctrl.sim_tick;
                        self.snap.dsim_control_epoch = ctrl.control_epoch;
                        if ctrl.task_success == Some(true) {
                            self.snap.sim_workspace.task_success = true;
                        }
                        self.dirty = true;
                    }
                }
            }
        }
    }
}

impl UnifiedOrchSnapshot {
    pub fn arp_state_label(&self) -> &'static str {
        match self.arp_state {
            ArpState::Disconnected => "Disconnected",
            ArpState::Connected => "Connected",
            ArpState::LeaseHeld => "LeaseHeld",
            ArpState::TeleopEnabled => "TeleopEnabled",
            ArpState::ReleasePending => "ReleasePending",
            ArpState::Estopped => "Estopped",
        }
    }
}

fn is_onboard_sensor_camera(name: &str) -> bool {
    matches!(
        name,
        "head"
            | "head_rgb"
            | "head_camera"
            | "left_wrist"
            | "left_wrist_rgb"
            | "wrist_left"
            | "right_wrist"
            | "right_wrist_rgb"
            | "wrist_right"
    )
}

fn run_worker(
    cmd_rx: Receiver<WorkerMsg>,
    snap_tx: Sender<UnifiedOrchSnapshot>,
    cmd_tx: Sender<WorkerMsg>,
    shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
    shared_backend_estop_epoch: Arc<AtomicU64>,
    estop_pending: Arc<AtomicBool>,
    pending_orbit: Arc<Mutex<Option<PendingDsimOrbit>>>,
    orbit_notified: Arc<AtomicBool>,
    #[cfg(test)] pico4_test_cert_dir: Option<PathBuf>,
    #[cfg(test)] robot_state_rx_count: Arc<AtomicU64>,
    #[cfg(test)] noop_external_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
) {
    let mut state = WorkerState::new(
        cmd_tx,
        shared_snap,
        shared_backend_estop_epoch,
        Arc::clone(&estop_pending),
    );
    #[cfg(test)]
    {
        state.robot_state_rx_count = robot_state_rx_count;
        state.noop_external_hook = noop_external_hook;
    }
    #[cfg(test)]
    if let Some(dir) = pico4_test_cert_dir {
        state.pico4_test_cert_dir = Some(dir);
        state.pico4_test_loopback_ephemeral = true;
    }
    state.publish_shared_snap();
    let _ = snap_tx.send(state.snap.clone());
    loop {
        let mut batch = Vec::new();
        match cmd_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(msg) => {
                batch.push(msg);
                while let Ok(next) = cmd_rx.try_recv() {
                    batch.push(next);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                state.disconnect_all();
                state.publish_shared_snap();
                break;
            }
        }
        enum QueuedNormalOp {
            Intent(UnifiedOrchIntent),
            TrackedRearm(TrackedRearmMode),
        }
        let mut shutdown = false;
        let mut estop_intents = Vec::new();
        let mut normal_intents = Vec::new();
        let mut dsim_ready_events = Vec::new();
        let mut pin_updates = Vec::new();
        for msg in batch {
            match msg {
                WorkerMsg::Shutdown => {
                    shutdown = true;
                }
                WorkerMsg::OrbitPending => {}
                WorkerMsg::ManagedDsimReady {
                    gen,
                    output_root,
                    task_title,
                    result,
                } => {
                    dsim_ready_events.push((gen, output_root, task_title, result));
                }
                WorkerMsg::Pico4PinUpdated(pin_fmt) => {
                    pin_updates.push(pin_fmt);
                }
                WorkerMsg::Intent {
                    intent,
                    source,
                    reply,
                } => {
                    let is_estop = matches!(
                        intent,
                        UnifiedOrchIntent::TriggerEstop
                            | UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::BothPalmsStop)
                    );
                    if is_estop {
                        estop_intents.push((intent, source, reply));
                    } else {
                        normal_intents.push((QueuedNormalOp::Intent(intent), source, reply));
                    }
                }
                WorkerMsg::TrackedRearm {
                    mode,
                    source,
                    reply,
                } => {
                    normal_intents.push((QueuedNormalOp::TrackedRearm(mode), source, Some(reply)));
                }
            }
        }
        if shutdown {
            state.stop_managed_sim_environment();
            state.publish_shared_snap();
            let _ = snap_tx.send(state.snap.clone());
            break;
        }
        if let Some(pin_fmt) = pin_updates.pop() {
            state.snap.pico4_pairing_pin = pin_fmt;
            state.dirty = true;
            state.publish_shared_snap();
        }
        // Always prioritize safety stops ahead of queued non-safety intents, delayed sim starts & camera orbit updates.
        let estop_ran_this_batch = !estop_intents.is_empty();
        for (intent, source, reply) in estop_intents {
            state.snap.last_action_source = Some(source.to_string());
            state.dirty = true;
            estop_pending.store(false, Ordering::SeqCst);
            let res = state.handle_intent(intent);
            state.publish_shared_snap();
            if let Some(reply_tx) = reply {
                let _ = reply_tx.send(res.map(|()| state.snap.clone()));
            }
        }
        for (gen, output_root, task_title, result) in dsim_ready_events {
            state.handle_managed_dsim_ready(gen, output_root, task_title, result);
            state.publish_shared_snap();
        }
        for (op, source, reply) in normal_intents {
            state.snap.last_action_source = Some(source.to_string());
            state.dirty = true;
            let blocked_by_estop = matches!(
                op,
                QueuedNormalOp::TrackedRearm(_)
                    | QueuedNormalOp::Intent(
                        UnifiedOrchIntent::SimVrUpdatePose(_)
                            | UnifiedOrchIntent::RunSkillSequence { .. }
                            | UnifiedOrchIntent::HomeRobot
                            | UnifiedOrchIntent::SendDsimControl(_)
                            | UnifiedOrchIntent::RearmAndReset
                            | UnifiedOrchIntent::RearmWithHostEpoch { .. }
                            | UnifiedOrchIntent::ConnectExternal { .. }
                            | UnifiedOrchIntent::StartSimLoopback { .. }
                    )
            );
            let is_rearm = matches!(
                op,
                QueuedNormalOp::TrackedRearm(_)
                    | QueuedNormalOp::Intent(
                        UnifiedOrchIntent::RearmAndReset
                            | UnifiedOrchIntent::RearmWithHostEpoch { .. }
                    )
            );
            let res = if blocked_by_estop
                && (estop_ran_this_batch || estop_pending.load(Ordering::SeqCst))
            {
                let err = state.set_error(UnifiedOrchError::EstopLatched);
                if is_rearm {
                    state.snap.rearm_seq = state.snap.rearm_seq.wrapping_add(1);
                    state.snap.last_rearm_error =
                        Some(format!("[{}] {err}", err.contract().1));
                }
                Err(err)
            } else {
                match op {
                    QueuedNormalOp::Intent(intent) => state.handle_intent(intent),
                    QueuedNormalOp::TrackedRearm(mode) => state.handle_tracked_rearm(mode),
                }
            };
            state.sync_backend_estop_epoch();
            state.publish_shared_snap();
            if let Some(reply_tx) = reply {
                let _ = reply_tx.send(res.map(|()| state.snap.clone()));
            }
        }
        // Clear notification flag before taking latest orbit so a concurrent write never gets lost.
        orbit_notified.store(false, Ordering::SeqCst);
        let latest_orbit = pending_orbit.lock().ok().and_then(|mut slot| slot.take());
        if let Some(orbit) = latest_orbit {
            state.snap.last_action_source = Some(orbit.source.to_string());
            let _ = state.handle_intent(UnifiedOrchIntent::SetDsimOrbit {
                azimuth: orbit.azimuth,
                elevation: orbit.elevation,
                distance: orbit.distance,
                lookat: orbit.lookat,
                reset: orbit.reset,
            });
            state.sync_backend_estop_epoch();
            state.publish_shared_snap();
        }
        state.tick();
        state.sync_backend_estop_epoch();
        if state.dirty {
            state.dirty = false;
            state.publish_shared_snap();
            if snap_tx.send(state.snap.clone()).is_err() {
                break;
            }
        }
    }
}

fn is_studio_dsim_backend(backend_id: &str) -> bool {
    matches!(
        backend_id.trim(),
        "mujoco-g1-studio" | "mujoco-g1-fallback" | "nexus-g1-studio" | "mock-hybrid-dsim"
    )
}

fn select_teleop_mode(arp: &ArpRemoteBackend<ArpWsClient>, profile_id: &str) -> TeleopMode {
    let raw = arp
        .capabilities()
        .and_then(|c| c.teleop_modes.first().map(String::as_str))
        .or_else(|| {
            profile_control_spec(profile_id)
                .ok()
                .and_then(|s| s.gate_teleop_modes.first().copied())
        })
        .unwrap_or("lowcmd_sim");
    match raw {
        "arm_sdk" => TeleopMode::ArmSdk,
        "lowcmd_sim" => TeleopMode::LowcmdSim,
        other => TeleopMode::Named(other.to_string()),
    }
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn dist_xy(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    (dx * dx + dy * dy).sqrt()
}

fn parse_dsim_endpoint(endpoint: &str) -> Result<(String, u16, u16), UnifiedOrchError> {
    let trimmed = endpoint
        .trim()
        .strip_prefix("http://")
        .unwrap_or(endpoint.trim())
        .trim_end_matches('/');
    let (ctrl_part, explicit_data) = match trimmed.split_once(',') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (trimmed, None),
    };
    let (host, port_str) = ctrl_part
        .rsplit_once(':')
        .ok_or_else(|| UnifiedOrchError::InvalidConfig(format!("Invalid DSIM endpoint: {endpoint}")))?;
    let control_port: u16 = port_str
        .parse()
        .map_err(|_| UnifiedOrchError::InvalidConfig(format!("Invalid DSIM port: {port_str}")))?;
    let data_port = match explicit_data {
        Some(p) => p
            .parse()
            .map_err(|_| UnifiedOrchError::InvalidConfig(format!("Invalid DSIM data port: {p}")))?,
        None => control_port
            .checked_add(1)
            .ok_or_else(|| UnifiedOrchError::InvalidConfig("DSIM data port overflow".into()))?,
    };
    if host.is_empty() || control_port == 0 {
        return Err(UnifiedOrchError::InvalidConfig(format!(
            "Invalid DSIM endpoint: {endpoint}"
        )));
    }
    Ok((host.to_string(), control_port, data_port))
}

fn sanitize_id(raw: &str) -> String {
    let out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if out.is_empty() {
        "task".into()
    } else {
        out.trim_matches('-').to_string().if_empty_default("task")
    }
}

trait IfEmptyDefault {
    fn if_empty_default(self, default: &str) -> String;
}
impl IfEmptyDefault for String {
    fn if_empty_default(self, default: &str) -> String {
        if self.is_empty() {
            default.into()
        } else {
            self
        }
    }
}

fn map_dsim_error(err: ClientError) -> UnifiedOrchError {
    match err {
        ClientError::Control(SimControlError::UnsupportedCapability { action, capability }) => {
            UnifiedOrchError::CapabilityUnsupported(format!(
                "DSIM action '{action}' requires unsupported capability '{capability}'"
            ))
        }
        ClientError::Control(SimControlError::CommandRejected { code, reason, .. })
            if code == "not_supported" =>
        {
            UnifiedOrchError::CapabilityUnsupported(
                reason.unwrap_or_else(|| "not supported by DSIM backend".into()),
            )
        }
        ClientError::Control(SimControlError::CommandRejected { code, .. })
            if code == "E_ESTOP_LATCHED" =>
        {
            UnifiedOrchError::EstopLatched
        }
        ClientError::Control(SimControlError::CommandRejected { code, reason, .. })
            if matches!(
                code.as_str(),
                "invalid_phase" | "stale_command_id" | "bad_request"
            ) =>
        {
            UnifiedOrchError::InvalidState(format!(
                "{code}: {}",
                reason.unwrap_or_default()
            ))
        }
        ClientError::Control(SimControlError::HttpStatus {
            status: 404 | 405 | 501,
            body,
        }) => UnifiedOrchError::CapabilityUnsupported(format!("DSIM HTTP unsupported: {body}")),
        ClientError::Control(SimControlError::HttpStatus {
            status: 400 | 422,
            body,
        }) => UnifiedOrchError::InvalidConfig(format!("DSIM rejected request: {body}")),
        ClientError::Control(SimControlError::CommandRejected {
            action: "camera",
            code,
            reason,
        }) => {
            if code == "not_supported" {
                UnifiedOrchError::CapabilityUnsupported(
                    reason.unwrap_or_else(|| "camera control not supported".into()),
                )
            } else {
                UnifiedOrchError::InvalidConfig(format!(
                    "{code}: {}",
                    reason.unwrap_or_default()
                ))
            }
        }
        ClientError::Control(SimControlError::InvalidArgument(msg)) => {
            UnifiedOrchError::InvalidConfig(msg)
        }
        ClientError::Control(SimControlError::Io(e))
        | ClientError::Dsim(DsimError::Io(e))
            if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) =>
        {
            UnifiedOrchError::Timeout(e.to_string())
        }
        other => UnifiedOrchError::TransportUnreachable(other.to_string()),
    }
}

fn map_arp_error(err: ArpError) -> UnifiedOrchError {
    match err {
        ArpError::Configuration => UnifiedOrchError::InvalidConfig(err.to_string()),
        ArpError::Estopped => UnifiedOrchError::EstopLatched,
        ArpError::StopUnconfirmed => UnifiedOrchError::StopUnconfirmed(err.to_string()),
        ArpError::LeaseRequired | ArpError::LeaseConflict => UnifiedOrchError::LeaseNotHeld,
        ArpError::HeartbeatLost => UnifiedOrchError::Timeout(err.to_string()),
        ArpError::DeadmanTripped => UnifiedOrchError::EstopLatched,
        ArpError::Rejected { ref code, .. }
            if code.contains("UNSUPPORTED")
                || code.contains("INVALID_MODE")
                || code.contains("INVALID_PARAMS") =>
        {
            UnifiedOrchError::CapabilityUnsupported(err.to_string())
        }
        other => UnifiedOrchError::TransportUnreachable(other.to_string()),
    }
}

pub(crate) fn should_attach_dsim_health(
    health: &serde_json::Value,
    requested_profile: &str,
) -> Option<(u16, u16)> {
    if health.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return None;
    }
    let health_profile = health.get("profile_id").and_then(serde_json::Value::as_str)?;
    if health_profile != requested_profile {
        return None;
    }
    let ctrl_port = u16::try_from(health.get("control_port").and_then(serde_json::Value::as_u64)?).ok()?;
    let data_port = health
        .get("data_port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(ctrl_port.saturating_add(1));
    Some((ctrl_port, data_port))
}

fn launch_or_attach_dsim(
    profile_id: &str,
    cancel: &AtomicBool,
) -> Result<ManagedDsimLaunch, (String, String, UnifiedOrchError)> {
    // Attach to an already-healthy external DSIM server ONLY when its profile_id matches.
    let mut base_search_port = 18510u16;
    if let Some(health) = probe_http_health_json(18510, Duration::from_millis(400)) {
        if let Some((ctrl_port, data_port)) = should_attach_dsim_health(&health, profile_id) {
            return Ok(ManagedDsimLaunch {
                child: None,
                ownership: ServiceOwnership::External,
                endpoint: format!("127.0.0.1:{ctrl_port},{data_port}"),
                pid: None,
            });
        }
        // Port 18510 is already serving a different or untagged DSIM instance; start on a fresh pair.
        base_search_port = 18512;
    }
    let root = resolve_studio_root()
        .map_err(|(zh, en)| (zh, en.clone(), UnifiedOrchError::InvalidConfig(en)))?;
    let _ = resolve_allowlisted_script(&root, ManagedServiceKind::DsimMujoco)
        .map_err(|(zh, en)| (zh, en.clone(), UnifiedOrchError::InvalidConfig(en)))?;
    let py = discover_python(&root)
        .map_err(|(zh, en)| (zh, en.clone(), UnifiedOrchError::InvalidConfig(en)))?;
    let probe = probe_service_dependencies(&py, ManagedServiceKind::DsimMujoco);
    if !probe.is_ready() {
        let zh = probe.error_zh.unwrap_or_else(|| "MuJoCo 依赖检查失败".into());
        let en = probe.error_en.unwrap_or_else(|| "MuJoCo dependency probe failed".into());
        return Err((zh, en.clone(), UnifiedOrchError::InvalidConfig(en)));
    }
    let Some((ctrl_port, data_port)) = find_available_port_pair(base_search_port, 4) else {
        let zh = format!("本地仿真端口 {base_search_port}-{} 均被占用，请关闭占用进程后重试。", base_search_port + 7);
        let en = format!("Local DSIM ports {base_search_port}-{} are occupied", base_search_port + 7);
        return Err((zh, en.clone(), UnifiedOrchError::TransportUnreachable(en)));
    };
    let child = spawn_dsim_with_gl_fallback(&root, &py, ctrl_port, data_port, profile_id, cancel)
        .map_err(|(zh, en)| (zh, en.clone(), UnifiedOrchError::TransportUnreachable(en)))?;
    let pid = Some(child.pid());
    Ok(ManagedDsimLaunch {
        child: Some(child),
        ownership: ServiceOwnership::Managed,
        endpoint: format!("127.0.0.1:{ctrl_port},{data_port}"),
        pid,
    })
}

fn now_utc_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u64::MAX as u128) as u64
}

fn is_builtin_sim_action(action_kind: &str) -> bool {
    matches!(
        action_kind,
        "home"
            | "reach_cube"
            | "grasp_cube"
            | "place_target"
            | "open_gripper"
            | "dsim_step"
            | "navigation_stub"
    )
}

/// Fail-closed pre-flight safety gate executed before dispatching `RunSkillSequence`.
pub fn validate_assembly_preflight(
    orch: &UnifiedOrchSnapshot,
    closed_loop: &crate::closed_loop::ClosedLoopState,
    s: &dorobot_studio_core::api::robotics::RoboticsSnapshot,
    steps: &[UnifiedSequenceStep],
    target_env: crate::closed_loop::EnvironmentMode,
    target_tier: crate::closed_loop::ComputeTier,
) -> Result<(), String> {
    if steps.is_empty() {
        return Err("Assembly sequence must contain at least one step".into());
    }
    if orch.arp_state == ArpState::Estopped
        || dorobot_studio_core::whole_body::is_host_estop_latched()
    {
        return Err("Blocked by E-STOP: rearm before executing assembly sequence".into());
    }
    if (orch.sim_loopback_active || target_env == crate::closed_loop::EnvironmentMode::Real)
        && !orch.heartbeat_ok
    {
        return Err("Control heartbeat unhealthy: refusing to start assembly sequence".into());
    }
    for (idx, step) in steps.iter().enumerate() {
        if step.simulation_stub || step.action_kind == "navigation_stub" {
            continue;
        }
        if let Some(inst) = s.resources.skill_instances.get(&step.skill_id) {
            if !inst.enabled || !s.resources.skill_is_enabled(&inst.meta.reference) {
                return Err(format!(
                    "Step {} ({}) is disabled",
                    idx + 1,
                    step.skill_id
                ));
            }
            if !s.loaded_skills.contains_key(&step.skill_id) {
                return Err(format!(
                    "Step {} ({}) is not loaded",
                    idx + 1,
                    step.skill_id
                ));
            }
            if target_env == crate::closed_loop::EnvironmentMode::Real {
                if let Some(model_ref) = &inst.model {
                    let model = s
                        .resources
                        .models
                        .get(&model_ref.key())
                        .ok_or_else(|| {
                            format!(
                                "Step {} ({}) references missing model {}",
                                idx + 1,
                                step.skill_id,
                                model_ref.key()
                            )
                        })?;
                    crate::model_metadata::check_model_real_deploy_gate(
                        model,
                        closed_loop,
                        target_tier,
                        &orch.profile_id,
                    )
                    .map_err(|e| format!("Step {} ({}) REAL gate blocked: {e}", idx + 1, step.skill_id))?;
                }
            }
        } else if target_env == crate::closed_loop::EnvironmentMode::Real
            || !is_builtin_sim_action(&step.action_kind)
        {
            return Err(format!(
                "Step {} ({}) is not registered or loaded",
                idx + 1,
                step.skill_id
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1_b_tick_reaps_exited_managed_dsim_and_marks_failed() {
        let (tx, _rx) = mpsc::channel();
        let shared = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
        let shared_backend_epoch = Arc::new(AtomicU64::new(0));
        let estop = Arc::new(AtomicBool::new(false));
        let mut state = WorkerState::new(tx, shared, shared_backend_epoch, estop);
        let cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
        let child = ManagedChild::spawn_test_shell(ManagedServiceKind::DsimMujoco, cmd);
        state.managed_dsim = Some(child);
        state.snap.dsim_connected = true;
        state.snap.dsim_phase = "ready".into();
        state.snap.dsim_service.phase = ManagedServicePhase::Running;
        state.dsim_control_host_port = Some(("127.0.0.1".into(), 18510));

        let deadline = Instant::now() + Duration::from_secs(3);
        while state
            .managed_dsim
            .as_mut()
            .is_some_and(ManagedChild::is_alive)
        {
            assert!(Instant::now() < deadline, "test child did not exit");
            thread::sleep(Duration::from_millis(20));
        }

        state.tick();
        assert!(state.managed_dsim.is_none());
        assert!(!state.snap.dsim_connected);
        assert!(state.dsim_control_host_port.is_none());
        assert_eq!(state.snap.dsim_phase, "error");
        assert_eq!(state.snap.dsim_service.phase, ManagedServicePhase::Failed);
        assert!(state.snap.dsim_service.error_en.is_some());
    }

    #[test]
    fn red_green_issue145_ab_rearm_freshness_gate_unit() {
        use dorobot_studio_core::robot_state::{host_boot_id, GatePhase, RobotReport, Said};

        let t0 = Instant::now();
        let make_msg = |gate_state, stop_id: &str, stop_confirmed: bool, sent: Option<Sent>| {
            RobotStateMsg {
                gate_state,
                phase: GatePhase::None,
                robot_state: Some(if gate_state == GateState::Estopped {
                    "ESTOPPED".into()
                } else {
                    "IDLE".into()
                }),
                arm_mode: Said::Null,
                mode: Default::default(),
                handback: Said::Null,
                robot: Some(RobotReport {
                    stop_confirmed,
                    stop_request: Said::Value(stop_id.into()),
                    sent,
                    ..Default::default()
                }),
            }
        };

        let fence = RearmFence {
            rearmed_at: t0,
            last_sent_before_rearm: Some(Sent {
                boot: Some("remote-boot-1".into()),
                mono_ns: 1_000,
            }),
            last_stop_confirmed_before_rearm: Some(true),
        };

        // Remote-host stale frame (received before rearm) is ignored.
        let pre_rearm = ArrivedRobotState {
            msg: make_msg(
                GateState::Estopped,
                "same-stop",
                true,
                Some(Sent {
                    boot: Some("remote-boot-1".into()),
                    mono_ns: 1_000,
                }),
            ),
            at: t0,
            received: t0,
        };
        assert!(!is_post_rearm_estop_fresh(&fence, &pre_rearm));
        assert!(!is_post_rearm_non_estop_fresh(&fence, &pre_rearm));

        // Remote-host frame arriving after rearm with stale mono_ns and unchanged stop_confirmed is ignored.
        let late_stale = ArrivedRobotState {
            msg: make_msg(
                GateState::Estopped,
                "other-stop",
                true,
                Some(Sent {
                    boot: Some("remote-boot-1".into()),
                    mono_ns: 900,
                }),
            ),
            at: t0 + Duration::from_millis(20),
            received: t0 + Duration::from_millis(20),
        };
        assert!(!is_post_rearm_estop_fresh(&fence, &late_stale));
        assert!(!is_post_rearm_non_estop_fresh(&fence, &late_stale));

        // Remote-host fresh frame with IDENTICAL stop_request id MUST re-latch (fixes Item A).
        let fresh_same_id = ArrivedRobotState {
            msg: make_msg(
                GateState::Estopped,
                "same-stop",
                true,
                Some(Sent {
                    boot: Some("remote-boot-1".into()),
                    mono_ns: 1_100,
                }),
            ),
            at: t0 + Duration::from_millis(20),
            received: t0 + Duration::from_millis(20),
        };
        assert!(is_post_rearm_estop_fresh(&fence, &fresh_same_id));

        // stop_confirmed flip triggers freshness even with same mono_ns.
        let flipped_confirm = ArrivedRobotState {
            msg: make_msg(
                GateState::Estopped,
                "same-stop",
                false,
                Some(Sent {
                    boot: Some("remote-boot-1".into()),
                    mono_ns: 1_000,
                }),
            ),
            at: t0 + Duration::from_millis(10),
            received: t0 + Duration::from_millis(10),
        };
        assert!(is_post_rearm_estop_fresh(&fence, &flipped_confirm));
        assert!(!is_post_rearm_non_estop_fresh(&fence, &flipped_confirm));

        // None -> Some(true) counts as a confirmation flip too.
        let none_fence = RearmFence {
            rearmed_at: t0,
            last_sent_before_rearm: Some(Sent {
                boot: Some("remote-boot-1".into()),
                mono_ns: 1_000,
            }),
            last_stop_confirmed_before_rearm: None,
        };
        let became_confirmed = ArrivedRobotState {
            msg: make_msg(
                GateState::Estopped,
                "same-stop",
                true,
                Some(Sent {
                    boot: Some("remote-boot-1".into()),
                    mono_ns: 1_000,
                }),
            ),
            at: t0 + Duration::from_millis(10),
            received: t0 + Duration::from_millis(10),
        };
        assert!(is_post_rearm_estop_fresh(&none_fence, &became_confirmed));

        // Robot-only ESTOPPED (gate_state=IDLE, robot_state="ESTOPPED") uses the exact same
        // fail-closed freshness policy as gate_state=ESTOPPED on both remote and same-host
        // branches, including when the driver stops reporting (large status_age_ms).
        let mut robot_only_pre = make_msg(
            GateState::Idle,
            "same-stop",
            true,
            Some(Sent {
                boot: Some("remote-boot-1".into()),
                mono_ns: 1_000,
            }),
        );
        robot_only_pre.robot_state = Some("ESTOPPED".into());
        robot_only_pre.robot.as_mut().unwrap().status_age = StatusAge::Ms(500);
        assert!(is_robot_state_estopped(&robot_only_pre));
        assert!(!is_post_rearm_estop_fresh(
            &fence,
            &ArrivedRobotState {
                msg: robot_only_pre,
                at: t0 + Duration::from_millis(10),
                received: t0 + Duration::from_millis(10),
            }
        ));
        let mut robot_only_silent_remote = make_msg(
            GateState::Idle,
            "same-stop",
            true,
            Some(Sent {
                boot: Some("remote-boot-1".into()),
                mono_ns: 1_200,
            }),
        );
        robot_only_silent_remote.robot_state = Some("ESTOPPED".into());
        robot_only_silent_remote.robot.as_mut().unwrap().status_age = StatusAge::Ms(5_000);
        assert!(is_post_rearm_estop_fresh(
            &fence,
            &ArrivedRobotState {
                msg: robot_only_silent_remote,
                at: t0 + Duration::from_millis(20),
                received: t0 + Duration::from_millis(20),
            }
        ));

        // Queue overflow preserves unhandled ESTOPPED frames.
        let mut inbox = RobotStateInbox::default();
        inbox.push(ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "sticky", true, None),
            at: t0,
            received: t0,
        });
        for i in 1..=MAX_ROBOT_STATE_QUEUE {
            inbox.push(ArrivedRobotState {
                msg: make_msg(GateState::Idle, "idle", false, None),
                at: t0 + Duration::from_millis(i as u64),
                received: t0 + Duration::from_millis(i as u64),
            });
        }
        assert!(inbox.queue.iter().any(|s| is_robot_state_estopped(&s.msg)));

        // drain_pre_rearm handles dated same-boot [IDLE(pre), ESTOPPED(pre), IDLE(post)] without
        // false latching, keeps trailing ESTOPPED(post), leaves received > after_rpc untouched,
        // and fails closed on undated or cross-boot ESTOPPED frames inside the RPC window.
        let mut rpc_no_latch = RobotStateInbox::default();
        let b1 = Some(Sent {
            boot: Some("boot-1".into()),
            mono_ns: 100,
        });
        let b2 = Some(Sent {
            boot: Some("boot-1".into()),
            mono_ns: 200,
        });
        let b3 = Some(Sent {
            boot: Some("boot-1".into()),
            mono_ns: 300,
        });
        let b4 = Some(Sent {
            boot: Some("boot-1".into()),
            mono_ns: 400,
        });
        rpc_no_latch.push(ArrivedRobotState {
            msg: make_msg(GateState::Idle, "pre-idle", false, b1.clone()),
            at: t0,
            received: t0 + Duration::from_millis(2),
        });
        rpc_no_latch.push(ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "pre-estop", true, b2.clone()),
            at: t0,
            received: t0 + Duration::from_millis(3),
        });
        rpc_no_latch.push(ArrivedRobotState {
            msg: make_msg(GateState::Idle, "post-idle", false, b3.clone()),
            at: t0,
            received: t0 + Duration::from_millis(4),
        });
        rpc_no_latch.push(ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "after-rpc", true, b4.clone()),
            at: t0,
            received: t0 + Duration::from_millis(12),
        });
        let drain_clean =
            rpc_no_latch.drain_pre_rearm(t0 + Duration::from_millis(1), t0 + Duration::from_millis(10));
        assert_eq!(drain_clean.pre_rearm.len(), 3);
        assert!(drain_clean.post_marker_in_rpc.is_empty());
        assert_eq!(rpc_no_latch.queue.len(), 1);
        assert_eq!(rpc_no_latch.queue[0].received, t0 + Duration::from_millis(12));

        let mut rpc_latch = RobotStateInbox::default();
        rpc_latch.push(ArrivedRobotState {
            msg: make_msg(GateState::Idle, "pre-idle", false, b1),
            at: t0,
            received: t0 + Duration::from_millis(2),
        });
        rpc_latch.push(ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "pre-estop", true, b2),
            at: t0,
            received: t0 + Duration::from_millis(3),
        });
        rpc_latch.push(ArrivedRobotState {
            msg: make_msg(GateState::Idle, "post-idle", false, b3),
            at: t0,
            received: t0 + Duration::from_millis(4),
        });
        rpc_latch.push(ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "post-estop", true, b4),
            at: t0,
            received: t0 + Duration::from_millis(5),
        });
        let drain_post =
            rpc_latch.drain_pre_rearm(t0 + Duration::from_millis(1), t0 + Duration::from_millis(10));
        assert_eq!(drain_post.pre_rearm.len(), 3);
        assert_eq!(drain_post.post_marker_in_rpc.len(), 1);
        assert!(is_robot_state_estopped(&drain_post.post_marker_in_rpc[0].msg));

        // Non-RNC/1 undated streams (no `sent` marker) drain in-RPC frames so `_rearm` can complete,
        // while any post-RPC undated ESTOPPED stays queued and fails `is_post_rearm_estop_fresh` -> true.
        // Cross-boot [IDLE(B1), ESTOPPED(B1), IDLE(B2)] keeps ESTOPPED fail-closed.
        let mut rpc_undated = RobotStateInbox::default();
        rpc_undated.push(ArrivedRobotState {
            msg: make_msg(GateState::Idle, "post-idle", false, None),
            at: t0,
            received: t0 + Duration::from_millis(2),
        });
        rpc_undated.push(ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "post-estop", true, None),
            at: t0,
            received: t0 + Duration::from_millis(3),
        });
        rpc_undated.push(ArrivedRobotState {
            msg: make_msg(GateState::Idle, "delayed-pre", false, None),
            at: t0,
            received: t0 + Duration::from_millis(4),
        });
        let d_undated =
            rpc_undated.drain_pre_rearm(t0 + Duration::from_millis(1), t0 + Duration::from_millis(10));
        assert_eq!(d_undated.pre_rearm.len(), 3);
        assert!(d_undated.post_marker_in_rpc.is_empty());

        let mut rpc_solo_undated = RobotStateInbox::default();
        rpc_solo_undated.push(ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "solo-in-rpc", true, None),
            at: t0,
            received: t0 + Duration::from_millis(2),
        });
        let post_rpc_undated = ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "post-rpc-estop", true, None),
            at: t0,
            received: t0 + Duration::from_millis(12),
        };
        rpc_solo_undated.push(post_rpc_undated);
        let d_solo = rpc_solo_undated
            .drain_pre_rearm(t0 + Duration::from_millis(1), t0 + Duration::from_millis(10));
        assert_eq!(d_solo.pre_rearm.len(), 1);
        assert!(d_solo.post_marker_in_rpc.is_empty());
        let queued = rpc_solo_undated.drain_all();
        assert_eq!(queued.len(), 1);
        let post_rpc_fence = RearmFence {
            rearmed_at: t0 + Duration::from_millis(10),
            last_sent_before_rearm: None,
            last_stop_confirmed_before_rearm: Some(true),
        };
        assert!(is_post_rearm_estop_fresh(&post_rpc_fence, &queued[0]));

        let mut rpc_xboot = RobotStateInbox::default();
        rpc_xboot.push(ArrivedRobotState {
            msg: make_msg(
                GateState::Idle,
                "b1-idle",
                false,
                Some(Sent {
                    boot: Some("B1".into()),
                    mono_ns: 100,
                }),
            ),
            at: t0,
            received: t0 + Duration::from_millis(2),
        });
        rpc_xboot.push(ArrivedRobotState {
            msg: make_msg(
                GateState::Estopped,
                "b1-estop",
                true,
                Some(Sent {
                    boot: Some("B1".into()),
                    mono_ns: 200,
                }),
            ),
            at: t0,
            received: t0 + Duration::from_millis(3),
        });
        rpc_xboot.push(ArrivedRobotState {
            msg: make_msg(
                GateState::Idle,
                "b2-idle",
                false,
                Some(Sent {
                    boot: Some("B2".into()),
                    mono_ns: 50,
                }),
            ),
            at: t0,
            received: t0 + Duration::from_millis(4),
        });
        let d_xboot =
            rpc_xboot.drain_pre_rearm(t0 + Duration::from_millis(1), t0 + Duration::from_millis(10));
        assert_eq!(d_xboot.post_marker_in_rpc.len(), 1);
        assert!(is_robot_state_estopped(&d_xboot.post_marker_in_rpc[0].msg));

        // Undated frame checks received > rearmed_at (or stop_confirmed flip for E-STOP).
        let undated_pre = ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "same-stop", true, None),
            at: t0,
            received: t0,
        };
        let undated_post = ArrivedRobotState {
            msg: make_msg(GateState::Estopped, "same-stop", true, None),
            at: t0 + Duration::from_millis(5),
            received: t0 + Duration::from_millis(5),
        };
        assert!(!is_post_rearm_estop_fresh(&fence, &undated_pre));
        assert!(is_post_rearm_estop_fresh(&fence, &undated_post));
        assert!(!is_post_rearm_non_estop_fresh(&fence, &undated_pre));
        assert!(is_post_rearm_non_estop_fresh(&fence, &undated_post));

        // Same-host boot (Linux): uses exact creation timestamp `at > rearmed_at` consistently for
        // gate E-STOP, robot-only silent-driver E-STOP, and drain_pre_rearm marker filtering.
        if let Some(here) = host_boot_id() {
            let local_sent = Some(Sent {
                boot: Some(here.to_string()),
                mono_ns: monotonic_ns().unwrap_or(0),
            });
            let local_pre = ArrivedRobotState {
                msg: make_msg(GateState::Estopped, "same-stop", true, local_sent.clone()),
                at: t0,
                received: t0 + Duration::from_millis(50),
            };
            let local_post = ArrivedRobotState {
                msg: make_msg(GateState::Estopped, "same-stop", true, local_sent.clone()),
                at: t0 + Duration::from_millis(1),
                received: t0 + Duration::from_millis(50),
            };
            assert!(!is_post_rearm_estop_fresh(&fence, &local_pre));
            assert!(is_post_rearm_estop_fresh(&fence, &local_post));
            assert!(!is_post_rearm_non_estop_fresh(&fence, &local_pre));
            assert!(is_post_rearm_non_estop_fresh(&fence, &local_post));

            let mut local_ro_silent_post = make_msg(GateState::Idle, "same-stop", true, local_sent.clone());
            local_ro_silent_post.robot_state = Some("ESTOPPED".into());
            local_ro_silent_post.robot.as_mut().unwrap().status_age = StatusAge::Ms(5_000);
            assert!(is_post_rearm_estop_fresh(
                &fence,
                &ArrivedRobotState {
                    msg: local_ro_silent_post,
                    at: t0 + Duration::from_millis(1),
                    received: t0 + Duration::from_millis(50),
                }
            ));

            let mut local_ro_pre = make_msg(GateState::Idle, "same-stop", true, local_sent.clone());
            local_ro_pre.robot_state = Some("ESTOPPED".into());
            local_ro_pre.robot.as_mut().unwrap().status_age = StatusAge::Ms(5);
            assert!(!is_post_rearm_estop_fresh(
                &fence,
                &ArrivedRobotState {
                    msg: local_ro_pre,
                    at: t0,
                    received: t0 + Duration::from_millis(50),
                }
            ));

            let mut local_rpc = RobotStateInbox::default();
            local_rpc.push(ArrivedRobotState {
                msg: make_msg(GateState::Idle, "pre-local-idle", false, local_sent.clone()),
                at: t0,
                received: t0 + Duration::from_millis(2),
            });
            local_rpc.push(ArrivedRobotState {
                msg: make_msg(GateState::Estopped, "pre-local-estop", true, local_sent),
                at: t0,
                received: t0 + Duration::from_millis(3),
            });
            let d = local_rpc.drain_pre_rearm(t0 + Duration::from_millis(1), t0 + Duration::from_millis(10));
            assert_eq!(d.pre_rearm.len(), 2);
            assert!(d.post_marker_in_rpc.is_empty());
            assert!(d.post_marker_same_host_at.is_none());
        }
    }

    #[test]
    fn red_green_pr159_estop_pending_blocks_rearm_before_sending_dsim_rpc() {
        use std::io::{Read, Write};
        let _estop_guard = crate::HostEstopTestGuard::acquire();
        dorobot_studio_core::whole_body::clear_host_estop();
        let expected_host_epoch = dorobot_studio_core::whole_body::host_estop_epoch();

        let ctrl_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ctrl_port = ctrl_listener.local_addr().unwrap().port();
        let data_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let data_port = data_listener.local_addr().unwrap().port();
        ctrl_listener.set_nonblocking(true).unwrap();
        data_listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let stop_d = Arc::clone(&stop);
        let post_actions = Arc::new(Mutex::new(Vec::<String>::new()));
        let post_actions_c = Arc::clone(&post_actions);
        let srv = std::thread::spawn(move || {
            while !stop_c.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = ctrl_listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let body = if first.starts_with("GET /capabilities ") {
                    serde_json::json!({
                        "protocol_version": 1,
                        "backend_id": "mock-dsim-pending",
                        "robot_id": "unitree_g1_23dof_dex1",
                        "joint_names": [],
                        "cameras": [],
                        "transports": ["tcp-framed"],
                        "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": true, "estop": true},
                        "data_port": data_port
                    })
                    .to_string()
                } else if first.starts_with("POST ") {
                    let json_part = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                    let action = serde_json::from_str::<serde_json::Value>(json_part)
                        .ok()
                        .and_then(|v| v.get("action").and_then(|a| a.as_str()).map(str::to_string))
                        .unwrap_or_default();
                    post_actions_c.lock().unwrap_or_else(|e| e.into_inner()).push(action);
                    serde_json::json!({
                        "ok": true,
                        "code": "OK",
                        "snapshot": {
                            "version": 1,
                            "phase": "ready",
                            "message": "ok",
                            "ack": 1,
                            "control_epoch": 2,
                            "reset_id": 1,
                            "sim_tick": 0,
                            "paused": false,
                            "estop_latched": false,
                            "recorded_frames": 0,
                            "saved_episodes": 0,
                            "task_success": false
                        }
                    })
                    .to_string()
                } else {
                    serde_json::json!({
                        "version": 1,
                        "phase": "estopped",
                        "message": "estopped",
                        "ack": 0,
                        "control_epoch": 1,
                        "reset_id": 0,
                        "sim_tick": 0,
                        "paused": false,
                        "estop_latched": true,
                        "recorded_frames": 0,
                        "saved_episodes": 0,
                        "task_success": false
                    })
                    .to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        let data_srv = std::thread::spawn(move || {
            let mut kept = Vec::new();
            while !stop_d.load(Ordering::Acquire) {
                match data_listener.accept() {
                    Ok((s, _)) => kept.push(s),
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });

        let (tx, _rx) = mpsc::channel();
        let shared = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
        let shared_backend_epoch = Arc::new(AtomicU64::new(0));
        let estop_pending = Arc::new(AtomicBool::new(false));
        let mut state = WorkerState::new(
            tx,
            shared,
            shared_backend_epoch,
            Arc::clone(&estop_pending),
        );
        state.dsim = Some(
            StudioSimClient::connect("127.0.0.1", data_port, ctrl_port, Duration::from_secs(2))
                .expect("connect mock dsim"),
        );
        state.snap.dsim_connected = true;
        state.snap.dsim_phase = "estopped".into();
        state.snap.stop_confirmed = true;
        state.sync_backend_estop_epoch();
        let expected_backend_epoch = state.backend_estop_epoch;

        // Simulate a new E-STOP arriving after outer `blocked_by_estop` check and before RPC.
        estop_pending.store(true, Ordering::SeqCst);
        let r1 = state.handle_tracked_rearm(TrackedRearmMode::BackendOnlyIfEstopped {
            expected_host_epoch,
            expected_backend_epoch,
        });
        assert!(
            matches!(r1, Err(UnifiedOrchError::EstopLatched)),
            "BackendOnlyIfEstopped must reject when estop_pending=true: {r1:?}"
        );
        let r2 = state.handle_rearm_intent(None);
        assert!(
            matches!(r2, Err(UnifiedOrchError::EstopLatched)),
            "handle_rearm_intent(None) must reject when estop_pending=true: {r2:?}"
        );

        stop.store(true, Ordering::Release);
        let _ = srv.join();
        let _ = data_srv.join();
        assert!(
            post_actions.lock().unwrap().is_empty(),
            "DSIM rearm/reset RPC must NOT be sent when estop_pending=true: {:?}",
            *post_actions.lock().unwrap()
        );
    }
}
