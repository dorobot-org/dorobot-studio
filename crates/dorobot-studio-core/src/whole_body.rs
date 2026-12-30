//! G22 / G23 / G24 — Whole-body capability support contract, C3 stillness handoff guard,
//! hierarchical navigation -> locomotion RL `cmd_vel` bridge, process-global host E-STOP latch,
//! and standalone `dorobot-octos-runtime` binary probe.

use crate::api::robotics::RobotContract;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub const STILLNESS_MIN_WINDOW_NS: u64 = 200 * 1_000_000;
pub const STILLNESS_MIN_SAMPLES: usize = 11;
pub const STILLNESS_MAX_GAP_NS: u64 = 40 * 1_000_000;
pub const STILLNESS_MAX_JOINT_DELTA_RAD: f64 = 0.015;

pub const WHOLE_BODY_G1_PROFILES: &[&str] = &[
    "zealot-g1-walk23",
    "zealot-g1-stand23",
    "zealot-g1-walk23-straight",
    "unitree_g1_23dof_dex1",
    "unitree_g1_23dof_dex1_real",
    "g1_nav_v2",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySlot {
    Locomotion,
    Navigation,
    Manipulation,
}

impl CapabilitySlot {
    pub const fn as_source_kind(self) -> &'static str {
        match self {
            Self::Locomotion => "locomotion",
            Self::Navigation => "nav_goal",
            Self::Manipulation => "vla_policy",
        }
    }

    pub const fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Locomotion, true) => "走路 RL (Locomotion)",
            (Self::Locomotion, false) => "Locomotion RL",
            (Self::Navigation, true) => "定位导航 (Navigation)",
            (Self::Navigation, false) => "Navigation",
            (Self::Manipulation, true) => "双臂抓取 (Manipulation)",
            (Self::Manipulation, false) => "Manipulation",
        }
    }

    pub const fn is_mobile_domain(self) -> bool {
        matches!(self, Self::Locomotion | Self::Navigation)
    }

    pub fn infer_from_profile_or_name(profile_id: &str, name: &str) -> Self {
        let p = profile_id.to_ascii_lowercase();
        let n = name.to_ascii_lowercase();
        if p.contains("walk") || p.contains("stand") || n.contains("walk") || n.contains("locomotion")
            || n.contains("行走") || n.contains("走路")
        {
            Self::Locomotion
        } else if p.contains("nav")
            || n.contains("nav")
            || n.contains("slam")
            || n.contains("导航")
        {
            Self::Navigation
        } else {
            Self::Manipulation
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WholeBodySupportContract {
    pub robot_family: String,
    pub slots: BTreeMap<CapabilitySlot, String>,
}

impl WholeBodySupportContract {
    pub fn unitree_g1_whole_body() -> Self {
        let mut slots = BTreeMap::new();
        slots.insert(CapabilitySlot::Locomotion, "zealot-g1-walk23".into());
        slots.insert(CapabilitySlot::Navigation, "g1_nav_v2".into());
        slots.insert(CapabilitySlot::Manipulation, "unitree_g1_23dof_dex1".into());
        Self {
            robot_family: "unitree_g1_23dof".into(),
            slots,
        }
    }

    pub fn supports_any_slot(&self, profile_id: &str) -> bool {
        self.slots.values().any(|p| p == profile_id)
            || (self.robot_family == "unitree_g1_23dof"
                && WHOLE_BODY_G1_PROFILES.contains(&profile_id))
    }

    pub fn supports_profile(&self, slot: CapabilitySlot, profile_id: &str) -> bool {
        match self.slots.get(&slot) {
            Some(expected) if expected == profile_id => true,
            _ => {
                self.robot_family == "unitree_g1_23dof"
                    && matches!(slot, CapabilitySlot::Locomotion | CapabilitySlot::Manipulation)
                    && WHOLE_BODY_G1_PROFILES.contains(&profile_id)
            }
        }
    }
}

/// Allow heterogeneous G1 23-DoF whole-body profiles (floating-base locomotion RL + navigation +
/// fixed-base bimanual grasping) to share a single robot assembly while blocking cross-family mixes.
pub fn contracts_compatible_for_whole_body(a: &RobotContract, b: &RobotContract) -> bool {
    if a == b {
        return true;
    }
    if a.robot_profile == b.robot_profile {
        return false;
    }
    let contract = WholeBodySupportContract::unitree_g1_whole_body();
    if !contract.supports_any_slot(&a.robot_profile)
        || !contract.supports_any_slot(&b.robot_profile)
    {
        return false;
    }
    CapabilitySlot::infer_from_profile_or_name(&a.robot_profile, "")
        != CapabilitySlot::infer_from_profile_or_name(&b.robot_profile, "")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StillnessSample {
    pub timestamp_ns: u64,
    pub joint_positions: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffError {
    HotSwapForbidden {
        active: CapabilitySlot,
        requested: CapabilitySlot,
    },
    StopUnverified(String),
    NotStill(String),
}

impl std::fmt::Display for HandoffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HotSwapForbidden { active, requested } => write!(
                f,
                "Hot-swap forbidden from {active:?} to {requested:?}; release lease and verify C3 stillness first"
            ),
            Self::StopUnverified(msg) => write!(f, "STOP_UNVERIFIED: {msg}"),
            Self::NotStill(msg) => write!(f, "source_handoff_not_still: {msg}"),
        }
    }
}

impl std::error::Error for HandoffError {}

pub fn check_stillness_samples(
    samples: &[StillnessSample],
    now_ns: u64,
    since_ns: Option<u64>,
) -> Result<(), HandoffError> {
    check_stillness_samples_with_expected_joints(samples, now_ns, since_ns, None)
}

pub fn check_stillness_samples_with_expected_joints(
    samples: &[StillnessSample],
    now_ns: u64,
    since_ns: Option<u64>,
    expected_joints: Option<usize>,
) -> Result<(), HandoffError> {
    let filtered: Vec<&StillnessSample> = samples
        .iter()
        .filter(|s| s.timestamp_ns <= now_ns && since_ns.is_none_or(|t| s.timestamp_ns > t))
        .collect();
    let Some(last) = filtered.last() else {
        return Err(HandoffError::StopUnverified(
            "no fresh joint_state samples after stop request".into(),
        ));
    };
    if now_ns.saturating_sub(last.timestamp_ns) > STILLNESS_MAX_GAP_NS {
        return Err(HandoffError::StopUnverified(
            "latest joint_state sample is stale (>40ms)".into(),
        ));
    }
    if filtered.len() < STILLNESS_MIN_SAMPLES {
        return Err(HandoffError::NotStill(format!(
            "need at least {STILLNESS_MIN_SAMPLES} samples, got {}",
            filtered.len()
        )));
    }
    let first = filtered[0];
    if last.timestamp_ns.saturating_sub(first.timestamp_ns) < STILLNESS_MIN_WINDOW_NS {
        return Err(HandoffError::NotStill(
            "stationary window shorter than 200ms".into(),
        ));
    }
    for pair in filtered.windows(2) {
        if pair[1].timestamp_ns.saturating_sub(pair[0].timestamp_ns) > STILLNESS_MAX_GAP_NS {
            return Err(HandoffError::StopUnverified(
                "joint_state gap exceeded 40ms inside stillness window".into(),
            ));
        }
    }
    if first.joint_positions.is_empty() {
        return Err(HandoffError::StopUnverified(
            "empty joint_positions vector in stillness window".into(),
        ));
    }
    if let Some(expected) = expected_joints {
        if expected == 0 || first.joint_positions.len() != expected {
            return Err(HandoffError::StopUnverified(format!(
                "joint_positions dimension mismatch: expected {expected}, got {}",
                first.joint_positions.len()
            )));
        }
    }
    for s in &filtered {
        if s.joint_positions.is_empty()
            || s.joint_positions.len() != first.joint_positions.len()
            || !s.joint_positions.iter().all(|v| v.is_finite())
        {
            return Err(HandoffError::StopUnverified(
                "empty, non-finite or mismatched joint_state vector".into(),
            ));
        }
        let max_delta = s
            .joint_positions
            .iter()
            .zip(first.joint_positions.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f64, f64::max);
        if max_delta > STILLNESS_MAX_JOINT_DELTA_RAD {
            return Err(HandoffError::NotStill(format!(
                "joint drift {max_delta:.4} rad exceeds {STILLNESS_MAX_JOINT_DELTA_RAD:.3} rad"
            )));
        }
    }
    Ok(())
}

/// Single-lease atomic handoff guard across `Locomotion`, `Navigation`, and `Manipulation`.
#[derive(Clone, Debug, Default)]
pub struct CapabilityHandoffGuard {
    active_slot: Option<CapabilitySlot>,
    last_slot: Option<CapabilitySlot>,
    stop_requested_ns: Option<u64>,
}

impl CapabilityHandoffGuard {
    pub fn active_slot(&self) -> Option<CapabilitySlot> {
        self.active_slot
    }

    pub fn release_slot(&mut self, now_ns: u64) {
        if let Some(slot) = self.active_slot.take() {
            self.last_slot = Some(slot);
            self.stop_requested_ns = Some(now_ns);
        }
    }

    pub fn acquire_slot(
        &mut self,
        requested: CapabilitySlot,
        samples: &[StillnessSample],
        now_ns: u64,
    ) -> Result<(), HandoffError> {
        self.acquire_slot_with_expected_joints(requested, samples, now_ns, None)
    }

    pub fn acquire_slot_with_expected_joints(
        &mut self,
        requested: CapabilitySlot,
        samples: &[StillnessSample],
        now_ns: u64,
        expected_joints: Option<usize>,
    ) -> Result<(), HandoffError> {
        if let Some(active) = self.active_slot {
            if active == requested {
                return Ok(());
            }
            return Err(HandoffError::HotSwapForbidden { active, requested });
        }
        if let Some(prev) = self.last_slot {
            if prev.is_mobile_domain() != requested.is_mobile_domain() {
                check_stillness_samples_with_expected_joints(
                    samples,
                    now_ns,
                    self.stop_requested_ns,
                    expected_joints,
                )?;
            }
        }
        self.active_slot = Some(requested);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NavCmdVel {
    pub vx_mps: f64,
    pub vy_mps: f64,
    pub wz_radps: f64,
}

fn wrap_angle_rad(mut angle: f64) -> f64 {
    while angle > std::f64::consts::PI {
        angle -= 2.0 * std::f64::consts::PI;
    }
    while angle < -std::f64::consts::PI {
        angle += 2.0 * std::f64::consts::PI;
    }
    angle
}

/// Bridge navigation waypoint error into bounded `zealot-g1-walk23` locomotion RL velocity input.
pub fn compute_nav_to_locomotion_cmd_vel(
    current_xy_yaw: [f64; 3],
    goal_xy_yaw: [f64; 3],
    max_v: f64,
    max_w: f64,
) -> (NavCmdVel, bool) {
    let dx = goal_xy_yaw[0] - current_xy_yaw[0];
    let dy = goal_xy_yaw[1] - current_xy_yaw[1];
    let dist = dx.hypot(dy);
    let yaw_err = wrap_angle_rad(goal_xy_yaw[2] - current_xy_yaw[2]);
    let v_lim = max_v.abs().min(0.6);
    let w_lim = max_w.abs().min(0.8);
    if dist < 0.08 && yaw_err.abs() < 0.10 {
        return (
            NavCmdVel {
                vx_mps: 0.0,
                vy_mps: 0.0,
                wz_radps: 0.0,
            },
            true,
        );
    }
    let cos_y = current_xy_yaw[2].cos();
    let sin_y = current_xy_yaw[2].sin();
    let local_x = cos_y * dx + sin_y * dy;
    let local_y = -sin_y * dx + cos_y * dy;
    let vx = (local_x * 0.8).clamp(-v_lim, v_lim);
    let vy = (local_y * 0.6).clamp(-v_lim * 0.5, v_lim * 0.5);
    let heading_err = if dist >= 0.08 {
        wrap_angle_rad(dy.atan2(dx) - current_xy_yaw[2])
    } else {
        yaw_err
    };
    let wz = (heading_err * 1.2).clamp(-w_lim, w_lim);
    (
        NavCmdVel {
            vx_mps: vx,
            vy_mps: vy,
            wz_radps: wz,
        },
        false,
    )
}

struct HostEstopState {
    latched: bool,
    epoch: u64,
    clear_epoch: u64,
    reason: String,
}

static HOST_ESTOP: Mutex<HostEstopState> = Mutex::new(HostEstopState {
    latched: false,
    epoch: 0,
    clear_epoch: 0,
    reason: String::new(),
});
static HOST_MODAL_OPEN: AtomicBool = AtomicBool::new(false);

pub fn set_host_modal_open(open: bool) {
    HOST_MODAL_OPEN.store(open, Ordering::SeqCst);
}

pub fn is_host_modal_open() -> bool {
    HOST_MODAL_OPEN.load(Ordering::SeqCst)
}

pub fn trigger_host_estop(reason: &str) -> u64 {
    let mut g = HOST_ESTOP.lock().unwrap_or_else(|e| e.into_inner());
    g.latched = true;
    g.epoch = g.epoch.saturating_add(1);
    g.reason = reason.to_string();
    g.epoch
}

pub fn clear_host_estop() {
    let mut g = HOST_ESTOP.lock().unwrap_or_else(|e| e.into_inner());
    g.latched = false;
    g.clear_epoch = g.clear_epoch.saturating_add(1);
}

/// Atomically clear the global host E-STOP latch ONLY if it is currently latched
/// and its epoch still equals `expected_epoch`. Returns `true` iff cleared.
pub fn clear_host_estop_if_epoch(expected_epoch: u64) -> bool {
    let mut g = HOST_ESTOP.lock().unwrap_or_else(|e| e.into_inner());
    if g.latched && g.epoch == expected_epoch {
        g.latched = false;
        g.clear_epoch = g.clear_epoch.saturating_add(1);
        true
    } else {
        false
    }
}

pub fn is_host_estop_latched() -> bool {
    HOST_ESTOP.lock().unwrap_or_else(|e| e.into_inner()).latched
}

pub fn host_estop_epoch() -> u64 {
    HOST_ESTOP.lock().unwrap_or_else(|e| e.into_inner()).epoch
}

pub fn host_estop_clear_epoch() -> u64 {
    HOST_ESTOP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_epoch
}

pub fn host_estop_reason() -> String {
    HOST_ESTOP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reason
        .clone()
}

pub const OCTOS_BUILD_COMMAND: &str =
    "cargo build --manifest-path crates/dorobot-octos-runtime/Cargo.toml --release --target-dir target/octos";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OctosRuntimeStatus {
    pub available: bool,
    pub binary_path: PathBuf,
    pub build_command: String,
}

pub fn probe_octos_runtime(project_root: &Path) -> OctosRuntimeStatus {
    if let Some(env_bin) = std::env::var_os("DOROBOT_OCTOS_RUNTIME_BIN") {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return OctosRuntimeStatus {
                available: true,
                binary_path: p,
                build_command: OCTOS_BUILD_COMMAND.into(),
            };
        }
    }
    let exe = if cfg!(windows) {
        "dorobot-octos-runtime.exe"
    } else {
        "dorobot-octos-runtime"
    };
    let path = project_root
        .join("target")
        .join("octos")
        .join("release")
        .join(exe);
    OctosRuntimeStatus {
        available: path.is_file(),
        binary_path: path,
        build_command: OCTOS_BUILD_COMMAND.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::robotics::BaseMode;

    fn mk_contract(profile: &str, base_mode: BaseMode) -> RobotContract {
        RobotContract {
            robot_profile: profile.into(),
            base_mode,
            action_schema: "v1".into(),
            observation_schema: "v1".into(),
            physics_profile: "default".into(),
            sensor_profile: "default".into(),
        }
    }

    fn stationary_samples(start_ns: u64, count: usize, step_ns: u64, drift: f64) -> Vec<StillnessSample> {
        (0..count)
            .map(|i| StillnessSample {
                timestamp_ns: start_ns + (i as u64) * step_ns,
                joint_positions: vec![if i % 2 == 0 { 0.0 } else { drift }, 0.25],
            })
            .collect()
    }

    #[test]
    fn whole_body_contract_allows_g1_slots_and_rejects_cross_family() {
        let wb = WholeBodySupportContract::unitree_g1_whole_body();
        assert!(wb.supports_profile(CapabilitySlot::Locomotion, "zealot-g1-walk23"));
        assert!(wb.supports_profile(CapabilitySlot::Navigation, "g1_nav_v2"));
        assert!(wb.supports_profile(CapabilitySlot::Manipulation, "unitree_g1_23dof_dex1"));

        let walk = mk_contract("zealot-g1-walk23", BaseMode::Floating);
        let grasp = mk_contract("unitree_g1_23dof_dex1", BaseMode::Fixed);
        let ur3 = mk_contract("ur3_hand_e", BaseMode::Fixed);
        assert!(contracts_compatible_for_whole_body(&walk, &grasp));
        assert!(!contracts_compatible_for_whole_body(&walk, &ur3));
    }

    #[test]
    fn whole_body_contract_rejects_same_profile_schema_mismatch_and_same_slot() {
        let g1_v1 = mk_contract("unitree_g1_23dof_dex1", BaseMode::Fixed);
        let g1_action_v2 = RobotContract {
            action_schema: "v2".into(),
            ..g1_v1.clone()
        };
        let g1_obs_v2 = RobotContract {
            observation_schema: "v2".into(),
            ..g1_v1.clone()
        };
        assert!(!contracts_compatible_for_whole_body(&g1_v1, &g1_action_v2));
        assert!(!contracts_compatible_for_whole_body(&g1_v1, &g1_obs_v2));

        let walk = mk_contract("zealot-g1-walk23", BaseMode::Floating);
        let stand = mk_contract("zealot-g1-stand23", BaseMode::Floating);
        let nav = mk_contract("g1_nav_v2", BaseMode::Floating);
        assert!(!contracts_compatible_for_whole_body(&walk, &stand));
        assert!(contracts_compatible_for_whole_body(&walk, &g1_v1));
        assert!(contracts_compatible_for_whole_body(&nav, &g1_v1));
    }

    #[test]
    fn check_stillness_samples_rejects_empty_joint_vectors_and_dimension_mismatch() {
        let empty: Vec<StillnessSample> = (0..12)
            .map(|i| StillnessSample {
                timestamp_ns: 1_020_000_000 + i * 20_000_000,
                joint_positions: vec![],
            })
            .collect();
        let now_ns = empty.last().unwrap().timestamp_ns;
        assert!(matches!(
            check_stillness_samples(&empty, now_ns, Some(1_000_000_000)),
            Err(HandoffError::StopUnverified(_))
        ));

        let mut guard = CapabilityHandoffGuard::default();
        guard
            .acquire_slot(CapabilitySlot::Locomotion, &[], 1_000)
            .unwrap();
        guard.release_slot(1_000_000_000);
        assert!(matches!(
            guard.acquire_slot(CapabilitySlot::Manipulation, &empty, now_ns),
            Err(HandoffError::StopUnverified(_))
        ));

        let two_joints: Vec<StillnessSample> = (0..12)
            .map(|i| StillnessSample {
                timestamp_ns: 1_020_000_000 + i * 20_000_000,
                joint_positions: vec![0.0, 0.1],
            })
            .collect();
        assert!(matches!(
            check_stillness_samples_with_expected_joints(
                &two_joints,
                now_ns,
                Some(1_000_000_000),
                Some(23)
            ),
            Err(HandoffError::StopUnverified(_))
        ));

        let twenty_three: Vec<StillnessSample> = (0..12)
            .map(|i| StillnessSample {
                timestamp_ns: 1_020_000_000 + i * 20_000_000,
                joint_positions: vec![0.0; 23],
            })
            .collect();
        assert!(check_stillness_samples_with_expected_joints(
            &twenty_three,
            now_ns,
            Some(1_000_000_000),
            Some(23)
        )
        .is_ok());
    }

    #[test]
    fn handoff_guard_forbids_hot_swap_and_enforces_c3_stillness() {
        let mut guard = CapabilityHandoffGuard::default();
        guard
            .acquire_slot(CapabilitySlot::Locomotion, &[], 1_000)
            .unwrap();
        assert!(matches!(
            guard.acquire_slot(CapabilitySlot::Manipulation, &[], 2_000),
            Err(HandoffError::HotSwapForbidden { .. })
        ));

        guard.release_slot(1_000_000_000);
        // No samples after stop -> StopUnverified
        assert!(matches!(
            guard.acquire_slot(CapabilitySlot::Manipulation, &[], 1_240_000_000),
            Err(HandoffError::StopUnverified(_))
        ));
        // Drifting joints -> NotStill
        let moving = stationary_samples(1_020_000_000, 12, 20_000_000, 0.05);
        assert!(matches!(
            guard.acquire_slot(CapabilitySlot::Manipulation, &moving, 1_240_000_000),
            Err(HandoffError::NotStill(_))
        ));
        // Stationary 12 samples over 220ms -> allowed!
        let still = stationary_samples(1_020_000_000, 12, 20_000_000, 0.002);
        assert!(guard
            .acquire_slot(CapabilitySlot::Manipulation, &still, 1_240_000_000)
            .is_ok());
        assert_eq!(guard.active_slot(), Some(CapabilitySlot::Manipulation));
    }

    #[test]
    fn nav_to_locomotion_cmd_vel_is_bounded_and_detects_arrival() {
        let (vel, arrived) = compute_nav_to_locomotion_cmd_vel([0.0, 0.0, 0.0], [2.0, 0.0, 0.0], 0.5, 0.6);
        assert!(!arrived);
        assert!(vel.vx_mps > 0.0 && vel.vx_mps <= 0.5);
        assert_eq!(vel.vy_mps, 0.0);

        let (stop, arrived2) =
            compute_nav_to_locomotion_cmd_vel([1.0, 1.0, 0.0], [1.02, 1.01, 0.02], 0.5, 0.6);
        assert!(arrived2);
        assert_eq!(stop.vx_mps, 0.0);
        assert_eq!(stop.wz_radps, 0.0);

        // Regression: Euclidean distance (0.10m >= 0.08m) must NOT be treated as arrived (0.01m^2).
        let (nudge, arrived3) =
            compute_nav_to_locomotion_cmd_vel([0.0, 0.0, 0.0], [0.10, 0.0, 0.0], 0.5, 0.6);
        assert!(!arrived3);
        assert!(nudge.vx_mps > 0.0);
    }

    #[test]
    fn octos_runtime_probe_and_host_estop_signal_work() {
        let tmp = std::env::temp_dir().join(format!("dorobot_octos_probe_{}", uuid::Uuid::new_v4()));
        let status = probe_octos_runtime(&tmp);
        assert!(!status.available);
        assert!(status.build_command.contains("dorobot-octos-runtime"));

        let e0 = host_estop_epoch();
        let c0 = host_estop_clear_epoch();
        let e1 = trigger_host_estop("unit_test_estop");
        assert!(e1 > e0);
        assert!(is_host_estop_latched());
        assert_eq!(host_estop_reason(), "unit_test_estop");
        clear_host_estop();
        assert!(!is_host_estop_latched());
        assert!(host_estop_clear_epoch() > c0);

        let e2 = trigger_host_estop("epoch_guard_1");
        let e3 = trigger_host_estop("epoch_guard_2");
        let c1 = host_estop_clear_epoch();
        assert!(!clear_host_estop_if_epoch(e2));
        assert!(is_host_estop_latched());
        assert_eq!(host_estop_clear_epoch(), c1);
        assert!(clear_host_estop_if_epoch(e3));
        assert!(!is_host_estop_latched());
        assert_eq!(host_estop_clear_epoch(), c1 + 1);
    }
}
