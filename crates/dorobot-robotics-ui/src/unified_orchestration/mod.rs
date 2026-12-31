//! Unified simulation-first orchestration combining Bob's shared transport primitives
//! (`arp_backend`, `guided_session`, `robot_state`, `collection_task_client`, `dorobot-sim-protocol`)
//! with an in-page virtual VR simulator and the closed-loop dataset/training handoff.
//!
//! Zero edits are made to `plugins/orchestration`; this module reuses the public core
//! protocols directly so sim capture, VR teleop simulation, QA release, and remote training
//! run on the exact same wire contracts as real hardware.

pub(crate) mod dsim_ext;
pub(crate) mod pico4_xr;
pub mod service;
pub(crate) mod sim_loopback;
pub mod teleop_test;
#[cfg(test)]
mod tests;
pub(crate) mod web_vr;

pub use service::{validate_assembly_preflight, UnifiedOrchService};

use crate::{
    closed_loop::RobotProfileId,
    managed_services::{LanInterfaceCandidate, ManagedServiceStatus},
};
use dorobot_studio_core::{
    api::nexus::NexusPreview,
    arp_backend::ArpState,
    collection_task_client::CollectionTask,
    guided_session::{GuidedState, RecorderStatus, TrackingState, TrackingStatus},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

/// Execution engine backend selected for orchestration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionEngineKind {
    NativeWorkbench,
    SimProtocolDsim,
    #[default]
    ArpZenohSim,
    /// DoRobot Nexus session (`dorobot-so101-session` / TCP framed telemetry + LeRobot v3 capture).
    NexusSim,
}

impl ExecutionEngineKind {
    pub const fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::NativeWorkbench, false) => "本地工作台 (MuJoCo)",
            (Self::NativeWorkbench, true) => "Workbench (MuJoCo)",
            (Self::SimProtocolDsim, false) => "DSIM 仿真协议",
            (Self::SimProtocolDsim, true) => "DSIM Protocol",
            (Self::ArpZenohSim, false) => "ARP+Zenoh 仿真",
            (Self::ArpZenohSim, true) => "ARP+Zenoh Sim",
            (Self::NexusSim, false) => "Nexus 仿真 (SO-101)",
            (Self::NexusSim, true) => "Nexus Sim (SO-101)",
        }
    }

    pub const fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::NativeWorkbench,
            1 => Self::SimProtocolDsim,
            2 => Self::ArpZenohSim,
            3 => Self::NexusSim,
            _ => Self::ArpZenohSim,
        }
    }

    pub const fn to_index(self) -> usize {
        match self {
            Self::NativeWorkbench => 0,
            Self::SimProtocolDsim => 1,
            Self::ArpZenohSim => 2,
            Self::NexusSim => 3,
        }
    }
}

pub fn recommended_engine_for_simulator(
    sim: dorobot_studio_core::api::robotics::SimulatorBackend,
    profile_id: &str,
) -> ExecutionEngineKind {
    use dorobot_studio_core::api::robotics::SimulatorBackend;
    match sim {
        SimulatorBackend::Nexus => ExecutionEngineKind::NexusSim,
        SimulatorBackend::DsimIsaac => ExecutionEngineKind::SimProtocolDsim,
        SimulatorBackend::Mujoco => {
            let p = profile_id.trim().to_ascii_lowercase();
            if p.starts_with("so10") {
                ExecutionEngineKind::NexusSim
            } else {
                ExecutionEngineKind::ArpZenohSim
            }
        }
    }
}

/// Source of XR head/hand poses, USB serial leader arm, or synthetic trajectory driving teleop/recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeleopInputSource {
    #[default]
    PageSimulator,
    LiveTelevuer,
    SerialLeaderArm,
    SyntheticLeader,
}

/// Backward-compatible alias preserving existing `VrInputSource` call sites and serde payloads.
pub type VrInputSource = TeleopInputSource;

impl TeleopInputSource {
    pub const fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::PageSimulator, false) => "页面模拟遥操",
            (Self::PageSimulator, true) => "In-Page Virtual VR",
            (Self::LiveTelevuer, false) => "PICO 4 / WebXR",
            (Self::LiveTelevuer, true) => "Live WebXR (televuer)",
            (Self::SerialLeaderArm, false) => "USB 主臂直连 (SO-100/101)",
            (Self::SerialLeaderArm, true) => "USB Serial Leader (SO-100/101)",
            (Self::SyntheticLeader, false) => "内置合成轨迹 (Synthetic)",
            (Self::SyntheticLeader, true) => "Synthetic Leader",
        }
    }

    pub const fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::LiveTelevuer,
            2 => Self::SerialLeaderArm,
            3 => Self::SyntheticLeader,
            _ => Self::PageSimulator,
        }
    }

    pub const fn to_index(self) -> usize {
        match self {
            Self::PageSimulator => 0,
            Self::LiveTelevuer => 1,
            Self::SerialLeaderArm => 2,
            Self::SyntheticLeader => 3,
        }
    }
}

pub const fn default_leader_baud_rate() -> u32 {
    1_000_000
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerialLeaderConfig {
    #[serde(default)]
    pub leader_port: String,
    #[serde(default)]
    pub calibration_dir: String,
    #[serde(default = "default_leader_baud_rate")]
    pub baud_rate: u32,
}

impl Default for SerialLeaderConfig {
    fn default() -> Self {
        Self {
            leader_port: String::new(),
            calibration_dir: String::new(),
            baud_rate: default_leader_baud_rate(),
        }
    }
}

pub fn validate_serial_leader_config(cfg: &SerialLeaderConfig) -> Result<(), String> {
    let port = cfg.leader_port.trim();
    if port.is_empty()
        || !dorobot_studio_core::fleet_registry::is_valid_serial_port_syntax(port)
    {
        return Err(format!(
            "WAIT_DEVICE · 请输入有效的主臂串口（如 COM4 或 /dev/ttyACM1），当前：{port}"
        ));
    }
    if !dorobot_studio_core::fleet_registry::serial_port_exists_readonly(port) {
        return Err(format!(
            "WAIT_DEVICE · 未检测到主臂串口 {port}（请确认 USB 已连接）"
        ));
    }
    match dorobot_studio_core::fleet_registry::calibration_path_valid_readonly(
        (!cfg.calibration_dir.trim().is_empty()).then_some(cfg.calibration_dir.as_str()),
    ) {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!(
            "WAIT_DEVICE · 标定路径 {} 不存在或缺少 JSON 文件",
            cfg.calibration_dir.trim()
        )),
        Err(e) => Err(e),
    }
}

pub fn default_teleop_input_for_profile(
    profile_id: &str,
    is_real: bool,
    has_leader_port: bool,
) -> TeleopInputSource {
    let low = profile_id.trim().to_ascii_lowercase();
    if low.starts_with("so100") || low.starts_with("so101") {
        if has_leader_port || is_real {
            TeleopInputSource::SerialLeaderArm
        } else {
            TeleopInputSource::SyntheticLeader
        }
    } else if is_real {
        TeleopInputSource::LiveTelevuer
    } else {
        TeleopInputSource::PageSimulator
    }
}

/// Discrete XR gesture / recorder actions producible from the in-page VR panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimVrGesture {
    CalibrateXr,
    Pinch,
    OpenPalm,
    BothPalmsStop,
    StartEpisode,
    MarkStep,
    StopEpisode,
    KeepAndSave,
    DiscardEpisode,
    RecordToggle,
    Home,
    NextEpisode,
}

impl SimVrGesture {
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::CalibrateXr => "CALIBRATE_XR",
            Self::Pinch => "PINCH",
            Self::OpenPalm => "OPEN_PALM",
            Self::BothPalmsStop => "BOTH_PALMS_STOP",
            Self::StartEpisode => "START_EPISODE",
            Self::MarkStep => "MARK_STEP",
            Self::StopEpisode => "STOP_EPISODE",
            Self::KeepAndSave => "KEEP_AND_SAVE",
            Self::DiscardEpisode => "DISCARD_EPISODE",
            Self::RecordToggle => "RECORD_TOGGLE",
            Self::Home => "HOME",
            Self::NextEpisode => "NEXT_EPISODE",
        }
    }
}

/// Unified error contract for orchestration and virtual VR operations.
#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum UnifiedOrchError {
    #[error("Invalid orchestration configuration: {0}")]
    InvalidConfig(String),
    #[error("Profile has no real hands for gripper teleoperation: {0}")]
    HandlessProfileBlocked(String),
    #[error("Capability unsupported by backend: {0}")]
    CapabilityUnsupported(String),
    #[error("Orchestration transport is not connected")]
    NotConnected,
    #[error("ARP control lease is not held")]
    LeaseNotHeld,
    #[error("Invalid orchestration state: {0}")]
    InvalidState(String),
    #[error("Emergency stop is latched; rearm and reset before moving or recording")]
    EstopLatched,
    #[error("Emergency stop was not confirmed by backend: {0}")]
    StopUnconfirmed(String),
    #[error("Authentication or pairing PIN required: {0}")]
    Unauthorized(String),
    #[error("Pairing rate limit exceeded: {0}")]
    RateLimited(String),
    #[error("Orchestration operation cancelled")]
    Cancelled,
    #[error("Orchestration transport unreachable: {0}")]
    TransportUnreachable(String),
    #[error("Orchestration operation timed out: {0}")]
    Timeout(String),
    #[error("Internal orchestration error: {0}")]
    Internal(String),
}

impl UnifiedOrchError {
    /// S3 error contract table: `(status_code, error_code, recoverable)`.
    pub fn contract(&self) -> (u16, &'static str, bool) {
        match self {
            Self::InvalidConfig(_) => (400, "E_INPUT_INVALID", false),
            Self::HandlessProfileBlocked(_) | Self::CapabilityUnsupported(_) => {
                (400, "E_CAPABILITY_UNSUPPORTED", false)
            }
            Self::NotConnected => (409, "E_NOT_CONNECTED", true),
            Self::LeaseNotHeld => (409, "E_LEASE_REQUIRED", true),
            Self::InvalidState(_) => (409, "E_INVALID_STATE", false),
            Self::EstopLatched => (423, "E_ESTOP_LATCHED", false),
            Self::StopUnconfirmed(_) => (503, "E_STOP_UNCONFIRMED", true),
            Self::Unauthorized(_) => (401, "E_UNAUTHORIZED", false),
            Self::RateLimited(_) => (429, "E_UNAUTHORIZED", false),
            Self::Cancelled => (499, "E_CANCELLED", true),
            Self::TransportUnreachable(_) => (503, "E_ORCH_UNREACHABLE", true),
            Self::Timeout(_) => (504, "E_ORCH_TIMEOUT", true),
            Self::Internal(_) => (500, "E_INTERNAL", false),
        }
    }
}

/// Validate a direct PICO 4 Ultra WebXR URL (`https://...` or loopback `http://127.0.0.1...`).
pub fn validate_webxr_url(url: &str) -> Result<(), UnifiedOrchError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(UnifiedOrchError::InvalidConfig(
            "WebXR URL must be 1..=256 characters".into(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(UnifiedOrchError::InvalidConfig(
            "WebXR URL must not contain whitespace or control characters".into(),
        ));
    }
    let allowed = if let Some(rest) = trimmed.strip_prefix("https://") {
        let host_port = rest.split(['/', '?']).next().unwrap_or("");
        !host_port.is_empty()
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        let host_port = rest.split(['/', '?']).next().unwrap_or("");
        host_port == "127.0.0.1"
            || host_port
                .strip_prefix("127.0.0.1:")
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    } else {
        false
    };
    if !allowed {
        return Err(UnifiedOrchError::InvalidConfig(
            "WebXR URL must be https://... or http://127.0.0.1...".into(),
        ));
    }
    Ok(())
}

/// Live next-step operator guidance shown on both our independent Studio plugin and Web VR page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorGuidance {
    pub phase_badge: String,
    pub severity: String,
    pub headline: String,
    pub detail: String,
    pub recommended_action: String,
}

/// Concise PICO 4 Ultra controller mapping aligned with `unitree_g1_23dof_dex1_isaac_controllers.json`.
pub fn pico4_controller_cheat_sheet(en: bool) -> &'static str {
    if en {
        "PICO 4 Ultra Controller Quick Reference (official profile):\n\
         • Left / Right Grip : Grip enable (hold to follow arm; release stops motion)\n\
         • Left / Right Trigger : Gripper open/close (active only while same-side Grip is held)\n\
         • Right A (short 50–800 ms) : Start recording / Stop recording / Accept, home & ready\n\
         • Right B (hold 1s after 2s settle) : Discard take during REVIEW_READY (homes to ReadyToStart)\n\
         • Left X : Software E-STOP (latches immediately; real robot requires physical remote)\n\
         • Left Y (short 50–800 ms) : Recording -> Mark step | ReadyToStart/Idle (grips released) -> Re-center 10 cm XR baseline"
    } else {
        "PICO 4 Ultra 手柄按键速查（对齐官方 profile）：\n\
         • 左 / 右 Grip ：握持使能（按住才动，松手即停）\n\
         • 左 / 右 Trigger ：夹爪开合（仅在同侧 Grip 按住时生效）\n\
         • 右 A（短按 50–800 ms）：开始录制 / 停止录制 / 采纳并回 Home 待发\n\
         • 右 B（审核静置 2s 后长按 1s）：丢弃当前一条并回 Home 待发\n\
         • 左 X ：软件急停（按下即锁存；真机仍以自带遥控器急停为准）\n\
         • 左 Y（短按 50–800 ms）：录制中 -> 标步 | 待发/空闲（松开双 Grip）-> 重定 10cm 基准"
    }
}

/// Tolerance radius (meters) for headset-relative 10 cm hand alignment before starting recording.
pub const START_ALIGN_TOLERANCE_M: f64 = 0.10;

/// Unified capture workflow stage exposing `ReadyToStart` without altering
/// `guided_session::GuidedState` (exhaustively matched by `plugins/orchestration`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureStage {
    #[default]
    Idle,
    ReadyToStart,
    Recording,
    Stopping,
    ReviewReady,
    Uploading,
    Uploaded,
    Error,
}

/// Real-time 4-item Fail-Closed Start Alignment Gate telemetry synced from PICO 4 WebXR gateway.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StartGateStatus {
    pub ready: bool,
    pub left_err_m: Option<f64>,
    pub right_err_m: Option<f64>,
    pub left_delta_local: Option<[f64; 3]>,
    pub right_delta_local: Option<[f64; 3]>,
    pub grip_released: bool,
    pub trigger_released: bool,
    pub robot_homed: bool,
    pub tracking_ok: bool,
    pub block_reason: Option<String>,
}

impl StartGateStatus {
    /// Sanitize untrusted numeric and string fields arriving over loopback HTTP.
    pub fn sanitized(&self) -> Self {
        let fin = |v: Option<f64>| v.filter(|x| x.is_finite() && *x >= 0.0);
        let fin3 = |v: Option<[f64; 3]>| {
            v.filter(|arr| arr.iter().all(|x| x.is_finite()))
        };
        let reason = self.block_reason.as_ref().and_then(|s| {
            let cleaned: String = s
                .chars()
                .filter(|c| !c.is_control())
                .take(96)
                .collect();
            let trimmed = cleaned.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
        Self {
            ready: self.ready,
            left_err_m: fin(self.left_err_m),
            right_err_m: fin(self.right_err_m),
            left_delta_local: fin3(self.left_delta_local),
            right_delta_local: fin3(self.right_delta_local),
            grip_released: self.grip_released,
            trigger_released: self.trigger_released,
            robot_homed: self.robot_homed,
            tracking_ok: self.tracking_ok,
            block_reason: reason,
        }
    }
}

/// Real robot profile control contract sourced from `dorobot/configs/robot_profiles/*.json`.
#[derive(Clone, Copy, Debug)]
pub struct ProfileControlSpec {
    pub joint_names: &'static [&'static str],
    pub units: &'static [&'static str],
    pub action_lower: &'static [f64],
    pub action_upper: &'static [f64],
    pub max_delta_per_step: &'static [f64],
    pub required_cameras: &'static [&'static str],
    pub recording_fps: f64,
    pub teleop_hand: Option<&'static str>,
    pub gripper_inverted: bool,
    pub gate_teleop_modes: &'static [&'static str],
}

const G1_DEX1_CAMS: &[&str] = &["head_rgb", "left_wrist_rgb", "right_wrist_rgb"];
const STD_CAMS: &[&str] = &["head", "left_wrist", "right_wrist"];
const B601_CAMS: &[&str] = &["camera_front_rgb", "camera_wrist_rgb"];

const G1_DEX1_MODES_SIM: &[&str] = &["sim", "lowcmd_sim"];
const G1_DEX1_MODES_REAL: &[&str] = &["arm_sdk"];
const B601_MODES: &[&str] = &["xr"];
const DEFAULT_MODES_SIM: &[&str] = &["lowcmd_sim"];

const G1_DEX1_NAMES: &[&str] = &[
    "left_hip_pitch", "left_hip_roll", "left_hip_yaw", "left_knee", "left_ankle_pitch", "left_ankle_roll",
    "right_hip_pitch", "right_hip_roll", "right_hip_yaw", "right_knee", "right_ankle_pitch", "right_ankle_roll",
    "waist_yaw",
    "left_shoulder_pitch", "left_shoulder_roll", "left_shoulder_yaw", "left_elbow", "left_wrist_roll",
    "right_shoulder_pitch", "right_shoulder_roll", "right_shoulder_yaw", "right_elbow", "right_wrist_roll",
    "left_dex1_gripper", "right_dex1_gripper",
];
const G1_DEX1_UNITS: &[&str] = &[
    "rad", "rad", "rad", "rad", "rad", "rad",
    "rad", "rad", "rad", "rad", "rad", "rad",
    "rad",
    "rad", "rad", "rad", "rad", "rad",
    "rad", "rad", "rad", "rad", "rad",
    "normalized", "normalized",
];
const G1_DEX1_LO: &[f64] = &[
    -2.53, -0.52, -2.76, -0.09, -0.87, -0.26,
    -2.53, -2.97, -2.76, -0.09, -0.87, -0.26,
    -2.62,
    -3.09, -1.59, -2.62, -1.04, -1.97,
    -3.09, -2.25, -2.62, -1.04, -1.97,
    0.0, 0.0,
];
const G1_DEX1_HI: &[f64] = &[
    2.87, 2.97, 2.76, 2.88, 0.52, 0.26,
    2.87, 0.52, 2.76, 2.88, 0.52, 0.26,
    2.62,
    2.67, 2.25, 2.62, 2.09, 1.97,
    2.67, 1.59, 2.62, 2.09, 1.97,
    1.0, 1.0,
];
const G1_DEX1_MD_08: &[f64] = &[0.08; 25];
const G1_DEX1_MD_02: &[f64] = &[0.02; 25];

const G1_U1_NAMES: &[&str] = &[
    "left_shoulder_pitch_joint", "left_shoulder_roll_joint", "left_shoulder_yaw_joint", "left_elbow_joint", "left_wrist_roll_joint",
    "right_shoulder_pitch_joint", "right_shoulder_roll_joint", "right_shoulder_yaw_joint", "right_elbow_joint", "right_wrist_roll_joint",
    "left_gripper", "right_gripper",
];
const G1_U1_UNITS: &[&str] = &[
    "rad", "rad", "rad", "rad", "rad",
    "rad", "rad", "rad", "rad", "rad",
    "m", "m",
];
const G1_U1_LO: &[f64] = &[
    -3.0892, -1.5882, -2.618, -1.0472, -1.972222054,
    -3.0892, -2.2515, -2.618, -1.0472, -1.972222054,
    0.0, 0.0,
];
const G1_U1_HI: &[f64] = &[
    2.6704, 2.2515, 2.618, 2.0944, 1.972222054,
    2.6704, 1.5882, 2.618, 2.0944, 1.972222054,
    0.08004475319923553, 0.08004475319923553,
];
const G1_U1_MD: &[f64] = &[
    0.25, 0.25, 0.25, 0.25, 0.3,
    0.25, 0.25, 0.25, 0.25, 0.3,
    0.03, 0.03,
];

const G1_29_NAMES: &[&str] = &[
    "left_shoulder_pitch_joint", "left_shoulder_roll_joint", "left_shoulder_yaw_joint", "left_elbow_joint",
    "left_wrist_roll_joint", "left_wrist_pitch_joint", "left_wrist_yaw_joint",
    "right_shoulder_pitch_joint", "right_shoulder_roll_joint", "right_shoulder_yaw_joint", "right_elbow_joint",
    "right_wrist_roll_joint", "right_wrist_pitch_joint", "right_wrist_yaw_joint",
    "left_gripper", "right_gripper",
];
const G1_29_UNITS: &[&str] = &[
    "rad", "rad", "rad", "rad", "rad", "rad", "rad",
    "rad", "rad", "rad", "rad", "rad", "rad", "rad",
    "m", "m",
];
const G1_29_LO: &[f64] = &[
    -3.0892, -1.5882, -2.618, -1.0472, -1.9722, -1.6144, -1.6144,
    -3.0892, -2.2515, -2.618, -1.0472, -1.9722, -1.6144, -1.6144,
    0.0, 0.0,
];
const G1_29_HI: &[f64] = &[
    2.6704, 2.2515, 2.618, 2.0944, 1.9722, 1.6144, 1.6144,
    2.6704, 1.5882, 2.618, 2.0944, 1.9722, 1.6144, 1.6144,
    0.08, 0.08,
];
const G1_29_MD: &[f64] = &[
    0.25, 0.25, 0.25, 0.25, 0.3, 0.3, 0.3,
    0.25, 0.25, 0.25, 0.25, 0.3, 0.3, 0.3,
    0.03, 0.03,
];

const B601_NAMES: &[&str] = &["joint1", "joint2", "joint3", "joint4", "joint5", "joint6", "gripper"];
const B601_UNITS: &[&str] = &["rad", "rad", "rad", "rad", "rad", "rad", "normalized"];
const B601_LO: &[f64] = &[-2.5307, 0.0, 0.0, 0.0, -1.57, -2.2689, 0.0];
const B601_HI: &[f64] = &[2.5307, 0.6, 1.6, 1.57, 1.57, 2.2689, 1.0];
const B601_MD: &[f64] = &[0.007, 0.007, 0.007, 0.007, 0.007, 0.007, 0.04];

const DORA_MAX_NAMES: &[&str] = &[
    "base_vx", "base_vy", "base_wz",
    "left_j1", "left_j2", "left_j3", "left_j4", "left_j5", "left_j6", "left_gripper",
    "right_j1", "right_j2", "right_j3", "right_j4", "right_j5", "right_j6", "right_gripper",
];
const DORA_MAX_UNITS: &[&str] = &[
    "m/s", "m/s", "rad/s",
    "rad", "rad", "rad", "rad", "rad", "rad", "m",
    "rad", "rad", "rad", "rad", "rad", "rad", "m",
];
const DORA_MAX_LO: &[f64] = &[
    -0.6, -0.4, -0.8,
    -2.8, -1.8, -2.4, -2.8, -1.8, -2.8, 0.0,
    -2.8, -1.8, -2.4, -2.8, -1.8, -2.8, 0.0,
];
const DORA_MAX_HI: &[f64] = &[
    0.8, 0.4, 0.8,
    2.8, 1.8, 2.4, 2.8, 1.8, 2.8, 0.08,
    2.8, 1.8, 2.4, 2.8, 1.8, 2.8, 0.08,
];
const DORA_MAX_MD: &[f64] = &[
    0.15, 0.1, 0.2,
    0.15, 0.15, 0.15, 0.2, 0.2, 0.25, 0.02,
    0.15, 0.15, 0.15, 0.2, 0.2, 0.25, 0.02,
];

const A2_NAMES: &[&str] = &[
    "left_j1", "left_j2", "left_j3", "left_j4", "left_j5", "left_j6", "left_gripper",
    "right_j1", "right_j2", "right_j3", "right_j4", "right_j5", "right_j6", "right_gripper",
];
const A2_UNITS: &[&str] = &[
    "rad", "rad", "rad", "rad", "rad", "rad", "m",
    "rad", "rad", "rad", "rad", "rad", "rad", "m",
];
const A2_LO: &[f64] = &[
    -2.8, -1.8, -2.5, -2.0, -2.5, -1.6, 0.0,
    -2.8, -1.8, -2.5, -2.0, -2.5, -1.6, 0.0,
];
const A2_HI: &[f64] = &[
    2.8, 1.8, 2.5, 2.0, 2.5, 1.6, 0.08,
    2.8, 1.8, 2.5, 2.0, 2.5, 1.6, 0.08,
];
const A2_MD: &[f64] = &[
    0.15, 0.15, 0.15, 0.15, 0.2, 0.2, 0.02,
    0.15, 0.15, 0.15, 0.15, 0.2, 0.2, 0.02,
];

/// Dynamic profile contract parsed directly from `tools/g1_workbench/dorobot_profiles_snapshot.json`
/// so all 13 `dorobot` robot profiles resolve exact names, units, bounds, and cameras without G1 fallback.
#[derive(Clone, Debug, PartialEq)]
pub struct DynamicProfileSpec {
    pub profile_id: String,
    pub joint_names: Vec<String>,
    pub units: Vec<String>,
    pub action_lower: Vec<f64>,
    pub action_upper: Vec<f64>,
    pub max_delta_per_step: Vec<f64>,
    pub required_cameras: Vec<String>,
}

fn snapshot_profiles_map() -> &'static BTreeMap<String, DynamicProfileSpec> {
    static CACHE: std::sync::OnceLock<BTreeMap<String, DynamicProfileSpec>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut map = BTreeMap::new();
        let raw = include_str!("../../../../tools/g1_workbench/dorobot_profiles_snapshot.json");
        let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
            return map;
        };
        let Some(profiles) = val.get("profiles").and_then(serde_json::Value::as_object) else {
            return map;
        };
        let str_vec = |obj: &serde_json::Map<String, serde_json::Value>, k: &str| -> Vec<String> {
            obj.get(k)
                .and_then(serde_json::Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let f64_vec = |obj: &serde_json::Map<String, serde_json::Value>, k: &str| -> Vec<f64> {
            obj.get(k)
                .and_then(serde_json::Value::as_array)
                .map(|a| a.iter().filter_map(serde_json::Value::as_f64).collect())
                .unwrap_or_default()
        };
        for (pid, pval) in profiles {
            let Some(obj) = pval.as_object() else { continue };
            map.insert(
                pid.clone(),
                DynamicProfileSpec {
                    profile_id: pid.clone(),
                    joint_names: str_vec(obj, "joint_names"),
                    units: str_vec(obj, "units"),
                    action_lower: f64_vec(obj, "action_lower"),
                    action_upper: f64_vec(obj, "action_upper"),
                    max_delta_per_step: f64_vec(obj, "max_delta_per_step"),
                    required_cameras: str_vec(obj, "required_cameras"),
                },
            );
        }
        map
    })
}

pub fn dynamic_profile_spec(profile_id: &str) -> Option<&'static DynamicProfileSpec> {
    snapshot_profiles_map().get(profile_id.trim())
}

pub fn all_snapshot_profile_ids() -> Vec<String> {
    snapshot_profiles_map().keys().cloned().collect()
}

/// Look up the authoritative control contract for a robot profile.
pub fn profile_control_spec(profile_id: &str) -> Result<ProfileControlSpec, UnifiedOrchError> {
    let exact = profile_id.trim();
    if RobotProfileId::from_profile_id(exact).is_none() {
        return Err(UnifiedOrchError::InvalidConfig(format!(
            "Unsupported robot profile_id: {exact:?}"
        )));
    }
    match exact {
        "unitree_g1_23dof_dex1" | "unitree_g1_23dof_dex1_isaac_controllers" => Ok(ProfileControlSpec {
            joint_names: G1_DEX1_NAMES,
            units: G1_DEX1_UNITS,
            action_lower: G1_DEX1_LO,
            action_upper: G1_DEX1_HI,
            max_delta_per_step: G1_DEX1_MD_08,
            required_cameras: G1_DEX1_CAMS,
            recording_fps: 30.0,
            teleop_hand: None,
            gripper_inverted: false,
            gate_teleop_modes: G1_DEX1_MODES_SIM,
        }),
        "unitree_g1_23dof_dex1_real" | "unitree_g1_23dof_dex1_real_r0" => Ok(ProfileControlSpec {
            joint_names: G1_DEX1_NAMES,
            units: G1_DEX1_UNITS,
            action_lower: G1_DEX1_LO,
            action_upper: G1_DEX1_HI,
            max_delta_per_step: G1_DEX1_MD_08,
            required_cameras: G1_DEX1_CAMS,
            recording_fps: 30.0,
            teleop_hand: None,
            gripper_inverted: false,
            gate_teleop_modes: G1_DEX1_MODES_REAL,
        }),
        "unitree_g1_23dof_dex1_real_bringup" => Ok(ProfileControlSpec {
            joint_names: G1_DEX1_NAMES,
            units: G1_DEX1_UNITS,
            action_lower: G1_DEX1_LO,
            action_upper: G1_DEX1_HI,
            max_delta_per_step: G1_DEX1_MD_02,
            required_cameras: G1_DEX1_CAMS,
            recording_fps: 30.0,
            teleop_hand: None,
            gripper_inverted: false,
            gate_teleop_modes: G1_DEX1_MODES_REAL,
        }),
        "g1_23dof" | "g1_23dof_u1" => Ok(ProfileControlSpec {
            joint_names: G1_U1_NAMES,
            units: G1_U1_UNITS,
            action_lower: G1_U1_LO,
            action_upper: G1_U1_HI,
            max_delta_per_step: G1_U1_MD,
            required_cameras: STD_CAMS,
            recording_fps: 20.0,
            teleop_hand: None,
            gripper_inverted: false,
            gate_teleop_modes: DEFAULT_MODES_SIM,
        }),
        "g1_29dof" => Ok(ProfileControlSpec {
            joint_names: G1_29_NAMES,
            units: G1_29_UNITS,
            action_lower: G1_29_LO,
            action_upper: G1_29_HI,
            max_delta_per_step: G1_29_MD,
            required_cameras: STD_CAMS,
            recording_fps: 20.0,
            teleop_hand: None,
            gripper_inverted: false,
            gate_teleop_modes: DEFAULT_MODES_SIM,
        }),
        "rebot_b601_rs" => Ok(ProfileControlSpec {
            joint_names: B601_NAMES,
            units: B601_UNITS,
            action_lower: B601_LO,
            action_upper: B601_HI,
            max_delta_per_step: B601_MD,
            required_cameras: B601_CAMS,
            recording_fps: 30.0,
            teleop_hand: Some("right"),
            gripper_inverted: true,
            gate_teleop_modes: B601_MODES,
        }),
        "dora_max" => Ok(ProfileControlSpec {
            joint_names: DORA_MAX_NAMES,
            units: DORA_MAX_UNITS,
            action_lower: DORA_MAX_LO,
            action_upper: DORA_MAX_HI,
            max_delta_per_step: DORA_MAX_MD,
            required_cameras: STD_CAMS,
            recording_fps: 20.0,
            teleop_hand: None,
            gripper_inverted: false,
            gate_teleop_modes: DEFAULT_MODES_SIM,
        }),
        "agibot_a2" => Ok(ProfileControlSpec {
            joint_names: A2_NAMES,
            units: A2_UNITS,
            action_lower: A2_LO,
            action_upper: A2_HI,
            max_delta_per_step: A2_MD,
            required_cameras: STD_CAMS,
            recording_fps: 20.0,
            teleop_hand: None,
            gripper_inverted: false,
            gate_teleop_modes: DEFAULT_MODES_SIM,
        }),
        "agibot_a3" | "agibot_a3_vlm_nav" | "deeprobotics_dog" | "q1" => {
            Err(UnifiedOrchError::HandlessProfileBlocked(format!(
                "{exact} has no real hands; gripper VR teleop is capability-gated"
            )))
        }
        other => Err(UnifiedOrchError::InvalidConfig(format!(
            "Unsupported robot profile_id: {other:?}"
        ))),
    }
}

/// In-page virtual VR headset & bimanual controller state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SimVrPose {
    pub head_yaw_deg: f32,
    pub head_pitch_deg: f32,
    pub left_xyz: [f32; 3],
    pub left_gripper: f32,
    pub left_grip_held: bool,
    pub right_xyz: [f32; 3],
    pub right_gripper: f32,
    pub right_grip_held: bool,
    pub tracking_state: TrackingState,
    pub calibrated: bool,
    pub calibration_seq: u64,
}

impl Default for SimVrPose {
    fn default() -> Self {
        Self {
            head_yaw_deg: 0.0,
            head_pitch_deg: 0.0,
            left_xyz: [0.30, 0.20, 1.00],
            left_gripper: 0.0,
            left_grip_held: false,
            right_xyz: [0.30, -0.20, 1.00],
            right_gripper: 0.0,
            right_grip_held: false,
            tracking_state: TrackingState::Ok,
            calibrated: false,
            calibration_seq: 0,
        }
    }
}

impl SimVrPose {
    pub fn grip_held(&self) -> bool {
        self.left_grip_held || self.right_grip_held
    }

    pub fn sanitized(&self) -> Self {
        let clamp_f32 = |v: f32, lo: f32, hi: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                0.0
            }
        };
        let clamp_xyz = |p: [f32; 3]| {
            [
                clamp_f32(p[0], -1.0, 1.5),
                clamp_f32(p[1], -1.0, 1.0),
                clamp_f32(p[2], 0.2, 1.8),
            ]
        };
        Self {
            head_yaw_deg: clamp_f32(self.head_yaw_deg, -90.0, 90.0),
            head_pitch_deg: clamp_f32(self.head_pitch_deg, -60.0, 60.0),
            left_xyz: clamp_xyz(self.left_xyz),
            left_gripper: clamp_f32(self.left_gripper, 0.0, 1.0),
            left_grip_held: self.left_grip_held,
            right_xyz: clamp_xyz(self.right_xyz),
            right_gripper: clamp_f32(self.right_gripper, 0.0, 1.0),
            right_grip_held: self.right_grip_held,
            tracking_state: self.tracking_state,
            calibrated: self.calibrated,
            calibration_seq: self.calibration_seq,
        }
    }

    /// Map the virtual VR pose into a bounded, profile-accurate `(joint_names, positions)` command.
    #[cfg(test)]
    pub fn to_joint_command(
        &self,
        profile_id: &str,
    ) -> Result<(Vec<String>, Vec<f64>), UnifiedOrchError> {
        self.to_joint_command_clamped(profile_id, None)
    }

    /// Map the virtual VR pose into a bounded, delta-limited command matching real profile limits.
    pub fn to_joint_command_clamped(
        &self,
        profile_id: &str,
        prev: Option<&[f64]>,
    ) -> Result<(Vec<String>, Vec<f64>), UnifiedOrchError> {
        let spec = profile_control_spec(profile_id)?;
        let pose = self.sanitized();
        let baseline_storage;
        let baseline: &[f64] = match prev {
            Some(p) if p.len() == spec.joint_names.len() => p,
            _ => {
                baseline_storage = (0..spec.joint_names.len())
                    .map(|i| 0.0_f64.clamp(spec.action_lower[i], spec.action_upper[i]))
                    .collect::<Vec<_>>();
                &baseline_storage
            }
        };
        let l_dx = (pose.left_xyz[0] - 0.30) as f64;
        let l_dy = (pose.left_xyz[1] - 0.20) as f64;
        let l_dz = (pose.left_xyz[2] - 1.00) as f64;
        let r_dx = (pose.right_xyz[0] - 0.30) as f64;
        let r_dy = (pose.right_xyz[1] + 0.20) as f64;
        let r_dz = (pose.right_xyz[2] - 1.00) as f64;
        let head_yaw = (pose.head_yaw_deg as f64).to_radians();
        let l_grip = pose.left_gripper as f64;
        let r_grip = pose.right_gripper as f64;
        let use_right_single = spec.teleop_hand == Some("right");
        let (s_dx, s_dy, s_dz, s_grip, s_held) = if use_right_single {
            (r_dx, r_dy, r_dz, r_grip, pose.right_grip_held)
        } else {
            (l_dx, l_dy, l_dz, l_grip, pose.left_grip_held)
        };

        let map_gripper = |raw: f64, unit: &str, hi: f64| -> f64 {
            let norm = raw.clamp(0.0, 1.0);
            if unit == "m" {
                (1.0 - norm) * hi
            } else if spec.gripper_inverted {
                1.0 - norm
            } else {
                norm
            }
        };

        let map_joint = |idx: usize, name: &str| -> f64 {
            let unit = spec.units[idx];
            let lo = spec.action_lower[idx];
            let hi = spec.action_upper[idx];
            let hold_val = if baseline[idx].is_finite() {
                baseline[idx].clamp(lo, hi)
            } else {
                0.0_f64.clamp(lo, hi)
            };
            let is_left_side = name.starts_with("left_");
            let is_right_side = name.starts_with("right_");
            let is_single_arm = matches!(
                name,
                "joint1" | "joint2" | "joint3" | "joint4" | "joint5" | "joint6" | "gripper"
            );
            let active = if is_single_arm {
                s_held
            } else if is_left_side {
                pose.left_grip_held
            } else if is_right_side {
                pose.right_grip_held
            } else {
                pose.left_grip_held || pose.right_grip_held
            };
            if !active {
                return hold_val;
            }
            let raw = match name {
                "waist_yaw" => head_yaw * 0.4,
                "joint1" => -1.8 * s_dx,
                "joint2" => 1.5 * s_dy,
                "joint3" => 0.8 * s_dy,
                "joint4" => 1.6 * s_dz,
                "joint5" => 0.5 * s_dx,
                "joint6" => 0.5 * s_dz,
                "gripper" => map_gripper(s_grip, unit, hi),
                "left_shoulder_pitch" | "left_shoulder_pitch_joint" | "left_j1" => -1.8 * l_dx,
                "left_shoulder_roll" | "left_shoulder_roll_joint" | "left_j2" => 1.5 * l_dy,
                "left_shoulder_yaw" | "left_shoulder_yaw_joint" | "left_j3" => 0.8 * l_dy,
                "left_elbow" | "left_elbow_joint" | "left_j4" => 1.6 * l_dz,
                "left_wrist_roll" | "left_wrist_roll_joint" | "left_j5" => 0.5 * l_dx,
                "left_wrist_pitch_joint" | "left_j6" => 0.5 * l_dz,
                "left_wrist_yaw_joint" => 0.4 * l_dy,
                "right_shoulder_pitch" | "right_shoulder_pitch_joint" | "right_j1" => -1.8 * r_dx,
                "right_shoulder_roll" | "right_shoulder_roll_joint" | "right_j2" => 1.5 * r_dy,
                "right_shoulder_yaw" | "right_shoulder_yaw_joint" | "right_j3" => 0.8 * r_dy,
                "right_elbow" | "right_elbow_joint" | "right_j4" => 1.6 * r_dz,
                "right_wrist_roll" | "right_wrist_roll_joint" | "right_j5" => 0.5 * r_dx,
                "right_wrist_pitch_joint" | "right_j6" => 0.5 * r_dz,
                "right_wrist_yaw_joint" => 0.4 * r_dy,
                "left_gripper" | "left_dex1_gripper" => map_gripper(l_grip, unit, hi),
                "right_gripper" | "right_dex1_gripper" => map_gripper(r_grip, unit, hi),
                "base_vx" => 0.5 * l_dx,
                "base_vy" => 0.5 * l_dy,
                "base_wz" => 0.4 * head_yaw,
                _ => 0.0,
            };
            let bounded = if raw.is_finite() {
                raw.clamp(lo, hi)
            } else {
                0.0_f64.clamp(lo, hi)
            };
            let max_d = spec.max_delta_per_step[idx].max(0.0);
            (hold_val + (bounded - hold_val).clamp(-max_d, max_d)).clamp(lo, hi)
        };

        let joint_names: Vec<String> = spec.joint_names.iter().map(|s| (*s).to_string()).collect();
        let positions: Vec<f64> = spec
            .joint_names
            .iter()
            .enumerate()
            .map(|(i, n)| map_joint(i, n))
            .collect();
        Ok((joint_names, positions))
    }

    pub fn neutral_joint_state(
        profile_id: &str,
    ) -> Result<(Vec<String>, Vec<f64>), UnifiedOrchError> {
        let spec = profile_control_spec(profile_id)?;
        let joint_names: Vec<String> = spec.joint_names.iter().map(|s| (*s).to_string()).collect();
        let positions: Vec<f64> = (0..spec.joint_names.len())
            .map(|i| 0.0_f64.clamp(spec.action_lower[i], spec.action_upper[i]))
            .collect();
        Ok((joint_names, positions))
    }
}

/// Lightweight simulated tabletop pick-and-place workspace synchronized across Web VR and Studio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SimWorkspaceState {
    pub cube_xyz: [f32; 3],
    pub target_xyz: [f32; 3],
    pub grasped_by: Option<String>,
    pub task_success: bool,
}

impl Default for SimWorkspaceState {
    fn default() -> Self {
        Self {
            cube_xyz: [0.42, 0.08, 0.85],
            target_xyz: [0.42, -0.14, 0.85],
            grasped_by: None,
            task_success: false,
        }
    }
}

/// A single step inside a unified sequential skill orchestration run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnifiedSequenceStep {
    pub skill_id: String,
    pub label: String,
    pub action_kind: String,
    pub simulation_stub: bool,
    #[serde(default = "default_empty_object")]
    pub arguments: serde_json::Value,
}

fn default_empty_object() -> serde_json::Value {
    serde_json::json!({})
}

/// Canonical 4-step pick-and-place sequence executed on the unified architecture.
pub fn default_demo_sequence() -> Vec<UnifiedSequenceStep> {
    vec![
        UnifiedSequenceStep {
            skill_id: "sim.home".into(),
            label: "回 Home / Home Robot".into(),
            action_kind: "home".into(),
            simulation_stub: false,
            arguments: serde_json::json!({}),
        },
        UnifiedSequenceStep {
            skill_id: "sim.reach_cube".into(),
            label: "接近方块 / Reach Cube".into(),
            action_kind: "reach_cube".into(),
            simulation_stub: false,
            arguments: serde_json::json!({}),
        },
        UnifiedSequenceStep {
            skill_id: "sim.grasp_cube".into(),
            label: "抓取方块 / Grasp Cube".into(),
            action_kind: "grasp_cube".into(),
            simulation_stub: false,
            arguments: serde_json::json!({}),
        },
        UnifiedSequenceStep {
            skill_id: "sim.place_target".into(),
            label: "放置到目标垫 / Place on Target".into(),
            action_kind: "place_target".into(),
            simulation_stub: false,
            arguments: serde_json::json!({}),
        },
    ]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SequenceRunPhase {
    #[default]
    Idle,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SequenceStepReceipt {
    pub index: usize,
    pub skill_id: String,
    pub label: String,
    pub simulation_stub: bool,
    pub observed_success: Option<bool>,
    pub message: String,
    #[serde(default)]
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UnifiedSequenceRun {
    pub run_id: String,
    pub name: String,
    pub engine: ExecutionEngineKind,
    pub profile_id: String,
    pub phase: SequenceRunPhase,
    pub total_steps: usize,
    pub completed_steps: usize,
    pub receipts: Vec<SequenceStepReceipt>,
    pub error: Option<String>,
}

/// Default or active DSIM free-camera orbit exported to the UI viewport.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DsimOrbitState {
    pub azimuth: f64,
    pub elevation: f64,
    pub distance: f64,
    pub lookat: [f64; 3],
}

/// Snapshot polled by the UI every frame.
#[derive(Clone, Debug)]
pub struct UnifiedOrchSnapshot {
    pub engine: ExecutionEngineKind,
    pub vr_source: VrInputSource,
    pub serial_leader: SerialLeaderConfig,
    pub profile_id: String,
    pub device_id: String,
    pub sim_loopback_active: bool,
    pub web_vr_url: Option<String>,
    pub release_stop_enabled: bool,
    pub pico4_webxr_url: Option<String>,
    pub pico4_pairing_url: Option<String>,
    pub pico4_paired_full_url: Option<String>,
    pub pico4_pairing_pin: Option<String>,
    pub pico4_lan_candidates: Vec<LanInterfaceCandidate>,
    pub pico4_selected_lan_ip: Option<String>,
    pub pico4_relay_mode: bool,
    pub pico4_relay_url: Option<String>,
    pub dsim_service: ManagedServiceStatus,
    pub pico4_service: ManagedServiceStatus,
    pub sim_env_starting_step: Option<String>,
    pub xr_headset_connected: bool,
    pub xr_headset_client: Option<String>,
    pub arp_endpoint: String,
    pub zenoh_endpoint: String,
    pub dsim_endpoint: String,
    pub dsim_backend_id: String,
    pub arp_state: ArpState,
    pub heartbeat_ok: bool,
    pub stop_confirmed: bool,
    pub last_stop_id: Option<String>,
    pub dsim_connected: bool,
    pub dsim_phase: String,
    pub dsim_frames: u64,
    pub dsim_sim_tick: u64,
    pub dsim_control_epoch: u64,
    pub dsim_preview: Option<Arc<NexusPreview>>,
    pub dsim_cameras: BTreeMap<String, Arc<NexusPreview>>,
    pub dsim_default_orbit: Option<DsimOrbitState>,
    pub dsim_active_orbit: Option<DsimOrbitState>,
    pub dsim_orbit_supported: bool,
    pub task: Option<CollectionTask>,
    pub guided_state: GuidedState,
    pub capture_stage: CaptureStage,
    pub home_seq: u64,
    pub start_gate_enforced: bool,
    pub start_gate: StartGateStatus,
    pub recorder_status: Option<RecorderStatus>,
    pub active_step_index: usize,
    pub completed_episodes: u32,
    pub vr_pose: SimVrPose,
    pub sim_workspace: SimWorkspaceState,
    pub sequence_run: UnifiedSequenceRun,
    pub review_settle_remaining_ms: u64,
    pub pending_next_episode: bool,
    pub tracking_status: Option<TrackingStatus>,
    pub last_gesture: Option<String>,
    pub last_action_source: Option<String>,
    pub latest_joint_names: Vec<String>,
    pub latest_joint_positions: Vec<f64>,
    pub last_saved_dataset_root: Option<PathBuf>,
    pub last_saved_local_episode: Option<(PathBuf, u64, String)>,
    pub status: String,
    pub last_error: Option<String>,
    pub last_error_code: Option<String>,
    pub last_error_status: Option<u16>,
    pub last_error_recoverable: Option<bool>,
    pub rearm_seq: u64,
    pub last_rearm_error: Option<String>,
    pub step_trace: Vec<String>,
}

impl Default for UnifiedOrchSnapshot {
    fn default() -> Self {
        Self {
            engine: ExecutionEngineKind::ArpZenohSim,
            vr_source: VrInputSource::PageSimulator,
            serial_leader: SerialLeaderConfig::default(),
            profile_id: "unitree_g1_23dof_dex1".into(),
            device_id: "g1-sim-01".into(),
            sim_loopback_active: false,
            web_vr_url: None,
            release_stop_enabled: false,
            pico4_webxr_url: None,
            pico4_pairing_url: None,
            pico4_paired_full_url: None,
            pico4_pairing_pin: None,
            pico4_lan_candidates: Vec::new(),
            pico4_selected_lan_ip: None,
            pico4_relay_mode: false,
            pico4_relay_url: None,
            dsim_service: ManagedServiceStatus::default(),
            pico4_service: ManagedServiceStatus::default(),
            sim_env_starting_step: None,
            xr_headset_connected: false,
            xr_headset_client: None,
            arp_endpoint: String::new(),
            zenoh_endpoint: String::new(),
            dsim_endpoint: String::new(),
            dsim_backend_id: String::new(),
            arp_state: ArpState::Disconnected,
            heartbeat_ok: false,
            stop_confirmed: true,
            last_stop_id: None,
            dsim_connected: false,
            dsim_phase: "disconnected".into(),
            dsim_frames: 0,
            dsim_sim_tick: 0,
            dsim_control_epoch: 1,
            dsim_preview: None,
            dsim_cameras: BTreeMap::new(),
            dsim_default_orbit: None,
            dsim_active_orbit: None,
            dsim_orbit_supported: false,
            task: None,
            guided_state: GuidedState::Idle,
            capture_stage: CaptureStage::Idle,
            home_seq: 0,
            start_gate_enforced: false,
            start_gate: StartGateStatus::default(),
            recorder_status: None,
            active_step_index: 0,
            completed_episodes: 0,
            vr_pose: SimVrPose::default(),
            sim_workspace: SimWorkspaceState::default(),
            sequence_run: UnifiedSequenceRun::default(),
            review_settle_remaining_ms: 0,
            pending_next_episode: false,
            tracking_status: None,
            last_gesture: None,
            last_action_source: None,
            latest_joint_names: Vec::new(),
            latest_joint_positions: Vec::new(),
            last_saved_dataset_root: None,
            last_saved_local_episode: None,
            status: "Idle · Ready to start zero-hardware Sim-VR loopback or connect DSIM/ARP".into(),
            last_error: None,
            last_error_code: None,
            last_error_status: None,
            last_error_recoverable: None,
            rearm_seq: 0,
            last_rearm_error: None,
            step_trace: Vec::new(),
        }
    }
}

impl UnifiedOrchSnapshot {
    /// Whether the 4-item 10 cm Start Alignment Gate is enforced right now.
    pub fn is_start_gate_active(&self) -> bool {
        self.xr_headset_connected || self.start_gate_enforced
    }

    /// Context-aware next-step operator prompt covering the full capture safety lifecycle.
    pub fn next_step_guidance(&self, en: bool) -> OperatorGuidance {
        let mk = |phase: &str, sev: &str, head: &str, detail: &str, act: &str| OperatorGuidance {
            phase_badge: phase.into(),
            severity: sev.into(),
            headline: head.into(),
            detail: detail.into(),
            recommended_action: act.into(),
        };
        if self.arp_state == ArpState::Estopped {
            return if en {
                mk(
                    "ESTOPPED",
                    "alarm",
                    "E-STOP latched — robot motion blocked",
                    "Verify the workspace is clear, then rearm & reset before re-calibrating XR.",
                    "Click Rearm & Reset -> Calibrate XR",
                )
            } else {
                mk(
                    "ESTOPPED",
                    "alarm",
                    "急停 E-STOP 已锁存，机械臂已阻断",
                    "确认工作区安全后点击「复位解除急停」，再重新标定 XR。",
                    "复位解除急停 → 标定 XR",
                )
            };
        }
        if !self.sim_loopback_active && self.arp_state == ArpState::Disconnected {
            return if en {
                mk(
                    "DISCONNECTED",
                    "info",
                    "Loopback / DSIM not connected",
                    "Start the zero-hardware Sim-VR loopback or connect a MuJoCo / Nexus DSIM server.",
                    "Click Start Sim Loopback",
                )
            } else {
                mk(
                    "DISCONNECTED",
                    "info",
                    "尚未启动仿真回环或连接 DSIM 引擎",
                    "先启动 ARP+Zenoh 仿真回环，或连接 MuJoCo / Nexus DSIM 服务。",
                    "启动仿真回环",
                )
            };
        }
        if self.vr_pose.tracking_state == TrackingState::Lost {
            return if en {
                mk(
                    "XR_LOST",
                    "alarm",
                    "XR tracking LOST — clutch refused",
                    "Bring both controllers into view (or reload the PICO 4 WebXR page), then re-calibrate.",
                    "Restore tracking -> Calibrate XR",
                )
            } else {
                mk(
                    "XR_LOST",
                    "alarm",
                    "XR 追踪丢失（LOST），已拒绝离合跟随",
                    "请把双手柄移回视野或刷新 PICO 4 页面，恢复 OK 后重新标定。",
                    "恢复追踪 → 标定 XR",
                )
            };
        }
        if !self.vr_pose.calibrated {
            return if en {
                mk(
                    "WAIT_CAL",
                    "warn",
                    "XR not calibrated yet",
                    "Face the robot direction, keep both Grips released, then press Calibrate XR.",
                    "Release Grips -> Calibrate XR",
                )
            } else {
                mk(
                    "WAIT_CAL",
                    "warn",
                    "头显尚未标定，请先标定 XR",
                    "面向机器人方向站定、双 Grip 保持松开，再点击「标定 XR」。",
                    "松开双 Grip → 标定 XR",
                )
            };
        }
        if self.guided_state == GuidedState::Recording {
            return if en {
                mk(
                    "RECORDING",
                    "ok",
                    "Recording in progress",
                    "Hold Grip to move arm and pull Trigger for gripper; release both Grips before pressing Right A to stop.",
                    "Release Grips -> Right A (Stop)",
                )
            } else {
                mk(
                    "RECORDING",
                    "ok",
                    "正在录制示教轨迹",
                    "按住 Grip 移动机械臂 + Trigger 控夹爪；完成后先松开双 Grip，再短按右 A 停止。",
                    "松开 Grip → 右 A 停止",
                )
            };
        }
        if self.guided_state == GuidedState::ReviewReady && self.review_settle_remaining_ms > 0 {
            let secs = (self.review_settle_remaining_ms as f64) / 1000.0;
            return if en {
                mk(
                    "REVIEW_SETTLE",
                    "warn",
                    "Review settle countdown active",
                    &format!("Short-press Right A to accept now, or wait {secs:.1}s before Hold Right B (1s) to discard."),
                    &format!("Right A (Save) | Wait {secs:.1}s for B"),
                )
            } else {
                mk(
                    "REVIEW_SETTLE",
                    "warn",
                    "审核静置倒计时中（防误丢弃）",
                    &format!("短按右 A 可立即采纳保存；静置还剩 {secs:.1}s 后才允许长按右 B 1s 丢弃。"),
                    &format!("右 A 采纳 | 等 {secs:.1}s 后右 B 丢弃"),
                )
            };
        }
        if self.guided_state == GuidedState::ReviewReady {
            return if en {
                mk(
                    "REVIEW_READY",
                    "warn",
                    "Ready for review",
                    "Short-press Right A to keep, save & home to ReadyToStart, or Hold Right B for 1s to discard & home.",
                    "Right A (Save & Home) | Hold B 1s (Discard & Home)",
                )
            } else {
                mk(
                    "REVIEW_READY",
                    "warn",
                    "待审核：采纳或丢弃",
                    "短按右 A 采纳保存并回 Home 待发；长按右 B 1 秒丢弃并回 Home 待发。",
                    "右 A 采纳回 Home | 长按 B 1s 丢弃回 Home",
                )
            };
        }
        if self.capture_stage == CaptureStage::ReadyToStart {
            if self.is_start_gate_active() && !self.start_gate.ready {
                let reason = self
                    .start_gate
                    .block_reason
                    .as_deref()
                    .unwrap_or("ALIGN_REQUIRED");
                return if en {
                    mk(
                        "ALIGN_HANDS",
                        "alarm",
                        &format!("Align hands within 10 cm ({reason})"),
                        "Release Grip/Trigger and bring both controllers inside the 10 cm ring, or short-press Left Y to re-center.",
                        "Move into 10cm ring | Left Y (Re-center)",
                    )
                } else {
                    mk(
                        "ALIGN_HANDS",
                        "alarm",
                        &format!("请归位双手至 10cm 内（{reason}）"),
                        "松开双 Grip/Trigger 并将双手移入 10cm 靶环，或短按左 Y 重定当前舒适基准。",
                        "归位 10cm 靶环 | 左 Y 重定基准",
                    )
                };
            }
            let ep = self.completed_episodes;
            return if en {
                mk(
                    "READY_TO_START",
                    "ok",
                    &if ep > 0 {
                        format!("Ready to start (saved {ep})")
                    } else {
                        "Ready to start".into()
                    },
                    "Robot homed & alignment ready. Short-press Right A or Space to start recording.",
                    "Right A / Space (Start Recording) | Left Y (Re-center)",
                )
            } else {
                mk(
                    "READY_TO_START",
                    "ok",
                    &if ep > 0 {
                        format!("已归位待发（已存 {ep} 条）")
                    } else {
                        "已归位待发，可以开始录制".into()
                    },
                    "机器人已回 Home 且对齐就绪。短按右 A 或 Space 开始录制。",
                    "右 A / Space 开始录制 | 左 Y 重定基准",
                )
            };
        }
        if self.guided_state == GuidedState::Uploaded || self.completed_episodes > 0 {
            let ep = self.completed_episodes;
            return if en {
                mk(
                    "UPLOADED",
                    "ok",
                    &format!("Saved {ep} episode(s)"),
                    "Short-press Right A to record another episode, or click Build QA Release to train.",
                    "Right A (Next Ep) | Build QA Release",
                )
            } else {
                mk(
                    "UPLOADED",
                    "ok",
                    &format!("已保存 {ep} 条有效数据"),
                    "短按右 A 继续录下一条，或点击「一键锁定发布版」进入远端训练闭环。",
                    "右 A 下一条 | 一键锁定发布版",
                )
            };
        }
        if en {
            mk(
                "READY",
                "ok",
                "Calibrated & ready to record",
                "Hold Grip anytime to test teleop (release stops immediately); short-press Right A to start recording.",
                "Right A (Start Recording)",
            )
        } else {
            mk(
                "READY",
                "ok",
                "已标定就绪，可以开始采集",
                "随时按住 Grip 遥操试动（松开即停）；短按右 A 开始录制。",
                "短按右 A 开始录制",
            )
        }
    }

    /// Format active task atomic steps for Studio's independent panel and Web VR strip.
    pub fn atomic_steps_summary(&self, en: bool) -> String {
        let Some(task) = &self.task else {
            return if en {
                "Atomic steps: (no task loaded)".into()
            } else {
                "原子步骤：（尚未加载任务）".into()
            };
        };
        if task.atomic_steps.is_empty() {
            return if en {
                "Atomic steps: (empty)".into()
            } else {
                "原子步骤：（空）".into()
            };
        }
        let total = task.atomic_steps.len();
        let parts: Vec<String> = task
            .atomic_steps
            .iter()
            .enumerate()
            .map(|(idx, step)| {
                let name = if step.display.trim().is_empty() {
                    step.label.as_str()
                } else {
                    step.display.as_str()
                };
                if idx == self.active_step_index {
                    format!("[{}/{}] ► {name}", idx + 1, total)
                } else if idx < self.active_step_index {
                    format!("[{}/{}] ✓ {name}", idx + 1, total)
                } else {
                    format!("[{}/{}] {name}", idx + 1, total)
                }
            })
            .collect();
        parts.join("  →  ")
    }

    /// Strip userinfo and any percent-decoded `token` query parameter before exposing PICO 4 URLs
    /// on unauthenticated endpoints or logs.
    pub(crate) fn sanitize_public_pico4_url(raw: &str) -> String {
        let trimmed = raw.trim();
        let Ok(mut parsed) = url::Url::parse(trimmed) else {
            return trimmed
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .to_string();
        };
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        if parsed.query().is_some()
            && parsed
                .query_pairs()
                .any(|(k, _)| k.eq_ignore_ascii_case("token"))
        {
            let kept: Vec<(String, String)> = parsed
                .query_pairs()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("token"))
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            if kept.is_empty() {
                parsed.set_query(None);
            } else {
                let mut pairs = parsed.query_pairs_mut();
                pairs.clear();
                for (k, v) in kept {
                    pairs.append_pair(&k, &v);
                }
            }
        }
        parsed.to_string()
    }

    /// Serialize the live snapshot for the embedded Web Virtual VR HTTP console
    /// without requiring `NexusPreview` to derive `Serialize`.
    pub fn to_web_json(&self) -> serde_json::Value {
        let mut out = serde_json::json!({
            "engine": self.engine,
            "vr_source": self.vr_source,
            "profile_id": self.profile_id,
            "device_id": self.device_id,
            "sim_loopback_active": self.sim_loopback_active,
            "web_vr_url": self.web_vr_url,
            "arp_endpoint": self.arp_endpoint,
            "zenoh_endpoint": self.zenoh_endpoint,
            "dsim_endpoint": self.dsim_endpoint,
            "dsim_backend_id": self.dsim_backend_id,
            "arp_state": self.arp_state_label(),
            "heartbeat_ok": self.heartbeat_ok,
            "last_stop_id": self.last_stop_id,
            "dsim_connected": self.dsim_connected,
            "dsim_phase": self.dsim_phase,
            "dsim_frames": self.dsim_frames,
            "dsim_sim_tick": self.dsim_sim_tick,
            "dsim_control_epoch": self.dsim_control_epoch,
            "has_dsim_preview": self.dsim_preview.is_some(),
            "dsim_preview_seq": self.dsim_preview.as_ref().map(|p| p.sequence).unwrap_or(0),
            "dsim_camera_seqs": self.dsim_cameras.iter().map(|(k, v)| (k.clone(), v.sequence)).collect::<BTreeMap<_, _>>(),
            "task": self.task,
            "guided_state": format!("{:?}", self.guided_state),
            "recorder_status": self.recorder_status,
            "active_step_index": self.active_step_index,
            "completed_episodes": self.completed_episodes,
            "vr_pose": self.vr_pose,
            "sim_workspace": self.sim_workspace,
            "sequence_run": self.sequence_run,
            "review_settle_remaining_ms": self.review_settle_remaining_ms,
            "pending_next_episode": self.pending_next_episode,
            "tracking_status": self.tracking_status,
            "last_gesture": self.last_gesture,
            "last_action_source": self.last_action_source,
            "latest_joint_names": self.latest_joint_names,
            "latest_joint_positions": self.latest_joint_positions,
            "last_saved_dataset_root": self.last_saved_dataset_root.as_ref().map(|p| p.display().to_string()),
            "status": self.status,
            "last_error": self.last_error,
            "last_error_code": self.last_error_code,
            "step_trace": self.step_trace,
        });
        if let serde_json::Value::Object(ref mut m) = out {
            m.insert("serial_leader".into(), serde_json::json!(self.serial_leader));
            m.insert(
                "task_title".into(),
                serde_json::json!(self.task.as_ref().map(|t| t.task_id.clone())),
            );
            m.insert("release_stop_enabled".into(), serde_json::json!(self.release_stop_enabled));
            m.insert("stop_confirmed".into(), serde_json::json!(self.stop_confirmed));
            m.insert("last_error_status".into(), serde_json::json!(self.last_error_status));
            m.insert("last_error_recoverable".into(), serde_json::json!(self.last_error_recoverable));
            m.insert(
                "pico4_webxr_url".into(),
                serde_json::json!(self.pico4_webxr_url.as_deref().map(Self::sanitize_public_pico4_url)),
            );
            m.insert("xr_headset_connected".into(), serde_json::json!(self.xr_headset_connected));
            m.insert("xr_headset_client".into(), serde_json::json!(self.xr_headset_client));
            m.insert("next_step_zh".into(), serde_json::json!(self.next_step_guidance(false)));
            m.insert("next_step_en".into(), serde_json::json!(self.next_step_guidance(true)));
            m.insert("atomic_steps_summary".into(), serde_json::json!(self.atomic_steps_summary(false)));
            m.insert("dsim_default_orbit".into(), serde_json::json!(self.dsim_default_orbit));
            m.insert("dsim_active_orbit".into(), serde_json::json!(self.dsim_active_orbit));
            m.insert("dsim_orbit_supported".into(), serde_json::json!(self.dsim_orbit_supported));
            m.insert("home_seq".into(), serde_json::json!(self.home_seq));
            m.insert("capture_stage".into(), serde_json::json!(format!("{:?}", self.capture_stage)));
            m.insert("start_gate_enforced".into(), serde_json::json!(self.start_gate_enforced));
            m.insert("start_gate".into(), serde_json::json!(self.start_gate));
            m.insert(
                "pico4_pairing_url".into(),
                serde_json::json!(self.pico4_pairing_url.as_deref().map(Self::sanitize_public_pico4_url)),
            );
            m.insert("pico4_relay_mode".into(), serde_json::json!(self.pico4_relay_mode));
            m.insert("dsim_service".into(), serde_json::json!(self.dsim_service));
            let mut pico4_service_sanitized = self.pico4_service.clone();
            pico4_service_sanitized.endpoint = pico4_service_sanitized
                .endpoint
                .as_deref()
                .map(Self::sanitize_public_pico4_url);
            m.insert("pico4_service".into(), serde_json::json!(pico4_service_sanitized));
            m.insert("sim_env_starting_step".into(), serde_json::json!(self.sim_env_starting_step));
        }
        out
    }
}

/// Intents accepted by [`UnifiedOrchService`].
#[derive(Clone, Debug)]
pub enum UnifiedOrchIntent {
    SelectEngine(ExecutionEngineKind),
    SelectVrSource(VrInputSource),
    SetSerialLeaderConfig(SerialLeaderConfig),
    SelectProfile {
        profile_id: String,
        device_id: String,
    },
    SetWebVrPort(u16),
    SetPico4WebXrEndpoint {
        url: Option<String>,
        headset_connected: bool,
        client_label: Option<String>,
        start_gate: Option<StartGateStatus>,
        synced_home_seq: Option<u64>,
        enforce_start_gate: Option<bool>,
    },
    StartSimLoopback {
        output_root: PathBuf,
        task_title: String,
        steps: Vec<String>,
        target_episodes: u32,
    },
    ConnectExternal {
        dsim_endpoint: Option<String>,
        arp_ws_url: Option<String>,
        arp_token: Option<String>,
        zenoh_endpoint: Option<String>,
        robot_id: String,
    },
    Disconnect,
    SimVrUpdatePose(SimVrPose),
    SimVrTriggerGesture(SimVrGesture),
    SimVrSetTrackingState(TrackingState),
    HomeRobot,
    NextEpisode,
    ControllerDiscard {
        pressed_early: bool,
    },
    RunSkillSequence {
        name: String,
        steps: Vec<UnifiedSequenceStep>,
        timeout_sim_s: f64,
    },
    CancelSkillSequence,
    TriggerEstop,
    RearmAndReset,
    /// Operator-authorized rearm that holds the host E-STOP latch until backend rearm
    /// succeeds, then atomically clears only `expected_epoch`.
    RearmWithHostEpoch {
        expected_epoch: u64,
    },
    SendDsimControl(String),
    SetDsimOrbit {
        azimuth: f64,
        elevation: f64,
        distance: f64,
        lookat: [f64; 3],
        reset: bool,
    },
    StartManagedSimEnvironment {
        output_root: PathBuf,
        task_title: String,
    },
    StopManagedSimEnvironment,
    StartManagedPico4Server {
        lan_ip: Option<String>,
        port: u16,
        public_relay_url: Option<String>,
    },
    StopManagedPico4Server,
    RotatePico4PairingPin,
}
