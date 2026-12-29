//! G08 — Reusable standalone teleoperation test session extracted from `unified_orchestration`.
//!
//! Shares the exact same `Pico4WebXrServer` (short URL + 6-digit PIN + WebXR pairing),
//! headset calibration, 10 cm anti-jump clutch, deadman grip enable (release-to-stop),
//! bounded joint command mapping (`SimVrPose::to_joint_command_clamped`), and E-STOP latch
//! as collection mode — strictly in **test-only** mode (`dataset_writes == 0`, `tasks_created == 0`).

use super::{
    pico4_xr::{Pico4ServerConfig, Pico4WebXrServer},
    service::WorkerMsg,
    SimVrGesture, SimVrPose, UnifiedOrchIntent, UnifiedOrchSnapshot, START_ALIGN_TOLERANCE_M,
};
use crate::managed_services::list_lan_ipv4_candidates;
use dorobot_studio_core::{arp_backend::ArpState, fleet_registry::normalize_zenoh_endpoint};
use std::{
    net::{TcpStream, ToSocketAddrs},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc, RwLock,
    },
    time::Duration,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TeleopTestMode {
    #[default]
    Sim,
    Physical {
        robot_id: String,
        display_name: String,
        endpoint: String,
        mac_confirmed: bool,
    },
}

impl TeleopTestMode {
    pub fn is_physical(&self) -> bool {
        matches!(self, Self::Physical { .. })
    }

    pub fn label(&self, zh: bool) -> String {
        match (self, zh) {
            (Self::Sim, true) => "仿真遥操测试 (Sim)".into(),
            (Self::Sim, false) => "Simulation Teleop Test (Sim)".into(),
            (
                Self::Physical {
                    display_name,
                    robot_id,
                    ..
                },
                true,
            ) => format!("实体机遥操测试 ({display_name} · {robot_id})"),
            (
                Self::Physical {
                    display_name,
                    robot_id,
                    ..
                },
                false,
            ) => format!("Physical Teleop Test ({display_name} · {robot_id})"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TeleopTestSnapshot {
    pub running: bool,
    pub mode: TeleopTestMode,
    pub profile_id: String,
    pub pairing_url: Option<String>,
    pub paired_full_url: Option<String>,
    pub pairing_pin: Option<String>,
    pub headset_connected: bool,
    pub headset_client: Option<String>,
    pub calibrated: bool,
    pub calibration_seq: u64,
    pub estop_latched: bool,
    pub anti_jump_blocked: bool,
    pub anti_jump_delta_m: f64,
    pub grip_active: bool,
    pub pose: SimVrPose,
    pub last_joint_names: Vec<String>,
    pub last_joint_positions: Vec<f64>,
    pub frames_applied: u64,
    pub frames_rejected_anti_jump: u64,
    pub serial_leader: super::SerialLeaderConfig,
    /// Hard invariant: teleop test never creates tasks or writes datasets.
    pub dataset_writes: u64,
    pub tasks_created: u64,
    pub physical_ready: bool,
    pub status: String,
    pub last_error: Option<String>,
}

impl Default for TeleopTestSnapshot {
    fn default() -> Self {
        Self {
            running: false,
            mode: TeleopTestMode::Sim,
            profile_id: "unitree_g1_23dof_dex1".into(),
            pairing_url: None,
            paired_full_url: None,
            pairing_pin: None,
            headset_connected: false,
            headset_client: None,
            calibrated: false,
            calibration_seq: 0,
            estop_latched: false,
            anti_jump_blocked: false,
            anti_jump_delta_m: 0.0,
            grip_active: false,
            pose: SimVrPose::default(),
            last_joint_names: Vec::new(),
            last_joint_positions: Vec::new(),
            frames_applied: 0,
            frames_rejected_anti_jump: 0,
            serial_leader: super::SerialLeaderConfig::default(),
            dataset_writes: 0,
            tasks_created: 0,
            physical_ready: false,
            status: "未启动（测试模式不创建任务、不写数据集）".into(),
            last_error: None,
        }
    }
}

pub struct TeleopTestSession {
    snap: TeleopTestSnapshot,
    shared_orch_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
    estop_pending: Arc<AtomicBool>,
    server: Option<Pico4WebXrServer>,
    cmd_rx: Option<Receiver<WorkerMsg>>,
    last_safe_left: [f32; 3],
    last_safe_right: [f32; 3],
    last_joints: Option<Vec<f64>>,
}

impl Default for TeleopTestSession {
    fn default() -> Self {
        Self::new("unitree_g1_23dof_dex1")
    }
}

impl Drop for TeleopTestSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn dist3_f64(a: [f32; 3], b: [f32; 3]) -> f64 {
    let dx = (a[0] - b[0]) as f64;
    let dy = (a[1] - b[1]) as f64;
    let dz = (a[2] - b[2]) as f64;
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn probe_endpoint_reachable(endpoint: &str, timeout: Duration) -> Result<(), String> {
    let norm = normalize_zenoh_endpoint(endpoint, 7447)?;
    let rest = norm
        .split_once('/')
        .map(|(_, r)| r)
        .unwrap_or(norm.as_str());
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port_str) = if let Some(after) = authority.strip_prefix('[') {
        let (h, tail) = after
            .split_once(']')
            .ok_or_else(|| format!("Invalid IPv6 endpoint: {norm}"))?;
        let p = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("Missing port in endpoint: {norm}"))?;
        (h, p)
    } else {
        authority
            .rsplit_once(':')
            .ok_or_else(|| format!("Missing port in endpoint: {norm}"))?
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("Invalid port in endpoint: {norm}"))?;
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host}:{port}: {e}"))?;
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(_) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(match last_err {
        Some(e) => format!("{host}:{port}: {e}"),
        None => format!("{host}:{port}: unreachable"),
    })
}

impl TeleopTestSession {
    pub fn new(profile_id: impl Into<String>) -> Self {
        let profile = profile_id.into();
        let default_pose = SimVrPose::default();
        let mut orch = UnifiedOrchSnapshot::default();
        orch.profile_id = profile.clone();
        orch.vr_pose = default_pose.clone();
        Self {
            snap: TeleopTestSnapshot {
                profile_id: profile,
                pose: default_pose.clone(),
                ..Default::default()
            },
            shared_orch_snap: Arc::new(RwLock::new(orch)),
            estop_pending: Arc::new(AtomicBool::new(false)),
            server: None,
            cmd_rx: None,
            last_safe_left: default_pose.left_xyz,
            last_safe_right: default_pose.right_xyz,
            last_joints: None,
        }
    }

    pub fn state(&self) -> &TeleopTestSnapshot {
        &self.snap
    }

    pub fn start(
        &mut self,
        mode: TeleopTestMode,
        profile_id: impl Into<String>,
        start_webxr: bool,
        port: u16,
        cert_dir: Option<PathBuf>,
    ) -> Result<(), String> {
        if dorobot_studio_core::whole_body::is_host_estop_latched() {
            self.trigger_estop();
            self.snap.running = false;
            let err =
                "Host E-STOP is latched; resume/standby before starting teleop test".to_string();
            self.snap.last_error = Some(err.clone());
            self.snap.status = err.clone();
            return Err(err);
        }
        self.stop();
        let profile = {
            let p = profile_id.into();
            if p.trim().is_empty() {
                "unitree_g1_23dof_dex1".into()
            } else {
                p.trim().to_string()
            }
        };

        let mut physical_ready = false;
        let status_msg;
        if let TeleopTestMode::Physical {
            ref endpoint,
            mac_confirmed,
            ref display_name,
            ..
        } = mode
        {
            if endpoint.starts_with("serial://") {
                let port = endpoint.trim_start_matches("serial://");
                if !mac_confirmed
                    || !dorobot_studio_core::fleet_registry::serial_port_exists_readonly(port)
                {
                    let err = format!(
                        "WAIT_DEVICE · 未检测到从臂串口 {port}（请连接 SO-100/SO-101 USB 机械臂后再启动实体机遥操测试）"
                    );
                    self.snap.last_error = Some(err.clone());
                    self.snap.status = err.clone();
                    return Err(err);
                }
                physical_ready = true;
                status_msg = format!(
                    "实体机串口遥操测试已启动（{display_name} · {port}；不创建任务/不写数据集）"
                );
            } else {
                if !mac_confirmed {
                    let err = "R1 硬件安全门禁：实体机遥操测试前须先核验物理 MAC 地址。".to_string();
                    self.snap.last_error = Some(err.clone());
                    self.snap.status = err.clone();
                    return Err(err);
                }
                match probe_endpoint_reachable(endpoint, Duration::from_millis(250)) {
                    Ok(()) => {
                        physical_ready = true;
                        status_msg = format!(
                            "实体机测试已启动（{display_name} 端口可达；须手动完成标定与握持使能，不创建任务/不写数据集）"
                        );
                    }
                    Err(err) => {
                        physical_ready = false;
                        status_msg = format!(
                            "WAIT_DEVICE：实体机链路未就绪（{err}）；仅可预演 WebXR 配对与安全门禁，不会下发真机控制"
                        );
                    }
                }
            }
        } else {
            status_msg = "仿真遥操测试已启动（请先完成标定；仅测试模式，不创建任务/不写数据集）".into();
        }

        let default_pose = SimVrPose::default();
        self.estop_pending.store(false, Ordering::SeqCst);
        self.last_safe_left = default_pose.left_xyz;
        self.last_safe_right = default_pose.right_xyz;
        self.last_joints = None;

        self.snap = TeleopTestSnapshot {
            running: true,
            mode,
            profile_id: profile.clone(),
            pairing_url: None,
            paired_full_url: None,
            pairing_pin: None,
            headset_connected: false,
            headset_client: None,
            calibrated: false,
            calibration_seq: 0,
            estop_latched: false,
            anti_jump_blocked: false,
            anti_jump_delta_m: 0.0,
            grip_active: false,
            pose: default_pose.clone(),
            last_joint_names: Vec::new(),
            last_joint_positions: Vec::new(),
            frames_applied: 0,
            frames_rejected_anti_jump: 0,
            serial_leader: super::SerialLeaderConfig::default(),
            dataset_writes: 0,
            tasks_created: 0,
            physical_ready,
            status: status_msg,
            last_error: None,
        };
        self.sync_shared_orch();

        if start_webxr {
            let lan_host = list_lan_ipv4_candidates(false)
                .first()
                .map(|c| c.ip.clone())
                .unwrap_or_else(|| "127.0.0.1".into());
            let tls_dir = cert_dir
                .unwrap_or_else(|| dorobot_studio_core::runtime::user_data().join("tls").join("pico4"));
            let cfg = Pico4ServerConfig {
                lan_host,
                bind_host: "0.0.0.0".into(),
                port,
                relay_url: None,
                cert_dir: tls_dir,
                fps: 20.0,
                jpeg_quality: 72,
            };
            let (tx, rx) = mpsc::channel();
            let pin_tx = tx.clone();
            match Pico4WebXrServer::start(
                cfg,
                Arc::clone(&self.shared_orch_snap),
                Arc::clone(&self.estop_pending),
                tx,
                move |info| {
                    let _ = pin_tx.send(WorkerMsg::Pico4PinUpdated(Some(info.pin_formatted.clone())));
                },
            ) {
                Ok(server) => {
                    let info = server.info.clone();
                    self.snap.pairing_url = Some(info.pairing_url);
                    self.snap.paired_full_url = Some(info.paired_full_url);
                    self.snap.pairing_pin = Some(info.pin_formatted);
                    self.server = Some(server);
                    self.cmd_rx = Some(rx);
                }
                Err((zh, en)) => {
                    self.snap.last_error = Some(format!("{zh} ({en})"));
                    self.snap.status = format!("WebXR 服务启动失败：{zh}");
                    self.snap.running = false;
                    return Err(en);
                }
            }
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(mut srv) = self.server.take() {
            srv.stop();
        }
        self.cmd_rx = None;
        self.estop_pending.store(false, Ordering::SeqCst);
        self.snap.running = false;
        self.snap.estop_latched = false;
        self.snap.calibrated = false;
        self.snap.anti_jump_blocked = false;
        self.snap.anti_jump_delta_m = 0.0;
        self.snap.grip_active = false;
        let default_pose = SimVrPose::default();
        self.snap.pose = default_pose.clone();
        self.last_safe_left = default_pose.left_xyz;
        self.last_safe_right = default_pose.right_xyz;
        self.snap.last_joint_names.clear();
        self.snap.last_joint_positions.clear();
        self.snap.headset_connected = false;
        self.snap.headset_client = None;
        self.snap.pairing_url = None;
        self.snap.paired_full_url = None;
        self.snap.pairing_pin = None;
        self.snap.status = "测试已停止（端点待命 · 0 Hz · 未创建任务/未写数据集）".into();
        self.sync_shared_orch();
    }

    pub fn rotate_pin(&mut self) -> Option<String> {
        let srv = self.server.as_ref()?;
        let info = srv.rotate_pairing_pin("manual");
        self.snap.pairing_pin = Some(info.pin_formatted.clone());
        self.snap.paired_full_url = Some(srv.paired_full_url());
        self.snap.status = format!("已轮换 6 位配对 PIN：{}", info.pin_formatted);
        Some(info.pin_formatted)
    }

    pub fn calibrate(&mut self) -> Result<(), String> {
        if dorobot_studio_core::whole_body::is_host_estop_latched() {
            self.trigger_estop();
            return Err("Host E-STOP is latched; resume/standby before calibrating".into());
        }
        if !self.snap.running {
            return Err("Teleop test session is not running".into());
        }
        if self.snap.estop_latched || self.estop_pending.load(Ordering::SeqCst) {
            return Err("E-STOP is latched; clear E-STOP before calibrating".into());
        }
        self.snap.calibrated = true;
        self.snap.calibration_seq = self.snap.calibration_seq.saturating_add(1);
        self.snap.pose.calibrated = true;
        self.snap.pose.calibration_seq = self.snap.calibration_seq;
        self.last_safe_left = self.snap.pose.left_xyz;
        self.last_safe_right = self.snap.pose.right_xyz;
        self.snap.anti_jump_blocked = false;
        self.snap.anti_jump_delta_m = 0.0;
        self.snap.status = format!(
            "已完成头显/手柄标定（seq={}），10cm 防跳变基准已锁定",
            self.snap.calibration_seq
        );
        self.sync_shared_orch();
        Ok(())
    }

    /// Apply one VR pose sample through calibration, deadman grip, 10 cm anti-jump clutch, and E-STOP gates.
    /// Returns `Ok(true)` if motion was applied, `Ok(false)` if held frozen by a safety gate.
    pub fn apply_pose(&mut self, incoming: SimVrPose) -> Result<bool, String> {
        if dorobot_studio_core::whole_body::is_host_estop_latched() {
            self.trigger_estop();
            return Ok(false);
        }
        if !self.snap.running {
            return Err("Teleop test session is not running".into());
        }
        if self.snap.estop_latched || self.estop_pending.load(Ordering::SeqCst) {
            self.trigger_estop();
            return Ok(false);
        }
        if !self.snap.calibrated {
            self.snap.grip_active = false;
            self.snap.status = "未标定：请先执行头显/手柄标定（当前姿态已保持冻结）".into();
            return Ok(false);
        }

        let clean = incoming.sanitized();
        // Deadman grip enable: release-to-stop freezes arm pose and gripper immediately.
        if !clean.left_grip_held && !clean.right_grip_held {
            self.snap.pose.left_grip_held = false;
            self.snap.pose.right_grip_held = false;
            self.snap.grip_active = false;
            self.snap.anti_jump_blocked = false;
            self.snap.anti_jump_delta_m = 0.0;
            self.snap.status = "松手即停：未按住 Grip 握持使能，姿态保持静止".into();
            self.sync_shared_orch();
            return Ok(false);
        }

        // 10 cm anti-jump clutch check per gripped hand.
        let dl = if clean.left_grip_held {
            dist3_f64(clean.left_xyz, self.last_safe_left)
        } else {
            0.0
        };
        let dr = if clean.right_grip_held {
            dist3_f64(clean.right_xyz, self.last_safe_right)
        } else {
            0.0
        };
        let max_delta = dl.max(dr);
        if max_delta > START_ALIGN_TOLERANCE_M {
            self.snap.anti_jump_blocked = true;
            self.snap.anti_jump_delta_m = max_delta;
            self.snap.grip_active = false;
            self.snap.frames_rejected_anti_jump = self.snap.frames_rejected_anti_jump.saturating_add(1);
            self.snap.status = format!(
                "10cm 防跳变阻断：突变 {:.1}cm > 10.0cm（请松手回基准或重新标定）",
                max_delta * 100.0
            );
            self.sync_shared_orch();
            return Ok(false);
        }

        self.snap.anti_jump_blocked = false;
        self.snap.anti_jump_delta_m = max_delta;
        self.snap.pose.head_yaw_deg = clean.head_yaw_deg;
        self.snap.pose.head_pitch_deg = clean.head_pitch_deg;
        self.snap.pose.left_grip_held = clean.left_grip_held;
        self.snap.pose.right_grip_held = clean.right_grip_held;
        self.snap.pose.tracking_state = clean.tracking_state;

        if clean.left_grip_held {
            self.snap.pose.left_xyz = clean.left_xyz;
            self.snap.pose.left_gripper = clean.left_gripper;
            self.last_safe_left = clean.left_xyz;
        }
        if clean.right_grip_held {
            self.snap.pose.right_xyz = clean.right_xyz;
            self.snap.pose.right_gripper = clean.right_gripper;
            self.last_safe_right = clean.right_xyz;
        }
        self.snap.grip_active = true;

        match self
            .snap
            .pose
            .to_joint_command_clamped(&self.snap.profile_id, self.last_joints.as_deref())
        {
            Ok((names, positions)) => {
                self.snap.last_joint_names = names;
                self.last_joints = Some(positions.clone());
                self.snap.last_joint_positions = positions;
            }
            Err(err) => {
                self.snap.last_error = Some(err.to_string());
                self.snap.status = format!("关节映射错误：{err}");
                self.sync_shared_orch();
                return Err(err.to_string());
            }
        }
        self.snap.frames_applied = self.snap.frames_applied.saturating_add(1);
        self.snap.status = format!(
            "遥操跟手中（帧={}，Δ={:.1}cm，仅测试不写数据集）",
            self.snap.frames_applied,
            max_delta * 100.0
        );
        self.sync_shared_orch();
        Ok(true)
    }

    pub fn trigger_estop(&mut self) {
        self.estop_pending.store(true, Ordering::SeqCst);
        self.snap.estop_latched = true;
        self.snap.grip_active = false;
        self.snap.pose.left_grip_held = false;
        self.snap.pose.right_grip_held = false;
        self.snap.status = "⏸ 已急停：运动输出已切断，当前位姿与帧数据已保留（可直接离页或点击恢复待命）".into();
        if let Ok(mut g) = self.shared_orch_snap.write() {
            g.arp_state = ArpState::Estopped;
            g.vr_pose = self.snap.pose.clone();
        }
    }

    pub fn clear_estop(&mut self) {
        self.estop_pending.store(false, Ordering::SeqCst);
        self.snap.estop_latched = false;
        self.snap.calibrated = false;
        self.snap.pose.calibrated = false;
        self.snap.anti_jump_blocked = false;
        self.snap.anti_jump_delta_m = 0.0;
        self.snap.grip_active = false;
        self.snap.status = "已解除急停：请重新标定后再按住 Grip 恢复测试".into();
        if let Ok(mut g) = self.shared_orch_snap.write() {
            g.arp_state = ArpState::Disconnected;
            g.vr_pose = self.snap.pose.clone();
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut msgs = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.cmd_rx {
            loop {
                match rx.try_recv() {
                    Ok(msg) => msgs.push(msg),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.cmd_rx = None;
        }
        let changed = !msgs.is_empty();
        for msg in msgs {
            match msg {
                WorkerMsg::Pico4PinUpdated(pin) => {
                    self.snap.pairing_pin = pin;
                    if let Some(srv) = &self.server {
                        self.snap.paired_full_url = Some(srv.paired_full_url());
                    }
                }
                WorkerMsg::Intent {
                    intent: UnifiedOrchIntent::TriggerEstop,
                    ..
                } => self.trigger_estop(),
                WorkerMsg::Intent {
                    intent: UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr),
                    ..
                } => {
                    let _ = self.calibrate();
                }
                WorkerMsg::Intent {
                    intent: UnifiedOrchIntent::SimVrUpdatePose(pose),
                    ..
                } => {
                    let _ = self.apply_pose(pose);
                }
                WorkerMsg::Intent {
                    intent:
                        UnifiedOrchIntent::SetPico4WebXrEndpoint {
                            headset_connected,
                            client_label,
                            ..
                        },
                    ..
                } => {
                    self.snap.headset_connected = headset_connected;
                    self.snap.headset_client = client_label;
                }
                // Explicitly ignore all task/dataset/recording intents in test-only mode.
                _ => {}
            }
        }
        changed
    }

    fn sync_shared_orch(&self) {
        if let Ok(mut g) = self.shared_orch_snap.write() {
            g.profile_id = self.snap.profile_id.clone();
            g.vr_pose = self.snap.pose.clone();
            g.arp_state = if self.snap.estop_latched {
                ArpState::Estopped
            } else if self.snap.running {
                ArpState::Connected
            } else {
                ArpState::Disconnected
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g08_teleop_test_enforces_calibration_10cm_anti_jump_deadman_estop_and_zero_dataset_writes() {
        let _estop_guard = crate::HostEstopTestGuard::acquire();
        let mut session = TeleopTestSession::new("unitree_g1_23dof_dex1");
        session
            .start(
                TeleopTestMode::Sim,
                "unitree_g1_23dof_dex1",
                false,
                0,
                None,
            )
            .unwrap();

        // 1. Uncalibrated pose must be blocked
        let mut p = SimVrPose::default();
        p.left_grip_held = true;
        p.left_xyz = [0.32, 0.20, 1.00];
        assert!(!session.apply_pose(p.clone()).unwrap());
        assert_eq!(session.state().frames_applied, 0);

        // 2. Calibrate -> deadman grip released freezes pose
        session.calibrate().unwrap();
        let mut rel = SimVrPose::default();
        rel.left_xyz = [0.34, 0.20, 1.00];
        rel.left_gripper = 0.8;
        rel.left_grip_held = false;
        assert!(!session.apply_pose(rel).unwrap());
        assert_eq!(session.state().pose.left_xyz, [0.30, 0.20, 1.00]);
        assert!(!session.state().grip_active);

        // 3. Safe +4cm gripped move applies and computes bounded joint command
        let mut safe = SimVrPose::default();
        safe.left_grip_held = true;
        safe.left_xyz = [0.34, 0.20, 1.00];
        safe.left_gripper = 0.75;
        assert!(session.apply_pose(safe).unwrap());
        assert_eq!(session.state().frames_applied, 1);
        assert_eq!(session.state().pose.left_xyz, [0.34, 0.20, 1.00]);
        assert_eq!(session.state().pose.left_gripper, 0.75);
        assert!(!session.state().last_joint_positions.is_empty());

        // 4. +18cm jump rejected by 10cm anti-jump clutch (pose held frozen)
        let mut jump = SimVrPose::default();
        jump.left_grip_held = true;
        jump.left_xyz = [0.52, 0.20, 1.00];
        assert!(!session.apply_pose(jump).unwrap());
        assert!(session.state().anti_jump_blocked);
        assert_eq!(session.state().frames_rejected_anti_jump, 1);
        assert_eq!(session.state().pose.left_xyz, [0.34, 0.20, 1.00]);

        // 5. E-STOP latches and blocks motion until clear + recalibrate
        session.trigger_estop();
        assert!(session.state().estop_latched);
        let mut post_estop = SimVrPose::default();
        post_estop.left_grip_held = true;
        post_estop.left_xyz = [0.35, 0.20, 1.00];
        assert!(!session.apply_pose(post_estop.clone()).unwrap());
        assert_eq!(session.state().pose.left_xyz, [0.34, 0.20, 1.00]);

        session.clear_estop();
        assert!(!session.state().estop_latched);
        assert!(!session.state().calibrated);
        assert!(!session.apply_pose(post_estop).unwrap());

        session.calibrate().unwrap();
        let mut after_rearm = SimVrPose::default();
        after_rearm.left_grip_held = true;
        after_rearm.left_xyz = [0.36, 0.20, 1.00];
        assert!(session.apply_pose(after_rearm).unwrap());

        // 6. Hard invariant: zero dataset writes & zero task creation
        assert_eq!(session.state().dataset_writes, 0);
        assert_eq!(session.state().tasks_created, 0);
        session.trigger_estop();
        assert!(session.state().estop_latched);
        // Stop after E-STOP clears latch cleanly (zero leftover rearm state).
        session.stop();
        assert!(!session.state().running);
        assert!(!session.state().estop_latched);
        assert!(!session.estop_pending.load(Ordering::SeqCst));
    }

    #[test]
    fn red_green_v203_host_estop_blocks_teleop_start_calibrate_and_pose() {
        let _estop_guard = crate::HostEstopTestGuard::acquire();
        let mut session = TeleopTestSession::new("unitree_g1_23dof_dex1");
        session
            .start(
                TeleopTestMode::Sim,
                "unitree_g1_23dof_dex1",
                false,
                0,
                None,
            )
            .unwrap();
        session.calibrate().unwrap();

        dorobot_studio_core::whole_body::trigger_host_estop("host_hotkey_estop");
        let start_err = session.start(
            TeleopTestMode::Sim,
            "unitree_g1_23dof_dex1",
            false,
            0,
            None,
        );
        assert!(start_err.is_err(), "teleop start MUST fail while host E-STOP is latched");
        assert!(!session.state().running);
        assert!(session.state().estop_latched);
        assert!(session.calibrate().is_err());
        let mut p = SimVrPose::default();
        p.left_grip_held = true;
        assert!(!session.apply_pose(p).unwrap());

        dorobot_studio_core::whole_body::clear_host_estop();
        session.clear_estop();
        session
            .start(
                TeleopTestMode::Sim,
                "unitree_g1_23dof_dex1",
                false,
                0,
                None,
            )
            .unwrap();
        assert!(session.state().running);
        session.stop();
    }

    #[test]
    fn g08_teleop_test_physical_enforces_r1_mac_gate_and_honest_wait_device() {
        let _estop_guard = crate::HostEstopTestGuard::acquire();
        let mut session = TeleopTestSession::new("unitree_g1_23dof_dex1_real");
        let unconfirmed = TeleopTestMode::Physical {
            robot_id: "g1-real-01".into(),
            display_name: "G1 Lab".into(),
            endpoint: "tcp/127.0.0.1:1".into(),
            mac_confirmed: false,
        };
        assert!(session
            .start(unconfirmed, "unitree_g1_23dof_dex1_real", false, 0, None)
            .is_err());

        // Pick a closed loopback port for honest WAIT_DEVICE verification.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);
        let confirmed = TeleopTestMode::Physical {
            robot_id: "g1-real-01".into(),
            display_name: "G1 Lab".into(),
            endpoint: format!("tcp/127.0.0.1:{closed_port}"),
            mac_confirmed: true,
        };
        session
            .start(confirmed, "unitree_g1_23dof_dex1_real", false, 0, None)
            .unwrap();
        assert!(!session.state().physical_ready);
        assert!(session.state().status.contains("WAIT_DEVICE"));
        assert_eq!(session.state().dataset_writes, 0);
        assert_eq!(session.state().tasks_created, 0);
        session.stop();
    }

    #[test]
    fn g08_teleop_test_real_pico4_webxr_server_starts_rotates_pin_and_stops() {
        let _estop_guard = crate::HostEstopTestGuard::acquire();
        let cert_dir =
            std::env::temp_dir().join(format!("dorobot_g08_teleop_tls_{}", uuid::Uuid::new_v4()));
        let mut session = TeleopTestSession::new("unitree_g1_23dof_dex1");
        session
            .start(
                TeleopTestMode::Sim,
                "unitree_g1_23dof_dex1",
                true,
                0,
                Some(cert_dir.clone()),
            )
            .unwrap();

        let url = session.state().pairing_url.clone().unwrap();
        assert!(url.starts_with("https://"), "unexpected pairing url: {url}");
        let pin1 = session.state().pairing_pin.clone().unwrap();
        assert_eq!(pin1.chars().filter(|c| c.is_ascii_digit()).count(), 6);
        let pin2 = session.rotate_pin().unwrap();
        assert_eq!(pin2.chars().filter(|c| c.is_ascii_digit()).count(), 6);
        assert_ne!(pin1, pin2);

        session.stop();
        assert!(!session.state().running);
        assert!(session.state().pairing_url.is_none());
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[test]
    fn red_green_r22_teleop_stop_clears_stale_pose_and_reports_standby() {
        let _estop_guard = crate::HostEstopTestGuard::acquire();
        let mut session = TeleopTestSession::new("unitree_g1_23dof_dex1");
        session
            .start(TeleopTestMode::Sim, "unitree_g1_23dof_dex1", false, 0, None)
            .unwrap();
        session.calibrate().unwrap();
        let mut p = session.state().pose.clone();
        p.left_grip_held = true;
        p.left_xyz[0] += 0.04;
        assert!(session.apply_pose(p.clone()).unwrap());
        p.left_xyz[0] += 0.20;
        assert!(!session.apply_pose(p).unwrap());
        assert!(session.state().anti_jump_blocked);

        session.stop();
        assert!(!session.state().running);
        assert!(!session.state().calibrated);
        assert!(!session.state().anti_jump_blocked);
        assert_eq!(session.state().pose.left_xyz, SimVrPose::default().left_xyz);
        assert!(session.state().last_joint_positions.is_empty());
        assert!(
            session.state().status.contains("0 Hz"),
            "expected standby 0 Hz status, got: {}",
            session.state().status
        );
    }
}
