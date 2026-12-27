//! 1:1 Rust port of `ControllerGestureBridge` and `HapticFeedbackController`.

use crate::unified_orchestration::{CaptureStage, SimVrPose, StartGateStatus, UnifiedOrchSnapshot};
use serde_json::{json, Value};

const DEFAULT_LEFT_ROBOT: [f32; 3] = [0.30, 0.20, 1.00];
const DEFAULT_RIGHT_ROBOT: [f32; 3] = [0.30, -0.20, 1.00];

const GRIP_PRESS: f64 = 0.55;
const GRIP_RELEASE: f64 = 0.45;
const ALIGN_SAFE_M: f64 = 0.10;
const SHORT_MIN_S: f64 = 0.050;
const SHORT_MAX_S: f64 = 0.800;
const REVIEW_SETTLE_S: f64 = 2.000;
const HOLD_DISCARD_S: f64 = 1.000;
const WATCHDOG_S: f64 = 0.500;

const ALIGN_SPAN_M: f64 = 0.30;
const LOCK_IN_INTENSITY: f64 = 0.35;
const LOCK_IN_DURATION_MS: u64 = 30;
const OUT_MIN_INTENSITY: f64 = 0.18;
const OUT_MAX_INTENSITY: f64 = 0.90;
const OUT_MAX_INTERVAL_S: f64 = 0.450;
const OUT_MIN_INTERVAL_S: f64 = 0.110;
const OUT_PULSE_DURATION_MS: u64 = 50;
const REJECT_INTENSITY: f64 = 0.95;
const REJECT_DURATION_MS: u64 = 80;
const REJECT_SECOND_DELAY_S: f64 = 0.140;
const DESK_IDLE_TIMEOUT_S: f64 = 15.0;
const DESK_IDLE_MOVE_EPS_M: f64 = 0.015;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GestureAction {
    Estop,
    RecordToggle,
    StartBlocked,
    MarkStep,
    Calibrate,
    Discard {
        pressed_early: bool,
        press_review_age_ms: u64,
    },
    TrackingLost,
    TrackingOk,
}

#[derive(Clone, Copy, Debug, Default)]
struct SidePair<T> {
    left: T,
    right: T,
}

/// Convert WebXR (+X right, +Y up, -Z forward) delta to robot frame (+X fwd, +Y left, +Z up).
pub fn webxr_to_robot_delta(xr_delta: [f64; 3]) -> [f64; 3] {
    [-xr_delta[2], -xr_delta[0], xr_delta[1]]
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn parse_opt_unit_float(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    if v.is_null() || v.is_boolean() {
        return None;
    }
    let f = v.as_f64()?;
    if !f.is_finite() {
        return None;
    }
    Some(f.clamp(0.0, 1.0))
}

fn valid_pos3(val: Option<&Value>) -> Option<[f64; 3]> {
    let arr = val?.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    let mut out = [0.0; 3];
    for (i, item) in arr.iter().enumerate() {
        if item.is_null() || item.is_boolean() {
            return None;
        }
        let f = item.as_f64()?;
        if !f.is_finite() {
            return None;
        }
        out[i] = f;
    }
    Some(out)
}

fn valid_quat4(val: Option<&Value>) -> Option<[f64; 4]> {
    let arr = val?.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let mut out = [0.0; 4];
    for (i, item) in arr.iter().enumerate() {
        if item.is_null() || item.is_boolean() {
            return None;
        }
        let f = item.as_f64()?;
        if !f.is_finite() {
            return None;
        }
        out[i] = f;
    }
    let norm = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2] + out[3] * out[3]).sqrt();
    if norm < 1e-6 {
        return None;
    }
    Some([out[0] / norm, out[1] / norm, out[2] / norm, out[3] / norm])
}

/// Extract horizontal yaw angle (radians around +Y, WebXR frame) from head payload.
pub fn extract_head_yaw(head: Option<&serde_json::Map<String, Value>>) -> f64 {
    let Some(h) = head else {
        return 0.0;
    };
    if let Some(raw) = h.get("yaw") {
        if !raw.is_null() && !raw.is_boolean() {
            if let Some(y) = raw.as_f64() {
                if y.is_finite() {
                    return y;
                }
            }
        }
    }
    let Some([qx, qy, qz, qw]) = valid_quat4(h.get("quat")) else {
        return 0.0;
    };
    let fx = -2.0 * (qx * qz + qw * qy);
    let fz = 2.0 * (qx * qx + qy * qy) - 1.0;
    if fx * fx + fz * fz > 1e-6 {
        return (-fx).atan2(-fz);
    }
    let rx = 1.0 - 2.0 * (qy * qy + qz * qz);
    let rz = 2.0 * (qx * qz - qw * qy);
    (-rz).atan2(rx)
}

/// Transform a WebXR world hand position into headset-relative horizontal local frame.
pub fn world_to_head_local(hand_pos: [f64; 3], head_pos: [f64; 3], head_yaw: f64) -> [f64; 3] {
    let dx = hand_pos[0] - head_pos[0];
    let dy = hand_pos[1] - head_pos[1];
    let dz = hand_pos[2] - head_pos[2];
    let c = head_yaw.cos();
    let s = head_yaw.sin();
    [c * dx - s * dz, dy, s * dx + c * dz]
}

/// Parking-sensor progressive gamepad haptic engine with lock-in click and 15s desk-idle mute.
pub struct HapticFeedbackController {
    in_safe_zone: SidePair<Option<bool>>,
    last_pulse_s: SidePair<f64>,
    last_pos: SidePair<Option<[f64; 3]>>,
    last_move_s: SidePair<Option<f64>>,
    reject_queue: Vec<(f64, Value)>,
    guidance_until_s: f64,
}

impl Default for HapticFeedbackController {
    fn default() -> Self {
        let mut h = Self {
            in_safe_zone: SidePair { left: None, right: None },
            last_pulse_s: SidePair { left: -1e9, right: -1e9 },
            last_pos: SidePair { left: None, right: None },
            last_move_s: SidePair { left: None, right: None },
            reject_queue: Vec::new(),
            guidance_until_s: -1e9,
        };
        h.reset();
        h
    }
}

impl HapticFeedbackController {
    pub fn reset(&mut self) {
        self.in_safe_zone = SidePair { left: None, right: None };
        self.last_pulse_s = SidePair { left: -1e9, right: -1e9 };
        self.last_pos = SidePair { left: None, right: None };
        self.last_move_s = SidePair { left: None, right: None };
        self.reject_queue.clear();
        self.guidance_until_s = -1e9;
    }

    pub fn compute_out_of_bounds_pulse(err_m: f64) -> (f64, f64) {
        let u = ((err_m - ALIGN_SAFE_M) / ALIGN_SPAN_M).clamp(0.0, 1.0);
        let intensity = round3(OUT_MIN_INTENSITY + (OUT_MAX_INTENSITY - OUT_MIN_INTENSITY) * u);
        let interval_s = OUT_MAX_INTERVAL_S - (OUT_MAX_INTERVAL_S - OUT_MIN_INTERVAL_S) * u;
        (intensity, interval_s)
    }

    pub fn trigger_reject_double_buzz(&mut self, now_s: f64) -> Value {
        self.guidance_until_s = self.guidance_until_s.max(now_s + 5.0);
        self.last_move_s.left = Some(now_s);
        self.last_move_s.right = Some(now_s);
        let msg = json!({
            "type": "haptic",
            "left": { "intensity": REJECT_INTENSITY, "duration_ms": REJECT_DURATION_MS },
            "right": { "intensity": REJECT_INTENSITY, "duration_ms": REJECT_DURATION_MS }
        });
        self.reject_queue
            .push((now_s + REJECT_SECOND_DELAY_S, msg.clone()));
        msg
    }

    pub fn poll_scheduled(&mut self, now_s: f64, allow_reject: bool) -> Option<Value> {
        if !allow_reject {
            self.reject_queue.clear();
            return None;
        }
        if let Some(idx) = self.reject_queue.iter().position(|(due, _)| now_s >= *due) {
            return Some(self.reject_queue.remove(idx).1);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        &mut self,
        now_s: f64,
        capture_stage: &str,
        start_gate: &StartGateStatus,
        left_pos: Option<[f64; 3]>,
        right_pos: Option<[f64; 3]>,
        left_grip_rel: bool,
        right_grip_rel: bool,
        left_trig_rel: bool,
        right_trig_rel: bool,
        estopped: bool,
    ) -> Option<Value> {
        if estopped {
            self.reset();
            return None;
        }
        if let Some(scheduled) = self.poll_scheduled(now_s, capture_stage != "Recording") {
            return Some(scheduled);
        }
        let guidance_active = start_gate.tracking_ok
            && (capture_stage == "ReadyToStart" || now_s <= self.guidance_until_s);
        if !guidance_active {
            self.in_safe_zone = SidePair { left: None, right: None };
            self.last_move_s = SidePair { left: None, right: None };
            return None;
        }

        let mut map = serde_json::Map::new();
        map.insert("type".into(), json!("haptic"));
        for (side_name, pos, err_opt, grip_rel, trig_rel, in_safe_slot, last_pulse, last_pos, last_move) in [
            (
                "left",
                left_pos,
                start_gate.left_err_m.map(f64::from),
                left_grip_rel,
                left_trig_rel,
                &mut self.in_safe_zone.left,
                &mut self.last_pulse_s.left,
                &mut self.last_pos.left,
                &mut self.last_move_s.left,
            ),
            (
                "right",
                right_pos,
                start_gate.right_err_m.map(f64::from),
                right_grip_rel,
                right_trig_rel,
                &mut self.in_safe_zone.right,
                &mut self.last_pulse_s.right,
                &mut self.last_pos.right,
                &mut self.last_move_s.right,
            ),
        ] {
            if let Some(p) = pos {
                let moved = match *last_pos {
                    None => true,
                    Some(prev) => dist3(p, prev) >= DESK_IDLE_MOVE_EPS_M,
                };
                if moved {
                    *last_pos = Some(p);
                    *last_move = Some(now_s);
                }
            }
            let idle_muted = last_move.is_some_and(|m| (now_s - m) > DESK_IDLE_TIMEOUT_S);
            let err_m = err_opt.filter(|e| e.is_finite());
            let in_safe = err_m.is_some_and(|e| e <= ALIGN_SAFE_M + 1e-6) && grip_rel && trig_rel;
            let prev_safe = *in_safe_slot;
            if prev_safe == Some(false) && in_safe {
                map.insert(
                    side_name.into(),
                    json!({ "intensity": LOCK_IN_INTENSITY, "duration_ms": LOCK_IN_DURATION_MS }),
                );
                *in_safe_slot = Some(true);
                continue;
            }
            if in_safe {
                *in_safe_slot = Some(true);
                continue;
            }
            *in_safe_slot = Some(false);
            if idle_muted {
                continue;
            }
            let (intensity, interval_s) = if let Some(e) = err_m.filter(|e| *e > ALIGN_SAFE_M + 1e-6) {
                Self::compute_out_of_bounds_pulse(e)
            } else if !grip_rel || !trig_rel {
                (0.25, 0.400)
            } else {
                continue;
            };
            if now_s - *last_pulse >= interval_s - 1e-9 {
                *last_pulse = now_s;
                map.insert(
                    side_name.into(),
                    json!({ "intensity": intensity, "duration_ms": OUT_PULSE_DURATION_MS }),
                );
            }
        }
        if map.contains_key("left") || map.contains_key("right") {
            Some(Value::Object(map))
        } else {
            None
        }
    }
}

/// Zero-jump relative clutch + official button timing + 10 cm Start Alignment Gate for PICO 4.
pub struct ControllerGestureBridge {
    scale: f64,
    last_frame_s: Option<f64>,
    active: bool,
    grip_held: SidePair<bool>,
    raw_grip: SidePair<f64>,
    raw_trigger: SidePair<f64>,
    xr_anchor: SidePair<Option<[f64; 3]>>,
    xr_anchor_yaw: SidePair<f64>,
    robot_anchor: SidePair<[f64; 3]>,
    robot_current: SidePair<[f64; 3]>,
    gripper: SidePair<f64>,
    prev_left_x: bool,
    left_y_down_s: Option<f64>,
    left_y_armed: bool,
    right_a_down_s: Option<f64>,
    right_a_armed: bool,
    right_b_down_s: Option<f64>,
    right_b_fired: bool,
    right_b_rejected_early: bool,
    review_episode_uuid: Option<String>,
    review_entered_s: Option<f64>,
    synced_home_seq: u64,
    studio_home_seq: u64,
    synced_cal_seq: u64,
    pending_ref_capture: bool,
    ref_local: SidePair<Option<[f64; 3]>>,
    last_local: SidePair<Option<[f64; 3]>>,
    last_world: SidePair<Option<[f64; 3]>>,
    pub haptics: HapticFeedbackController,
    pub last_haptic: Option<Value>,
    pub latest_start_gate: StartGateStatus,
    pub last_input_degraded: bool,
    studio_tracking_lost: bool,
    tracking_ok_pending: bool,
}

impl Default for ControllerGestureBridge {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl ControllerGestureBridge {
    pub fn new(scale: f64) -> Self {
        let dl = DEFAULT_LEFT_ROBOT.map(f64::from);
        let dr = DEFAULT_RIGHT_ROBOT.map(f64::from);
        Self {
            scale,
            last_frame_s: None,
            active: false,
            grip_held: SidePair { left: false, right: false },
            raw_grip: SidePair { left: 0.0, right: 0.0 },
            raw_trigger: SidePair { left: 0.0, right: 0.0 },
            xr_anchor: SidePair { left: None, right: None },
            xr_anchor_yaw: SidePair { left: 0.0, right: 0.0 },
            robot_anchor: SidePair { left: dl, right: dr },
            robot_current: SidePair { left: dl, right: dr },
            gripper: SidePair { left: 0.0, right: 0.0 },
            prev_left_x: false,
            left_y_down_s: None,
            left_y_armed: true,
            right_a_down_s: None,
            right_a_armed: true,
            right_b_down_s: None,
            right_b_fired: false,
            right_b_rejected_early: false,
            review_episode_uuid: None,
            review_entered_s: None,
            synced_home_seq: 0,
            studio_home_seq: 0,
            synced_cal_seq: 0,
            pending_ref_capture: false,
            ref_local: SidePair { left: None, right: None },
            last_local: SidePair { left: None, right: None },
            last_world: SidePair { left: None, right: None },
            haptics: HapticFeedbackController::default(),
            last_haptic: None,
            latest_start_gate: StartGateStatus {
                ready: false,
                grip_released: true,
                trigger_released: true,
                robot_homed: false,
                tracking_ok: false,
                block_reason: Some("TRACKING_NOT_OK".into()),
                ..StartGateStatus::default()
            },
            last_input_degraded: false,
            studio_tracking_lost: false,
            tracking_ok_pending: false,
        }
    }

    pub fn synced_home_seq(&self) -> u64 {
        self.synced_home_seq
    }

    fn current_pose(&self) -> SimVrPose {
        SimVrPose {
            left_xyz: self.robot_current.left.map(|v| v as f32),
            left_gripper: self.gripper.left as f32,
            left_grip_held: self.grip_held.left,
            right_xyz: self.robot_current.right.map(|v| v as f32),
            right_gripper: self.gripper.right as f32,
            right_grip_held: self.grip_held.right,
            ..SimVrPose::default()
        }
    }

    pub fn sync_home_pose(&mut self, home_seq: u64) -> SimVrPose {
        let dl = DEFAULT_LEFT_ROBOT.map(f64::from);
        let dr = DEFAULT_RIGHT_ROBOT.map(f64::from);
        self.robot_current = SidePair { left: dl, right: dr };
        self.robot_anchor = SidePair { left: dl, right: dr };
        self.xr_anchor = SidePair { left: None, right: None };
        self.xr_anchor_yaw = SidePair { left: 0.0, right: 0.0 };
        self.grip_held = SidePair { left: false, right: false };
        self.gripper = SidePair { left: 0.0, right: 0.0 };
        self.synced_home_seq = self.synced_home_seq.max(home_seq);
        self.studio_home_seq = self.studio_home_seq.max(home_seq);
        self.current_pose()
    }

    pub fn calibrate_reference(
        &mut self,
        left_local: Option<[f64; 3]>,
        right_local: Option<[f64; 3]>,
    ) -> bool {
        let (Some(l), Some(r)) = (left_local, right_local) else {
            return false;
        };
        self.ref_local = SidePair {
            left: Some(l),
            right: Some(r),
        };
        self.pending_ref_capture = false;
        true
    }

    pub fn observe_studio_state(&mut self, snap: &UnifiedOrchSnapshot) -> bool {
        let mut homed = false;
        if snap.home_seq > 0 {
            if snap.home_seq < self.synced_home_seq {
                self.synced_home_seq = 0;
            }
            if snap.home_seq > self.synced_home_seq {
                self.sync_home_pose(snap.home_seq);
                homed = true;
            }
            self.studio_home_seq = snap.home_seq;
        }
        let is_lost = snap.vr_pose.tracking_state != dorobot_studio_core::guided_session::TrackingState::Ok;
        self.studio_tracking_lost = is_lost;
        self.tracking_ok_pending = false;

        if !snap.vr_pose.calibrated {
            self.ref_local = SidePair { left: None, right: None };
            self.pending_ref_capture = false;
        } else if snap.vr_pose.calibration_seq > self.synced_cal_seq {
            self.synced_cal_seq = snap.vr_pose.calibration_seq;
            if self.last_local.left.is_some() && self.last_local.right.is_some() {
                self.calibrate_reference(self.last_local.left, self.last_local.right);
            } else {
                self.pending_ref_capture = true;
            }
        }
        homed
    }

    pub fn compute_start_gate(
        &self,
        calibrated: bool,
        estopped: bool,
        studio_home_seq: Option<u64>,
    ) -> StartGateStatus {
        let eff_home_seq = studio_home_seq.unwrap_or(self.studio_home_seq);
        let tracking_ok = self.active
            && !estopped
            && !self.last_input_degraded
            && self.last_local.left.is_some()
            && self.last_local.right.is_some();
        let robot_homed = eff_home_seq > 0 && self.synced_home_seq >= eff_home_seq;
        let grip_released = !self.grip_held.left
            && !self.grip_held.right
            && self.raw_grip.left <= 0.10
            && self.raw_grip.right <= 0.10;
        let trigger_released = self.raw_trigger.left <= 0.10 && self.raw_trigger.right <= 0.10;

        let calc = |cur: Option<[f64; 3]>, rf: Option<[f64; 3]>| -> (Option<[f64; 3]>, Option<f64>) {
            let (Some(c), Some(r)) = (cur, rf) else {
                return (None, None);
            };
            let dx = c[0] - r[0];
            let dy = c[1] - r[1];
            let dz = c[2] - r[2];
            let err = round4((dx * dx + dy * dy + dz * dz).sqrt());
            (Some([round4(dx), round4(dy), round4(dz)]), Some(err))
        };
        let (left_delta_local, left_err_m) = calc(self.last_local.left, self.ref_local.left);
        let (right_delta_local, right_err_m) = calc(self.last_local.right, self.ref_local.right);

        let left_ok = left_err_m.is_some_and(|e| f64::from(e) <= ALIGN_SAFE_M + 1e-6);
        let right_ok = right_err_m.is_some_and(|e| f64::from(e) <= ALIGN_SAFE_M + 1e-6);
        let block_reason = if estopped {
            Some("ESTOP_LATCHED")
        } else if !tracking_ok {
            Some("TRACKING_NOT_OK")
        } else if !robot_homed {
            Some("ROBOT_NOT_HOMED")
        } else if !grip_released {
            Some("RELEASE_GRIP")
        } else if !trigger_released {
            Some("RELEASE_TRIGGER")
        } else if !calibrated || self.ref_local.left.is_none() || self.ref_local.right.is_none() {
            Some("XR_NOT_CALIBRATED")
        } else if !left_ok && !right_ok {
            Some("BOTH_HANDS_OUT_OF_RANGE")
        } else if !left_ok {
            Some("LEFT_HAND_OUT_OF_RANGE")
        } else if !right_ok {
            Some("RIGHT_HAND_OUT_OF_RANGE")
        } else {
            None
        };

        StartGateStatus {
            ready: block_reason.is_none(),
            left_err_m,
            right_err_m,
            left_delta_local,
            right_delta_local,
            grip_released,
            trigger_released,
            robot_homed,
            tracking_ok,
            block_reason: block_reason.map(str::to_string),
        }
    }

    pub fn reset_session(&mut self) -> SimVrPose {
        self.active = false;
        self.last_frame_s = None;
        self.grip_held = SidePair { left: false, right: false };
        self.raw_grip = SidePair { left: 0.0, right: 0.0 };
        self.raw_trigger = SidePair { left: 0.0, right: 0.0 };
        self.xr_anchor = SidePair { left: None, right: None };
        self.xr_anchor_yaw = SidePair { left: 0.0, right: 0.0 };
        self.last_local = SidePair { left: None, right: None };
        self.last_world = SidePair { left: None, right: None };
        self.right_a_down_s = None;
        self.right_a_armed = true;
        self.right_b_down_s = None;
        self.right_b_fired = false;
        self.right_b_rejected_early = false;
        self.left_y_down_s = None;
        self.left_y_armed = true;
        self.review_episode_uuid = None;
        self.review_entered_s = None;
        self.prev_left_x = false;
        self.haptics.reset();
        self.last_haptic = None;
        self.latest_start_gate = self.compute_start_gate(false, false, None);
        self.current_pose()
    }

    pub fn latch_estop(&mut self) -> SimVrPose {
        self.grip_held = SidePair { left: false, right: false };
        self.xr_anchor = SidePair { left: None, right: None };
        self.xr_anchor_yaw = SidePair { left: 0.0, right: 0.0 };
        self.right_a_down_s = None;
        self.right_a_armed = false;
        self.right_b_down_s = None;
        self.right_b_fired = false;
        self.right_b_rejected_early = false;
        self.left_y_down_s = None;
        self.left_y_armed = false;
        self.haptics.reset();
        self.last_haptic = None;
        self.latest_start_gate = self.compute_start_gate(false, true, None);
        self.current_pose()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn process_frame(
        &mut self,
        frame: &Value,
        now_s: f64,
        guided_state: &str,
        episode_uuid: &str,
        review_settle_remaining_ms: u64,
        capture_stage: Option<CaptureStage>,
        calibrated: bool,
        estopped: bool,
        enforce_start_gate: bool,
    ) -> (SimVrPose, Vec<GestureAction>) {
        let mut actions = Vec::new();
        self.last_input_degraded = false;
        self.last_haptic = None;

        let head = frame.get("head").and_then(Value::as_object);
        let head_pos = head
            .and_then(|h| valid_pos3(h.get("pos")))
            .unwrap_or([0.0, 0.0, 0.0]);
        let head_yaw = extract_head_yaw(head);

        let left = frame.get("left").and_then(Value::as_object);
        let right = frame.get("right").and_then(Value::as_object);

        // Left X (button index 4 on left WebXR gamepad): immediate rising-edge E-STOP preempts ALL motion.
        let left_x = left
            .and_then(|m| m.get("a"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if left_x && !self.prev_left_x {
            self.prev_left_x = true;
            return (self.latch_estop(), vec![GestureAction::Estop]);
        }
        self.prev_left_x = left_x;

        let mut any_valid_hand = false;
        for (is_left, ctrl) in [(true, left), (false, right)] {
            let (raw_grip, raw_trig, grip_held, xr_anchor, xr_anchor_yaw, robot_anchor, robot_current, gripper, last_world, last_local) =
                if is_left {
                    (
                        &mut self.raw_grip.left,
                        &mut self.raw_trigger.left,
                        &mut self.grip_held.left,
                        &mut self.xr_anchor.left,
                        &mut self.xr_anchor_yaw.left,
                        &mut self.robot_anchor.left,
                        &mut self.robot_current.left,
                        &mut self.gripper.left,
                        &mut self.last_world.left,
                        &mut self.last_local.left,
                    )
                } else {
                    (
                        &mut self.raw_grip.right,
                        &mut self.raw_trigger.right,
                        &mut self.grip_held.right,
                        &mut self.xr_anchor.right,
                        &mut self.xr_anchor_yaw.right,
                        &mut self.robot_anchor.right,
                        &mut self.robot_current.right,
                        &mut self.gripper.right,
                        &mut self.last_world.right,
                        &mut self.last_local.right,
                    )
                };
            let Some(m) = ctrl else {
                *grip_held = false;
                *xr_anchor = None;
                *last_local = None;
                *last_world = None;
                continue;
            };
            let grip_val = parse_opt_unit_float(m.get("grip"));
            let trigger_val = parse_opt_unit_float(m.get("trigger"));
            let pos = valid_pos3(m.get("pos"));
            let (Some(gv), Some(p)) = (grip_val, pos) else {
                if m.contains_key("grip") || m.contains_key("pos") {
                    self.last_input_degraded = true;
                }
                *grip_held = false;
                *xr_anchor = None;
                *last_local = None;
                *last_world = None;
                continue;
            };

            any_valid_hand = true;
            *raw_grip = gv;
            *raw_trig = trigger_val.unwrap_or(0.0);
            *last_world = Some(p);
            *last_local = Some(world_to_head_local(p, head_pos, head_yaw));

            let was_held = *grip_held;
            let is_held = if was_held {
                gv >= GRIP_RELEASE
            } else {
                gv >= GRIP_PRESS
            };
            *grip_held = is_held;

            if is_held && !was_held {
                *xr_anchor = Some(p);
                *xr_anchor_yaw = head_yaw;
                *robot_anchor = *robot_current;
            } else if is_held && was_held {
                if let Some(a) = *xr_anchor {
                    let local_delta = world_to_head_local(p, a, *xr_anchor_yaw);
                    let d = webxr_to_robot_delta(local_delta);
                    *robot_current = [
                        round4((robot_anchor[0] + d[0] * self.scale).clamp(0.15, 0.55)),
                        round4((robot_anchor[1] + d[1] * self.scale).clamp(-0.45, 0.45)),
                        round4((robot_anchor[2] + d[2] * self.scale).clamp(0.65, 1.35)),
                    ];
                }
            } else {
                *xr_anchor = None;
                *xr_anchor_yaw = 0.0;
            }

            if is_held {
                if let Some(tv) = trigger_val {
                    *gripper = round4(tv);
                }
            }
        }

        if any_valid_hand {
            self.last_frame_s = Some(now_s);
            self.active = true;
        }

        if self.studio_tracking_lost
            && !self.tracking_ok_pending
            && !estopped
            && !self.last_input_degraded
            && self.last_local.left.is_some()
            && self.last_local.right.is_some()
        {
            self.tracking_ok_pending = true;
            actions.push(GestureAction::TrackingOk);
        }

        if self.pending_ref_capture && self.last_local.left.is_some() && self.last_local.right.is_some()
        {
            self.calibrate_reference(self.last_local.left, self.last_local.right);
        }

        let eff_stage = match capture_stage {
            Some(CaptureStage::ReadyToStart) => "ReadyToStart",
            Some(CaptureStage::Recording) => "Recording",
            Some(CaptureStage::ReviewReady) => "ReviewReady",
            Some(CaptureStage::Uploaded) => "Uploaded",
            Some(CaptureStage::Stopping) => "Stopping",
            Some(CaptureStage::Uploading) => "Uploading",
            Some(CaptureStage::Error) => "Error",
            Some(CaptureStage::Idle) | None => guided_state,
        };

        // Left Y (button index 5): short press 50..800 ms.
        let left_y = left
            .and_then(|m| m.get("b"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !left_y && self.left_y_down_s.is_none() {
            self.left_y_armed = true;
        }
        if left_y && self.left_y_down_s.is_none() && self.left_y_armed {
            self.left_y_down_s = Some(now_s);
        } else if !left_y {
            if let Some(down) = self.left_y_down_s.take() {
                let dur = now_s - down;
                if (SHORT_MIN_S..=SHORT_MAX_S).contains(&dur) {
                    if guided_state == "Recording" {
                        actions.push(GestureAction::MarkStep);
                    } else if matches!(eff_stage, "Idle" | "ReadyToStart" | "Uploaded") {
                        let both_grips_rel = !self.grip_held.left
                            && !self.grip_held.right
                            && self.raw_grip.left <= 0.10
                            && self.raw_grip.right <= 0.10;
                        if both_grips_rel
                            && self.calibrate_reference(self.last_local.left, self.last_local.right)
                        {
                            actions.push(GestureAction::Calibrate);
                        }
                    }
                }
            }
        }

        // Track ReviewReady settle window keyed by episode_uuid.
        if guided_state == "ReviewReady" {
            if self.review_entered_s.is_none()
                || self.review_episode_uuid.as_deref() != Some(episode_uuid)
            {
                self.review_entered_s = Some(now_s);
                self.review_episode_uuid = Some(episode_uuid.to_string());
                self.right_b_down_s = None;
                self.right_b_rejected_early = false;
            }
        } else {
            self.review_entered_s = None;
            self.review_episode_uuid = None;
            self.right_b_down_s = None;
            self.right_b_rejected_early = false;
        }

        // Right A (short 50..800 ms) & Right B (1s hold after 2s settle) with chord cancel.
        let right_a = right
            .and_then(|m| m.get("a"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let right_b = right
            .and_then(|m| m.get("b"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if right_a && right_b {
            self.right_a_down_s = None;
            self.right_a_armed = false;
            self.right_b_down_s = None;
            self.right_b_fired = true;
            self.right_b_rejected_early = false;
        } else {
            if !right_a && self.right_a_down_s.is_none() {
                self.right_a_armed = true;
            }
            if right_a && self.right_a_down_s.is_none() && self.right_a_armed {
                self.right_a_down_s = Some(now_s);
            } else if !right_a {
                if let Some(down) = self.right_a_down_s.take() {
                    let dur = now_s - down;
                    if (SHORT_MIN_S..=SHORT_MAX_S).contains(&dur) {
                        actions.push(GestureAction::RecordToggle);
                    }
                }
            }

            if right_b {
                if guided_state == "ReviewReady" {
                    if self.right_b_down_s.is_none()
                        && !self.right_b_fired
                        && !self.right_b_rejected_early
                    {
                        let review_age_s =
                            self.review_entered_s.map_or(0.0, |t| (now_s - t).max(0.0));
                        if review_settle_remaining_ms > 0 || review_age_s < REVIEW_SETTLE_S {
                            self.right_b_rejected_early = true;
                            let age_ms = (review_age_s * 1000.0).round() as u64;
                            actions.push(GestureAction::Discard {
                                pressed_early: true,
                                press_review_age_ms: age_ms,
                            });
                        } else {
                            self.right_b_down_s = Some(now_s);
                        }
                    } else if let Some(down) = self.right_b_down_s {
                        if !self.right_b_fired
                            && !self.right_b_rejected_early
                            && (now_s - down) >= HOLD_DISCARD_S
                        {
                            self.right_b_fired = true;
                            let age_ms = (down - self.review_entered_s.unwrap_or(down))
                                .max(0.0)
                                .mul_add(1000.0, 0.0)
                                .round() as u64;
                            actions.push(GestureAction::Discard {
                                pressed_early: false,
                                press_review_age_ms: age_ms,
                            });
                        }
                    }
                } else {
                    self.right_b_down_s = None;
                }
            } else {
                self.right_b_down_s = None;
                self.right_b_fired = false;
                self.right_b_rejected_early = false;
            }
        }

        let did_cal = actions.iter().any(|a| matches!(a, GestureAction::Calibrate));
        self.latest_start_gate = self.compute_start_gate(calibrated || did_cal, estopped, None);

        let mut blocked_start = false;
        if enforce_start_gate
            && actions.iter().any(|a| matches!(a, GestureAction::RecordToggle))
            && matches!(eff_stage, "Idle" | "ReadyToStart" | "Uploaded")
            && !self.latest_start_gate.ready
        {
            actions.retain(|a| !matches!(a, GestureAction::RecordToggle));
            actions.push(GestureAction::StartBlocked);
            blocked_start = true;
        }

        self.last_haptic = if blocked_start {
            Some(self.haptics.trigger_reject_double_buzz(now_s))
        } else {
            self.haptics.evaluate(
                now_s,
                eff_stage,
                &self.latest_start_gate,
                self.last_world.left,
                self.last_world.right,
                !self.grip_held.left && self.raw_grip.left <= 0.10,
                !self.grip_held.right && self.raw_grip.right <= 0.10,
                self.raw_trigger.left <= 0.10,
                self.raw_trigger.right <= 0.10,
                estopped,
            )
        };

        (self.current_pose(), actions)
    }

    pub fn check_timeout(&mut self, now_s: f64) -> Option<(SimVrPose, GestureAction)> {
        if !self.active {
            return None;
        }
        let last = self.last_frame_s?;
        if now_s - last <= WATCHDOG_S {
            return None;
        }
        let pose = self.reset_session();
        self.studio_tracking_lost = true;
        self.tracking_ok_pending = false;
        Some((pose, GestureAction::TrackingLost))
    }
}
