//! Panel-independent state machine for real-hardware G1 teleop capture.
//!
//! Preserves all safety invariants from `plugins/orchestration/src/screen.rs`:
//! - P0-C rendered `RecoverHint` confirmation gate & `ruling F-a` (`fsm_left_allowlist`) lockout
//! - 3s `G1 arm SDK` pending Enable auto-withdraw (3 × 1s retries)
//! - Reset countdown gate before `Enable G1 arm SDK`
//! - Damping `Release Control` notice + independent persistent `release_stop_line`
//! - 5s two-step `Return arm` hand-back confirmation
//! - 3-layer VR gesture freshness gate (`1s` arrival / `2s` status / `2s` discard age + `5s` refusal)
//! - `KeptTake` / `LostTake` / `Abandon Wait` / `Retry Upload` recovery
//! - 4-way Cloud record reconciliation & reviewer URL generation

use super::{
    connection::{
        background, poll as poll_rx, valid_key_id, ArrivedGesture, ControlAction, ControlLink,
        GateEvent, KeptTake, RecorderLink,
    },
    live_preview::LiveThumbnails,
    live_view::{start_live_view, LiveViewConfig, LiveViewHandle, LiveViewStatus},
    safety::{driver_silent, recoverable, safety, teleop_stopped, Facts, RobotMemory, Safety},
    ROBOT_STATE_FRESH,
};
use crate::{
    arp_backend::{new_stop_id, ArpState, ArpWsClient, RobotCapabilities, TeleopMode},
    collection_task_client::{
        build_reviewer_url, CloudRecord, CloudRecordList, CloudTaskClient, CollectionTask,
        RecordFilters,
    },
    guided_session::{
        GuidedCollectionSession, GuidedState, RecorderState, RecorderStatus, TrackingStatus,
    },
    i18n::Language,
    robot_state::{EnableRefused, GateState, RobotStateMsg},
};
use std::{
    collections::VecDeque,
    fmt,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const RECORDER_ACK_TIMEOUT: Duration = Duration::from_secs(5);
pub const GESTURE_MAX_AGE: Duration = Duration::from_secs(1);
pub const GATE_STATE_SETTLE: Duration = Duration::from_secs(1);
pub const ENABLE_GRANT_TIMEOUT: Duration = Duration::from_secs(3);
pub const ENABLE_WITHDRAW_RETRY: Duration = Duration::from_secs(1);
pub const ENABLE_WITHDRAW_TRIES: u32 = 3;
pub const HANDBACK_CONFIRM_WINDOW: Duration = Duration::from_secs(5);
pub const DISCARD_MAX_AGE_NS: u64 = 2_000_000_000;
pub const RECORDER_STATUS_FRESH: Duration = Duration::from_secs(2);
pub const GESTURE_REFUSAL_SHOWN: Duration = Duration::from_secs(5);

#[derive(Clone, Default, PartialEq, Eq)]
pub struct RealEndpointConfig {
    pub arp_ws_url: String,
    pub arp_token: String,
    pub zenoh_endpoint: String,
    pub robot_id: String,
    pub device_id: String,
}

impl fmt::Debug for RealEndpointConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RealEndpointConfig")
            .field("arp_ws_url", &self.arp_ws_url)
            .field("arp_token", &"[REDACTED]")
            .field("zenoh_endpoint", &self.zenoh_endpoint)
            .field("robot_id", &self.robot_id)
            .field("device_id", &self.device_id)
            .finish()
    }
}

impl RealEndpointConfig {
    pub fn validate(&self) -> Result<(), String> {
        let ws = url::Url::parse(self.arp_ws_url.trim())
            .map_err(|_| "Enter a valid ws:// or wss:// ARP WebSocket URL".to_string())?;
        if !matches!(ws.scheme(), "ws" | "wss")
            || !ws.has_host()
            || !ws.username().is_empty()
            || ws.password().is_some()
        {
            return Err("ARP URL must be ws:// or wss:// without embedded credentials".into());
        }
        let tok = self.arp_token.trim();
        if tok.is_empty() || tok.len() > 8192 || !tok.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Enter a valid ARP Bearer token (ASCII graphic, <= 8192 chars)".into());
        }
        let zenoh = self.zenoh_endpoint.trim();
        if !zenoh.starts_with("tcp/") || zenoh.len() <= 4 {
            return Err("Zenoh endpoint must be an explicit tcp/host:port address".into());
        }
        if !valid_key_id(self.robot_id.trim()) {
            return Err("Invalid robot_id (letters, digits, '.', '-', '_')".into());
        }
        if !valid_key_id(self.device_id.trim()) {
            return Err("Invalid device_id (letters, digits, '.', '-', '_')".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GestureDecision {
    Start,
    Stop,
    Discard,
    Upload,
}

pub struct RealCaptureController {
    pub control: Option<ControlLink>,
    pub recorder: Option<RecorderLink>,
    pub live_view: Option<Box<dyn LiveViewHandle>>,
    pub thumbs: LiveThumbnails,
    pub memory: RobotMemory,
    pub arp: ArpState,
    pub capabilities: Option<RobotCapabilities>,
    pub robot: Option<(RobotStateMsg, Instant)>,
    pub robot_connected_at: Option<Instant>,
    pub estopped: bool,
    pub control_busy: bool,
    pub pending_enable: Option<(String, Instant)>,
    pub enable_withdraw: (u32, Option<Instant>),
    pub enable_refusals: VecDeque<EnableRefused>,
    pub reset_ready_at: Option<Instant>,
    pub handback_confirm_until: Option<Instant>,
    pub release_in_flight: bool,
    pub release_stop_line: String,
    pub control_status: String,
    pub session: Option<GuidedCollectionSession>,
    pub active_task: Option<CollectionTask>,
    pub kept_take: Option<KeptTake>,
    pub lost_take_episode_id: Option<String>,
    pub last_recorder_status: Option<(RecorderStatus, Instant)>,
    pub last_tracking: Option<(TrackingStatus, Instant)>,
    pub gesture_refusal: Option<(String, Instant)>,
    pub cloud_url: String,
    cloud_token: String,
    pub reconciled_records: Vec<CloudRecord>,
    pub reconcile_status: String,
    pub last_error: Option<String>,
    pub robot_id: String,
    pub device_id: String,
    pending_recorder_cmd: Option<(String, Instant, Receiver<Result<(), String>>)>,
    reconcile_in_flight: Option<Receiver<Result<CloudRecordList, String>>>,
    confirming_stop: bool,
}

impl Default for RealCaptureController {
    fn default() -> Self {
        Self {
            control: None,
            recorder: None,
            live_view: None,
            thumbs: LiveThumbnails::default(),
            memory: RobotMemory::default(),
            arp: ArpState::Disconnected,
            capabilities: None,
            robot: None,
            robot_connected_at: None,
            estopped: false,
            control_busy: false,
            pending_enable: None,
            enable_withdraw: (0, None),
            enable_refusals: VecDeque::new(),
            reset_ready_at: None,
            handback_confirm_until: None,
            release_in_flight: false,
            release_stop_line: String::new(),
            control_status: String::new(),
            session: None,
            active_task: None,
            kept_take: None,
            lost_take_episode_id: None,
            last_recorder_status: None,
            last_tracking: None,
            gesture_refusal: None,
            cloud_url: String::new(),
            cloud_token: String::new(),
            reconciled_records: Vec::new(),
            reconcile_status: String::new(),
            last_error: None,
            robot_id: String::new(),
            device_id: String::new(),
            pending_recorder_cmd: None,
            reconcile_in_flight: None,
            confirming_stop: false,
        }
    }
}

impl fmt::Debug for RealCaptureController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RealCaptureController")
            .field("arp", &self.arp)
            .field("estopped", &self.estopped)
            .field("robot_id", &self.robot_id)
            .field("device_id", &self.device_id)
            .field("cloud_url", &self.cloud_url)
            .field("cloud_token", &"[REDACTED]")
            .finish()
    }
}

impl RealCaptureController {
    pub fn inject_task(
        &mut self,
        task: CollectionTask,
        cloud_url: Option<String>,
        cloud_token: Option<String>,
    ) {
        self.thumbs.set_cameras(&task.camera_names);
        if self.device_id.is_empty() {
            if let Some(d) = task.device_id.as_deref() {
                self.device_id = d.to_string();
            }
        }
        self.session = Some(GuidedCollectionSession::new(
            task.task_id.clone(),
            task.dataset_id.clone(),
            task.atomic_steps.clone(),
        ));
        self.active_task = Some(task);
        if let Some(u) = cloud_url {
            self.cloud_url = u.trim_end_matches('/').to_string();
        }
        if let Some(t) = cloud_token {
            self.cloud_token = t.trim().to_string();
        }
    }

    pub fn has_unfinished_episode(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            matches!(
                s.state(),
                GuidedState::Recording | GuidedState::Stopping | GuidedState::ReviewReady | GuidedState::Uploading
            )
        }) || self.kept_take.is_some()
            || self.lost_take_episode_id.is_some()
    }

    pub fn is_busy_for_mode_switch(&self) -> bool {
        matches!(
            self.arp,
            ArpState::LeaseHeld | ArpState::TeleopEnabled | ArpState::ReleasePending | ArpState::Estopped
        ) || self.control.is_some()
            || self.recorder.is_some()
            || self.has_unfinished_episode()
    }

    pub fn connect(&mut self, cfg: RealEndpointConfig, now: Instant) -> Result<(), String> {
        cfg.validate()?;
        let robot_id = cfg.robot_id.trim().to_string();
        let device_id = cfg.device_id.trim().to_string();
        let mut recorder = RecorderLink::open(cfg.zenoh_endpoint.trim(), device_id.clone())?;
        recorder.watch_robot(&robot_id)?;
        let ws_session = recorder.session();
        let client = ArpWsClient::new(
            cfg.arp_ws_url.trim(),
            cfg.arp_token.trim(),
            &robot_id,
            ws_session,
        )
        .map_err(|e| format!("ARP config/connect error: {e}"))?;
        let control = ControlLink::start(client)?;
        control.request(ControlAction::Connect)?;
        self.memory = RobotMemory::default();
        self.memory.connects();
        self.control = Some(control);
        self.recorder = Some(recorder);
        self.robot_connected_at = Some(now);
        self.robot_id = robot_id;
        self.device_id = device_id;
        self.control_busy = true;
        self.control_status = "Connecting to G1 ARP gateway and Zenoh telemetry…".into();
        self.last_error = None;
        Ok(())
    }

    pub fn disconnect(&mut self) -> Result<(), String> {
        if self.arp != ArpState::Estopped
            && (self.has_unfinished_episode()
                || matches!(self.arp, ArpState::LeaseHeld | ArpState::TeleopEnabled | ArpState::ReleasePending))
        {
            return Err(
                "Release control and finish/discard active episodes before disconnecting real G1".into(),
            );
        }
        self.close_live_view();
        if let Some(ctrl) = self.control.take() {
            ctrl.shutdown();
        }
        self.recorder = None;
        self.arp = ArpState::Disconnected;
        self.robot = None;
        self.robot_connected_at = None;
        self.control_busy = false;
        self.pending_enable = None;
        self.handback_confirm_until = None;
        self.release_in_flight = false;
        self.cloud_token.clear();
        self.control_status = "Disconnected".into();
        Ok(())
    }

    pub fn shutdown(&mut self) {
        self.close_live_view();
        if let Some(ctrl) = self.control.take() {
            ctrl.shutdown();
        }
        self.recorder = None;
        self.cloud_token.clear();
    }

    pub fn facts(&self, now: Instant) -> Facts<'_> {
        let is_rnc1 = self
            .robot
            .as_ref()
            .is_some_and(|(r, _)| r.robot.is_some())
            || self.memory.sends_report() == Some(true);
        let state = self
            .robot
            .as_ref()
            .map(|(msg, at)| (msg, now.saturating_duration_since(*at)));
        let heard = self
            .memory
            .heard()
            .map(|(age, at)| (age, now.saturating_duration_since(at)));
        let connected = self
            .robot_connected_at
            .map(|at| now.saturating_duration_since(at));
        let stop_changed = self
            .robot
            .as_ref()
            .is_some_and(|(msg, at)| self.memory.stop_changed(msg, *at));
        let answers_stop = self
            .robot
            .as_ref()
            .is_some_and(|(msg, at)| self.memory.answers_stop(msg, *at));
        let was_reset_since = self
            .robot
            .as_ref()
            .is_some_and(|(_, at)| self.memory.was_reset_since(*at));
        Facts {
            is_rnc1,
            connected,
            state,
            heard,
            left_mode_before: self.memory.left_mode(),
            arm: self.memory.arm(),
            stop_unconfirmed: self.memory.stop_unconfirmed(),
            was_reset_since,
            stop_changed,
            answers_stop,
            confirming: self.confirming_stop,
            teleop_enabled: self.arp == ArpState::TeleopEnabled,
            enable_pending: self.pending_enable.is_some(),
            ending_teleop: self.release_in_flight,
            lost_because: None,
        }
    }

    pub fn safety_snapshot(&self, now: Instant) -> Option<Safety> {
        safety(&self.facts(now))
    }

    pub fn active_recover_prompt(&self, now: Instant) -> Option<String> {
        let f = self.facts(now);
        if self.memory.left_mode() || recoverable(&f) != Some(Safety::Recoverable) {
            return None;
        }
        self.robot
            .as_ref()
            .and_then(|(r, _)| r.recover_prompt().map(str::to_owned))
    }

    pub fn safety_line(&self, lang: Language, now: Instant) -> String {
        if let Some(s) = self.safety_snapshot(now) {
            return s.text(lang, self.memory.arm());
        }
        if self.estopped {
            return match lang {
                Language::English => "E-STOP latched".into(),
                Language::Chinese => "急停已锁存".into(),
            };
        }
        if teleop_stopped(&self.facts(now)) {
            return match lang {
                Language::English => "Teleop stopped by gate".into(),
                Language::Chinese => "网关已停止遥操转发".into(),
            };
        }
        match lang {
            Language::English => "Real G1 safety: nominal".into(),
            Language::Chinese => "实机 G1 安全状态：正常".into(),
        }
    }

    pub fn emergency_stop(&mut self, now: Instant) -> Result<(), String> {
        self.estopped = true;
        self.handback_confirm_until = None;
        self.pending_enable = None;
        self.confirming_stop = false;
        if self.arp != ArpState::Disconnected {
            self.arp = ArpState::Estopped;
        }
        let stop_id = new_stop_id();
        self.memory.stop_sent(&stop_id, now);
        if self.release_in_flight {
            self.release_stop_line = format!("E-STOP requested during release ({stop_id})");
        }
        let res = if let Some(ctrl) = &self.control {
            ctrl.stop(stop_id);
            self.control_busy = true;
            self.control_status = "E-stop requested. Waiting for the robot to confirm…".into();
            Ok(())
        } else if let Some(rec) = &self.recorder {
            let robot_id = self.robot_id.clone();
            let _ = rec.emergency_stop(robot_id, stop_id);
            self.memory.stop_ended(false, now);
            self.control_status = "Sending E-stop over Zenoh…".into();
            Ok(())
        } else {
            self.control_status = "E-STOP latched locally (no active gateway link)".into();
            Err("The robot stop is unconfirmed. Connect telemetry or use the robot's E-stop".into())
        };
        if let Some(sess) = self.session.as_mut() {
            if sess.state() == GuidedState::Recording {
                if let Ok(cmd) = sess.stop() {
                    if let Some(rec) = &self.recorder {
                        if let Ok(rx) = rec.publish(cmd) {
                            self.pending_recorder_cmd =
                                Some((sess.episode_uuid().to_string(), now, rx));
                        }
                    }
                }
            }
        }
        res
    }

    /// True while an E-STOP is still awaiting confirmation from the gateway/robot,
    /// unconfirmed, or undergoing recovery confirmation.
    pub fn has_pending_or_unconfirmed_stop(&self) -> bool {
        self.memory.stop_unconfirmed()
            || self.memory.stop_awaited()
            || self.confirming_stop
            || (self.estopped && self.control_busy)
    }

    pub fn clear_estop_if_active(&mut self) {
        if self.estopped || self.arp == ArpState::Estopped {
            self.estopped = false;
            self.confirming_stop = false;
            if self.arp == ArpState::Estopped {
                self.arp = if self.control.is_some() {
                    ArpState::Connected
                } else {
                    ArpState::Disconnected
                };
            }
            self.control_status = "Global E-STOP cleared".into();
        }
    }

    /// P0-C + ruling F-a confirming stop: only succeeds when `drawn_prompt == Some(prompt)`
    /// AND the live robot state publishes that exact prompt AND the robot has NOT left the
    /// allowed motion mode.
    pub fn confirm_recover_prompt(
        &mut self,
        prompt: &str,
        drawn_prompt: Option<&str>,
        now: Instant,
    ) -> Result<bool, String> {
        if self.memory.left_mode() {
            return Err(
                "Robot left allowed motion mode (ruling F-a); Stand / Reset locked until reconnect"
                    .into(),
            );
        }
        let live_prompt = self
            .robot
            .as_ref()
            .and_then(|(r, _)| r.recover_prompt())
            .map(str::to_owned);
        if live_prompt.as_deref() != Some(prompt) {
            return Err("Recovery prompt is no longer active".into());
        }
        if drawn_prompt != Some(prompt) {
            return Err("Recovery prompt must finish rendering before confirming (P0-C)".into());
        }
        let Some(ctrl) = &self.control else {
            return Err("Gateway control link is not connected".into());
        };
        let stop_id = new_stop_id();
        self.confirming_stop = true;
        self.memory.stop_sent(&stop_id, now);
        ctrl.confirm_stop(stop_id, prompt.to_string());
        self.control_busy = true;
        self.control_status = format!("Confirming recovery prompt {prompt}…");
        Ok(true)
    }

    pub fn claim_lease(&mut self) -> Result<(), String> {
        let ctrl = self
            .control
            .as_ref()
            .ok_or_else(|| "Connect ARP gateway first".to_string())?;
        ctrl.request(ControlAction::Claim)?;
        self.control_busy = true;
        self.control_status = "Claiming robot control lease…".into();
        Ok(())
    }

    pub fn can_stand_reset(&self, drawn_prompt: Option<&str>, now: Instant) -> bool {
        if self.control.is_none() || self.control_busy || self.memory.left_mode() {
            return false;
        }
        if self.memory.stop_unconfirmed() {
            return false;
        }
        let f = self.facts(now);
        if driver_silent(&f) {
            return false;
        }
        if recoverable(&f) == Some(Safety::Recoverable) {
            let live = self.robot.as_ref().and_then(|(r, _)| r.recover_prompt());
            if live.is_none() || drawn_prompt != live {
                return false;
            }
        }
        matches!(self.arp, ArpState::Estopped | ArpState::LeaseHeld)
    }

    pub fn stand_reset(&mut self, drawn_prompt: Option<&str>, now: Instant) -> Result<(), String> {
        if self.memory.left_mode() {
            return Err(
                "Robot left allowed motion mode (ruling F-a); Stand / Reset permanently locked until reconnect"
                    .into(),
            );
        }
        if !self.can_stand_reset(drawn_prompt, now) {
            return Err(
                "Stand / Reset blocked: confirm stop and wait for RecoverHint frame draw (P0-C)"
                    .into(),
            );
        }
        let ctrl = self
            .control
            .as_ref()
            .ok_or_else(|| "Connect ARP gateway first".to_string())?;
        ctrl.request(ControlAction::Reset)?;
        self.memory.was_reset(now);
        let countdown = self
            .active_task
            .as_ref()
            .map(|t| t.reset_countdown_sec)
            .unwrap_or(3);
        self.reset_ready_at = Some(now + Duration::from_secs(countdown as u64));
        self.estopped = false;
        self.confirming_stop = false;
        self.control_busy = true;
        self.control_status = format!("Stand / Reset sent; arm enable unlocks in {countdown}s");
        Ok(())
    }

    pub fn reset_countdown_remaining_ms(&self, now: Instant) -> u64 {
        self.reset_ready_at
            .and_then(|t| t.checked_duration_since(now))
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    pub fn can_enable_teleop(&self, now: Instant) -> bool {
        self.control.is_some()
            && !self.control_busy
            && self.arp == ArpState::LeaseHeld
            && !self.estopped
            && self.pending_enable.is_none()
            && self.reset_ready_at.is_none_or(|at| now >= at)
            && !self.memory.left_mode()
            && !driver_silent(&self.facts(now))
    }

    pub fn enable_arm_sdk(&mut self, now: Instant) -> Result<(), String> {
        if !self.can_enable_teleop(now) {
            return Err(
                "Cannot enable G1 arm SDK yet (check lease, E-STOP, reset countdown, and driver health)"
                    .into(),
            );
        }
        let ctrl = self
            .control
            .as_ref()
            .ok_or_else(|| "Connect ARP gateway first".to_string())?;
        ctrl.request(ControlAction::Enable(TeleopMode::ArmSdk))?;
        self.memory.enable_sent(now);
        self.pending_enable = Some(("arm_sdk".into(), now));
        self.enable_withdraw = (0, None);
        self.control_busy = true;
        self.control_status = "Enabling G1 arm SDK (3s confirmation window)…".into();
        Ok(())
    }

    pub fn settle_pending_enable(&mut self, now: Instant) {
        let Some((mode_id, since)) = self.pending_enable.clone() else {
            return;
        };
        if self.control_busy {
            return;
        }
        let granted = self
            .robot
            .as_ref()
            .is_some_and(|(msg, at)| {
                now.saturating_duration_since(*at) <= ROBOT_STATE_FRESH
                    && msg.gate_state == GateState::Teleop
            });
        let refusal = self
            .enable_refusals
            .iter()
            .find(|r| r.mode_id == mode_id)
            .map(|r| r.reason.clone());
        let (tries, retry_at) = self.enable_withdraw;
        let action = if granted {
            ControlAction::ConfirmEnable(mode_id)
        } else if let Some(reason) = refusal {
            ControlAction::RefuseEnable { mode_id, reason }
        } else if now.saturating_duration_since(since) >= ENABLE_GRANT_TIMEOUT
            && tries < ENABLE_WITHDRAW_TRIES
            && retry_at.is_none_or(|at| now >= at)
        {
            ControlAction::CancelEnable(mode_id)
        } else {
            return;
        };
        let withdraws = matches!(action, ControlAction::CancelEnable(_));
        if let Some(ctrl) = &self.control {
            if ctrl.request(action).is_ok() {
                self.control_busy = true;
                if withdraws {
                    self.enable_withdraw = (tries + 1, Some(now + ENABLE_WITHDRAW_RETRY));
                    self.control_status = format!(
                        "Enable timed out after 3s — withdrawing ({}/{ENABLE_WITHDRAW_TRIES})",
                        tries + 1
                    );
                }
            }
        }
    }

    pub fn release_control(&mut self, _now: Instant) -> Result<(), String> {
        let ctrl = self
            .control
            .as_ref()
            .ok_or_else(|| "Connect ARP gateway first".to_string())?;
        self.release_in_flight = true;
        self.handback_confirm_until = None;
        self.pending_enable = None;
        ctrl.request(ControlAction::Release)?;
        self.control_busy = true;
        self.control_status =
            "Releasing control: arms will enter damping mode and lower naturally. Support arms first."
                .into();
        Ok(())
    }

    pub fn can_handback(&self, now: Instant) -> bool {
        self.control.is_some()
            && !self.control_busy
            && self.arp == ArpState::LeaseHeld
            && !self.estopped
            && self.pending_enable.is_none()
            && !self.has_unfinished_episode()
            && !driver_silent(&self.facts(now))
            && self.robot.as_ref().is_some_and(|(robot, at)| {
                now.saturating_duration_since(*at) <= ROBOT_STATE_FRESH
                    && robot.gate_state == GateState::Leased
                    && robot.arm_mode.text() == Some("arm_sdk")
                    && robot.robot.as_ref().is_none_or(|report| {
                        !report.freeze.is_unknown() && report.freeze.text() != Some("unconfirmed")
                    })
            })
    }

    pub fn handback_confirming(&mut self, now: Instant) -> bool {
        if self
            .handback_confirm_until
            .is_some_and(|deadline| now >= deadline || !self.can_handback(now))
        {
            self.handback_confirm_until = None;
        }
        self.handback_confirm_until.is_some()
    }

    /// Two-step `Return arm`: first call arms the 5s confirmation window (`Ok(false)`);
    /// second call within 5s dispatches `ControlAction::Handback` (`Ok(true)`).
    pub fn return_arm(&mut self, now: Instant) -> Result<bool, String> {
        let confirming = self.handback_confirm_until.take();
        if !self.can_handback(now) {
            return Err(
                "Return arm needs LeaseHeld with teleop stopped, no E-STOP, and fresh arm_sdk state"
                    .into(),
            );
        }
        match confirming {
            Some(deadline) if now < deadline => {
                let ctrl = self
                    .control
                    .as_ref()
                    .ok_or_else(|| "Gateway control link is not connected".to_string())?;
                ctrl.request(ControlAction::Handback)?;
                self.control_busy = true;
                self.control_status = "Handback confirmed; returning arm…".into();
                Ok(true)
            }
            _ => {
                self.handback_confirm_until = Some(now + HANDBACK_CONFIRM_WINDOW);
                self.control_status =
                    "Click 'Confirm return arm' within 5s to hand the arm back".into();
                Ok(false)
            }
        }
    }

    pub fn process_xr_gesture(
        &mut self,
        arrived: ArrivedGesture,
        now: Instant,
    ) -> Result<Option<GestureDecision>, String> {
        let refuse = |this: &mut Self, msg: String| -> Result<Option<GestureDecision>, String> {
            this.gesture_refusal = Some((msg.clone(), now));
            Err(msg)
        };
        if now.saturating_duration_since(arrived.received) > GESTURE_MAX_AGE {
            return refuse(self, "VR gesture dropped: arrived > 1s ago".into());
        }
        let gesture = arrived.event.gesture.as_str();
        match gesture {
            "RECORD_TOGGLE" | "SKIP_EPISODE" => {
                let fresh = self.last_recorder_status.as_ref().is_some_and(|(_, at)| {
                    now.saturating_duration_since(*at) <= RECORDER_STATUS_FRESH
                });
                if !fresh {
                    return refuse(self, "VR gesture refused: recorder status stale (> 2s)".into());
                }
                if self.pending_recorder_cmd.is_some() {
                    return refuse(
                        self,
                        "VR gesture refused: recorder command awaiting ACK".into(),
                    );
                }
                match self.session.as_ref().map(GuidedCollectionSession::state) {
                    Some(GuidedState::Idle | GuidedState::Uploaded) if gesture == "RECORD_TOGGLE" => {
                        Ok(Some(GestureDecision::Start))
                    }
                    Some(GuidedState::Recording) => Ok(Some(GestureDecision::Stop)),
                    Some(GuidedState::ReviewReady) if gesture == "RECORD_TOGGLE" => {
                        Ok(Some(GestureDecision::Upload))
                    }
                    _ => refuse(self, format!("VR gesture {gesture} invalid in current state")),
                }
            }
            "DISCARD_EPISODE" => {
                let Some(sess) = self.session.as_ref() else {
                    return refuse(self, "No active episode to discard".into());
                };
                if sess.state() != GuidedState::ReviewReady {
                    return refuse(self, "No episode under review".into());
                }
                let Some(ctx) = arrived.event.context.as_ref() else {
                    return refuse(self, "Discard gesture missing episode context".into());
                };
                if ctx.recorder_state.as_deref() != Some("REVIEW_READY") {
                    return refuse(self, "Recorder was not in REVIEW_READY".into());
                }
                if ctx.episode_uuid.as_deref() != Some(sess.episode_uuid()) {
                    return refuse(self, "Discard gesture targets another episode".into());
                }
                match (arrived.event.fired_ns, arrived.received_ns) {
                    (Some(fired), Some(recv))
                        if recv >= fired && recv - fired <= DISCARD_MAX_AGE_NS =>
                    {
                        Ok(Some(GestureDecision::Discard))
                    }
                    _ => refuse(self, "Discard gesture expired (> 2s monotonic age)".into()),
                }
            }
            _ => Ok(None),
        }
    }

    pub fn active_gesture_refusal(&self, now: Instant) -> Option<&str> {
        self.gesture_refusal.as_ref().and_then(|(msg, at)| {
            (now.saturating_duration_since(*at) <= GESTURE_REFUSAL_SHOWN).then_some(msg.as_str())
        })
    }

    pub fn start_episode(&mut self, abnormal: bool, now: Instant) -> Result<(), String> {
        let sess = self
            .session
            .as_mut()
            .ok_or_else(|| "Select a saved task before recording".to_string())?;
        let ep_id = format!("ep_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let cmd = sess
            .start(&ep_id, abnormal)
            .map_err(|e| format!("Start episode failed: {e}"))?;
        let rec = self
            .recorder
            .as_ref()
            .ok_or_else(|| "Zenoh recorder is not connected".to_string())?;
        let rx = rec.publish(cmd)?;
        self.pending_recorder_cmd = Some((ep_id, now, rx));
        Ok(())
    }

    pub fn stop_episode(&mut self, now: Instant) -> Result<(), String> {
        let sess = self
            .session
            .as_mut()
            .ok_or_else(|| "No active recording session".to_string())?;
        let ep_id = sess.episode_uuid().to_string();
        let cmd = sess
            .stop()
            .map_err(|e| format!("Stop episode failed: {e}"))?;
        let rec = self
            .recorder
            .as_ref()
            .ok_or_else(|| "Zenoh recorder is not connected".to_string())?;
        let rx = rec.publish(cmd)?;
        self.pending_recorder_cmd = Some((ep_id, now, rx));
        Ok(())
    }

    pub fn keep_and_upload(&mut self, now: Instant) -> Result<(), String> {
        if self.cloud_url.trim().is_empty() {
            return Err("Configure Cloud URL before uploading episode".into());
        }
        let sess = self
            .session
            .as_mut()
            .ok_or_else(|| "No active recording session".to_string())?;
        let ep_id = sess.episode_uuid().to_string();
        let cmd = sess
            .upload(&self.cloud_url)
            .map_err(|e| format!("Upload episode failed: {e}"))?;
        let rec = self
            .recorder
            .as_ref()
            .ok_or_else(|| "Zenoh recorder is not connected".to_string())?;
        let rx = rec.publish(cmd)?;
        self.pending_recorder_cmd = Some((ep_id, now, rx));
        Ok(())
    }

    pub fn discard_episode(&mut self, now: Instant) -> Result<(), String> {
        let sess = self
            .session
            .as_mut()
            .ok_or_else(|| "No active recording session".to_string())?;
        let ep_id = sess.episode_uuid().to_string();
        let cmd = sess
            .discard()
            .map_err(|e| format!("Discard episode failed: {e}"))?;
        let rec = self
            .recorder
            .as_ref()
            .ok_or_else(|| "Zenoh recorder is not connected".to_string())?;
        let rx = rec.publish(cmd)?;
        self.pending_recorder_cmd = Some((ep_id, now, rx));
        Ok(())
    }

    pub fn abandon_wait(&mut self) {
        self.pending_recorder_cmd = None;
        if let Some(sess) = self.session.as_mut() {
            sess.abandon_upload_wait();
        }
        self.control_status =
            "Abandoned wait — take preserved; reconnect/retry when recorder responds".into();
    }

    pub fn retry_upload(&mut self, now: Instant) -> Result<(), String> {
        if let Some(kept) = self.kept_take.as_ref() {
            if let Some(cmd) = kept.recover.as_deref() {
                self.control_status = format!("Recovery command available: {cmd}");
            }
        }
        self.keep_and_upload(now)
    }

    pub fn open_live_view(&mut self) -> Result<LiveViewStatus, String> {
        let rec = self
            .recorder
            .as_ref()
            .ok_or_else(|| "Connect Zenoh telemetry before opening LiveView".to_string())?;
        let caps = self.capabilities.as_ref();
        let cfg = LiveViewConfig {
            device_id: self.device_id.clone(),
            robot_id: self.robot_id.clone(),
            joint_names: caps.map(|c| c.joint_names.clone()).unwrap_or_default(),
            control_groups: caps.map(|c| c.control_groups.clone()).unwrap_or_default(),
            cameras: self.thumbs.cameras().to_vec(),
        };
        let handle = start_live_view(rec.session(), cfg);
        let st = handle.status();
        self.live_view = Some(handle);
        Ok(st)
    }

    pub fn close_live_view(&mut self) {
        if let Some(h) = self.live_view.take() {
            h.shutdown();
        }
    }

    pub fn live_view_status(&self) -> Option<LiveViewStatus> {
        self.live_view.as_ref().map(|h| h.status())
    }

    pub fn start_reconcile_cloud_records(&mut self) -> Result<(), String> {
        let task = self
            .active_task
            .clone()
            .ok_or_else(|| "No active task to reconcile".to_string())?;
        let client = CloudTaskClient::new(&self.cloud_url, &self.cloud_token)
            .map_err(|e| format!("[{}] {e}", e.contract().error_code))?;
        let project = task.project;
        let scene = task.scene;
        let device_id = task.device_id.unwrap_or_else(|| self.device_id.clone());
        let task_id = task.task_id;
        let rx = background("real-cloud-reconcile", move || {
            client
                .list_records(&RecordFilters {
                    project: Some(&project),
                    scene: Some(&scene),
                    device_id: Some(&device_id),
                    task_id: Some(&task_id),
                    limit: Some(50),
                    offset: Some(0),
                })
                .map_err(|e| format!("[{}] {e}", e.contract().error_code))
        })?;
        self.reconcile_in_flight = Some(rx);
        self.reconcile_status = "Reconciling records with Cloud…".into();
        Ok(())
    }

    pub fn reviewer_url(&self) -> String {
        let Some(task) = self.active_task.as_ref() else {
            return String::new();
        };
        build_reviewer_url(&self.cloud_url, &task.dataset_id)
    }

    pub fn poll(&mut self, now: Instant) {
        if let Some(ctrl) = self.control.as_ref() {
            while let Ok(update) = ctrl.updates.try_recv() {
                self.control_busy = update.stopping;
                self.arp = update.state;
                if let Some(caps) = update.capabilities {
                    self.capabilities = Some(caps);
                }
                if let Some(mode_id) = update.pending_enable {
                    if self.pending_enable.is_none() {
                        self.pending_enable = Some((mode_id, now));
                    }
                } else if matches!(
                    update.action,
                    Some(
                        ControlAction::ConfirmEnable(_)
                            | ControlAction::RefuseEnable { .. }
                            | ControlAction::CancelEnable(_)
                            | ControlAction::Estop
                            | ControlAction::Release
                            | ControlAction::Reset
                    )
                ) {
                    self.pending_enable = None;
                }
                if matches!(update.action, Some(ControlAction::Estop)) {
                    let confirmed = !update.stop_unconfirmed && update.result.is_ok();
                    self.memory.stop_ended(confirmed, now);
                    self.confirming_stop = false;
                    if !self.release_stop_line.is_empty() {
                        self.release_stop_line = if confirmed {
                            "E-STOP confirmed during release".into()
                        } else {
                            "E-STOP UNCONFIRMED during release — check robot!".into()
                        };
                    }
                }
                if matches!(update.action, Some(ControlAction::Release)) {
                    self.release_in_flight = false;
                    // Invariant: NEVER clear `self.release_stop_line` when Release finishes.
                }
                if let Err(err) = update.result {
                    self.last_error = Some(err.clone());
                    self.control_status = err;
                } else if let Some(act) = update.action {
                    self.control_status = format!("{act:?} OK");
                }
            }
        }
        self.settle_pending_enable(now);
        let _ = self.handback_confirming(now);

        if let Some(rec) = self.recorder.as_ref() {
            if let Some(arrived) = rec.robot_state() {
                for sid in &arrived.stops {
                    self.memory.gate_named(sid);
                }
                if arrived.received.saturating_duration_since(arrived.at) <= ROBOT_STATE_FRESH {
                    if self.memory.admits(&arrived.state) {
                        self.memory.see(&arrived.state, arrived.at);
                        self.robot = Some((arrived.state, arrived.at));
                    }
                } else if self.memory.admits(&arrived.state) {
                    self.memory.see_arm_held(&arrived.state);
                }
            }
            for ev in rec.gate_events() {
                match ev {
                    GateEvent::EnableRefused(r) => {
                        self.memory.enable_refused(&r.reason);
                        if self.enable_refusals.len() == 8 {
                            self.enable_refusals.pop_front();
                        }
                        self.enable_refusals.push_back(r);
                    }
                    GateEvent::ModeLost(_) => {
                        self.pending_enable = None;
                    }
                }
            }
            let statuses: Vec<_> = rec.statuses().collect();
            for ans in statuses {
                if let Some(kept) = ans.kept {
                    self.kept_take = Some(kept);
                }
                if let Some(sess) = self.session.as_mut() {
                    let _ = sess.apply_status(&ans.status);
                }
                if ans.status.state == RecorderState::Uploaded {
                    self.lost_take_episode_id = None;
                    self.kept_take = None;
                }
                self.last_recorder_status = Some((ans.status, now));
            }
            if let Some(trk) = rec.tracking() {
                self.last_tracking = Some((trk, now));
            }
            let previews: Vec<_> = rec.previews().collect();
            for frame in previews {
                self.thumbs.push(&frame.camera, &frame.jpeg, now);
            }
            let gestures = rec.gestures();
            for g in gestures {
                let _ = self.process_xr_gesture(g, now);
            }
        }

        if let Some((ep_id, sent_at, _)) = self.pending_recorder_cmd.as_ref() {
            if now.saturating_duration_since(*sent_at) >= RECORDER_ACK_TIMEOUT {
                self.lost_take_episode_id = Some(ep_id.clone());
                self.control_status = format!(
                    "Recorder ACK timed out (>5s) for {ep_id}; use Abandon Wait or Retry Upload"
                );
                self.pending_recorder_cmd = None;
            }
        }

        if let Some(res) = poll_rx(&mut self.reconcile_in_flight) {
            match res {
                Ok(list) => {
                    self.reconcile_status = format!(
                        "Cloud reconciled: {} record(s) (total={})",
                        list.items.len(),
                        list.total
                    );
                    self.reconciled_records = list.items;
                }
                Err(err) => {
                    self.reconcile_status = format!("Cloud reconcile failed: {err}");
                    self.last_error = Some(err);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guided_session::{monotonic_ns, GestureContext, XrGestureEvent};
    use crate::local_cloud_demo_server::LocalCloudDemoServer;
    use crate::robot_state::parse_robot_state;
    use std::sync::mpsc;
    use zenoh::Wait;

    fn rnc1_msg(
        gate_state: &str,
        arm_mode: Option<&str>,
        recover_prompt: Option<&str>,
        fault: Option<&str>,
        stop_confirmed: bool,
        mono_ns: u64,
    ) -> RobotStateMsg {
        let val = serde_json::json!({
            "stream": "robot.state",
            "schema": "robot.state.v1",
            "payload": {
                "gate_state": gate_state,
                "phase": "NONE",
                "robot_state": "RUNNING",
                "arm_mode": arm_mode,
                "robot": {
                    "sent": {"boot": "b1", "mono_ns": mono_ns},
                    "status_age_ms": 50,
                    "fault": fault,
                    "recoverable": recover_prompt.is_some(),
                    "recover_prompt": recover_prompt.map(|id| serde_json::json!({"id": id})),
                    "stop_confirmed": stop_confirmed,
                    "freeze": "confirmed",
                }
            }
        });
        parse_robot_state(val.to_string().as_bytes()).unwrap()
    }

    fn unconnected_control() -> ControlLink {
        let mut cfg = zenoh::Config::default();
        cfg.insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(cfg).wait().unwrap();
        let client = ArpWsClient::new("ws://127.0.0.1:9", "tok", "g1-lab-01", session).unwrap();
        ControlLink::start(client).unwrap()
    }

    #[test]
    fn endpoint_config_redacts_token_and_validates_strictly() {
        let cfg = RealEndpointConfig {
            arp_ws_url: "ws://127.0.0.1:8765/execution/v1".into(),
            arp_token: "super-secret-arp-tok".into(),
            zenoh_endpoint: "tcp/127.0.0.1:7447".into(),
            robot_id: "g1-01".into(),
            device_id: "g1-01".into(),
        };
        assert!(cfg.validate().is_ok());
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("super-secret-arp-tok"));
        assert!(dbg.contains("[REDACTED]"));

        let mut bad = cfg;
        bad.zenoh_endpoint = "multicast/224.0.0.1:7447".into();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn p0c_undrawn_blocks_reset_and_ruling_fa_locks_permanently() {
        let now = Instant::now();
        let mut ctrl = RealCaptureController::default();
        ctrl.control = Some(unconnected_control());
        ctrl.arp = ArpState::Estopped;
        let msg = rnc1_msg("ESTOPPED", Some("arm_sdk"), Some("rec-1"), None, true, 10);
        ctrl.memory.see(&msg, now);
        ctrl.robot = Some((msg, now));

        // Undrawn prompt blocks both confirm_recover_prompt and stand_reset (P0-C).
        assert!(ctrl.confirm_recover_prompt("rec-1", None, now).is_err());
        assert!(!ctrl.can_stand_reset(None, now));
        assert!(ctrl.can_stand_reset(Some("rec-1"), now));

        // Ruling F-a: leaving allowed motion mode permanently locks Stand / Reset.
        let left = rnc1_msg(
            "ESTOPPED",
            None,
            Some("rec-2"),
            Some("fsm_left_allowlist 4"),
            true,
            20,
        );
        ctrl.memory.see(&left, now);
        ctrl.robot = Some((left, now));
        assert!(ctrl.memory.left_mode());
        assert!(ctrl.confirm_recover_prompt("rec-2", Some("rec-2"), now).is_err());
        assert!(!ctrl.can_stand_reset(Some("rec-2"), now));
        assert!(ctrl.stand_reset(Some("rec-2"), now).is_err());
        ctrl.shutdown();
    }

    #[test]
    fn arm_sdk_3s_withdraw_damping_release_stop_line_and_5s_handback() {
        let t0 = Instant::now();
        let mut ctrl = RealCaptureController::default();
        ctrl.control = Some(unconnected_control());
        ctrl.arp = ArpState::LeaseHeld;
        let msg = rnc1_msg("LEASED", Some("arm_sdk"), None, None, true, 10);
        ctrl.memory.see(&msg, t0);
        ctrl.robot = Some((msg.clone(), t0));

        // Two-step 5s handback: first call arms window, expired window resets, second within 5s fires.
        assert_eq!(ctrl.return_arm(t0).unwrap(), false);
        let t2 = t0 + Duration::from_secs(2);
        ctrl.memory.see(&msg, t2);
        ctrl.robot = Some((msg.clone(), t2));
        assert!(ctrl.handback_confirming(t2));
        let t5 = t0 + HANDBACK_CONFIRM_WINDOW;
        ctrl.memory.see(&msg, t5);
        ctrl.robot = Some((msg.clone(), t5));
        assert!(!ctrl.handback_confirming(t5));
        let t6 = t0 + Duration::from_secs(6);
        ctrl.memory.see(&msg, t6);
        ctrl.robot = Some((msg.clone(), t6));
        assert_eq!(ctrl.return_arm(t6).unwrap(), false);
        let t7 = t0 + Duration::from_secs(7);
        ctrl.memory.see(&msg, t7);
        ctrl.robot = Some((msg, t7));
        assert_eq!(ctrl.return_arm(t7).unwrap(), true);

        // Drain worker reply before next request (`sync_channel(1)` capacity).
        if let Some(link) = ctrl.control.as_ref() {
            let _ = link.updates.recv_timeout(Duration::from_secs(5));
        }
        ctrl.poll(t0 + Duration::from_secs(7));
        ctrl.control_busy = false;
        ctrl.arp = ArpState::LeaseHeld;

        // 3s pending Enable triggers CancelEnable retry cadence (max 3x, 1s spacing).
        ctrl.pending_enable = Some(("arm_sdk".into(), t0));
        ctrl.enable_withdraw = (0, None);
        ctrl.settle_pending_enable(t0 + Duration::from_millis(2500));
        assert_eq!(ctrl.enable_withdraw.0, 0);
        ctrl.settle_pending_enable(t0 + ENABLE_GRANT_TIMEOUT);
        assert_eq!(ctrl.enable_withdraw.0, 1);
        if let Some(link) = ctrl.control.as_ref() {
            let _ = link.updates.recv_timeout(Duration::from_secs(5));
        }
        ctrl.control_busy = false;
        ctrl.settle_pending_enable(t0 + ENABLE_GRANT_TIMEOUT + Duration::from_millis(500));
        assert_eq!(ctrl.enable_withdraw.0, 1);
        ctrl.settle_pending_enable(t0 + ENABLE_GRANT_TIMEOUT + ENABLE_WITHDRAW_RETRY);
        assert_eq!(ctrl.enable_withdraw.0, 2);

        // E-STOP during Release preserves `release_stop_line`.
        ctrl.release_in_flight = true;
        let _ = ctrl.emergency_stop(t0 + Duration::from_secs(5));
        assert!(ctrl.release_stop_line.contains("E-STOP"));
        ctrl.release_in_flight = false;
        assert!(ctrl.release_stop_line.contains("E-STOP"));
        ctrl.shutdown();
    }

    #[test]
    fn gesture_freshness_gate_kept_take_and_cloud_reconcile_e2e() {
        let now = Instant::now();
        let mut ctrl = RealCaptureController::default();
        let task = CollectionTask {
            task_id: "ctask_real_1".into(),
            dataset_id: "ctask_real_1".into(),
            project: "g1-real".into(),
            scene: "bench@1".into(),
            robot_type: "unitree_g1_23dof_dex1_real".into(),
            device_id: Some("g1-01".into()),
            dataflow_template: "g1_xr_teleop_record.yml".into(),
            target_episodes: 5,
            completed_episodes: 0,
            abnormal_ratio: 0.0,
            initial_state_desc: "Real".into(),
            reset_countdown_sec: 3,
            camera_names: vec!["head_rgb".into(), "left_wrist_rgb".into()],
            atomic_steps: Vec::new(),
            assignee: None,
            status: "IN_PROGRESS".into(),
        };
        ctrl.inject_task(task.clone(), None, None);

        // Stale arrival (>1s) rejected and kept on screen for 5s.
        let stale = ArrivedGesture {
            event: XrGestureEvent {
                gesture: "RECORD_TOGGLE".into(),
                target_type: "recorder".into(),
                fired_ns: monotonic_ns(),
                context: None,
                origin: Some("button".into()),
            },
            received: now - Duration::from_secs(2),
            received_ns: monotonic_ns(),
        };
        assert!(ctrl.process_xr_gesture(stale, now).is_err());
        assert!(ctrl.active_gesture_refusal(now + Duration::from_secs(4)).is_some());
        assert!(ctrl.active_gesture_refusal(now + Duration::from_secs(6)).is_none());

        // Fresh status allows RECORD_TOGGLE -> Start.
        ctrl.last_recorder_status = Some((
            RecorderStatus {
                state: RecorderState::Idle,
                episode_uuid: String::new(),
                frame_count: 0,
                current_step_index: -1,
                max_skew_ms: 0.0,
                dropped_frames: 0,
                record_id: None,
                dataset_id: None,
                error: None,
                repeat: false,
            },
            now,
        ));
        let ok_start = ArrivedGesture {
            event: XrGestureEvent {
                gesture: "RECORD_TOGGLE".into(),
                target_type: "recorder".into(),
                fired_ns: monotonic_ns(),
                context: Some(GestureContext {
                    recorder_state: Some("IDLE".into()),
                    episode_uuid: None,
                }),
                origin: Some("button".into()),
            },
            received: now,
            received_ns: monotonic_ns(),
        };
        assert_eq!(
            ctrl.process_xr_gesture(ok_start, now).unwrap(),
            Some(GestureDecision::Start)
        );

        // Abandon wait preserves take state and clears pending cmd.
        let (_tx, rx) = mpsc::channel();
        ctrl.pending_recorder_cmd = Some(("ep_1".into(), now, rx));
        ctrl.abandon_wait();
        assert!(ctrl.pending_recorder_cmd.is_none());

        // LiveView without registered Rerun launcher reports clean failure.
        let mut zcfg = zenoh::Config::default();
        zcfg.insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let zsession = zenoh::open(zcfg).wait().unwrap();
        let lv = start_live_view(
            zsession,
            LiveViewConfig {
                device_id: "g1-01".into(),
                robot_id: "g1-01".into(),
                joint_names: Vec::new(),
                control_groups: Vec::new(),
                cameras: vec!["head_rgb".into()],
            },
        );
        assert!(matches!(lv.status(), LiveViewStatus::Failed(_)));
        lv.shutdown();

        // Cloud 4-way reconcile against LocalCloudDemoServer + reviewer URL.
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        let tok = srv.token().to_string();
        let client = CloudTaskClient::new(&url, &tok).unwrap();
        let created = client
            .create_task(
                &crate::collection_task_client::CreateCollectionTaskRequest {
                    project: "g1-real".into(),
                    scene: "bench@1".into(),
                    robot_type: "unitree_g1_23dof_dex1_real".into(),
                    device_id: Some("g1-01".into()),
                    dataflow_template: "g1_xr_teleop_record.yml".into(),
                    target_episodes: 5,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "Real".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec!["head_rgb".into()],
                    atomic_steps: Vec::new(),
                    assignee: None,
                },
                "real-rec-1",
            )
            .unwrap();
        let (bob_client, bob_login) = CloudTaskClient::login_password(
            &url,
            "bob",
            "bob123",
            crate::collection_task_client::CloudEndpointPolicy::default(),
        )
        .unwrap();
        let bob_tok = bob_login.token;
        let claimed = bob_client.claim(&created.task_id, "g1-01", None).unwrap();
        let upload = ureq::post(&format!(
            "{url}/api/v1/datasets/{}/episodes?num_frames=12",
            claimed.dataset_id
        ))
        .set("Authorization", &format!("Bearer {bob_tok}"))
        .send_bytes(b"real-ep-bytes")
        .unwrap();
        assert_eq!(upload.status(), 201);

        ctrl.inject_task(claimed.clone(), Some(url.clone()), Some(bob_tok));
        ctrl.start_reconcile_cloud_records().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while ctrl.reconcile_in_flight.is_some() {
            ctrl.poll(Instant::now());
            assert!(Instant::now() < deadline, "reconcile timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ctrl.reconciled_records.len(), 1);
        assert!(ctrl.reviewer_url().contains(&claimed.dataset_id));
        srv.stop();
    }

    #[test]
    fn emergency_stop_marks_pending_or_unconfirmed_even_before_stop_unconfirmed() {
        let mut ctrl = RealCaptureController::default();
        assert!(!ctrl.has_pending_or_unconfirmed_stop());
        let now = Instant::now();
        let _ = ctrl.emergency_stop(now);
        assert!(!ctrl.facts(now).stop_unconfirmed);
        assert!(ctrl.has_pending_or_unconfirmed_stop());
    }
}
