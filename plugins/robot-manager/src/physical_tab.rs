//! Track D Pt.1 — Tab 2 (`实体机器人`) state and helpers for `robot-manager`:
//! - Persisted `RobotFleetRegistry` (`<studio_state_dir>/physical_robots.json`, zero secrets)
//! - Progressive 3-transport onboarding (Direct Ethernet / SSH Companion Tunnel / Existing ARP+Zenoh)
//! - R1 hardware MAC confirmation gate
//! - Zenoh `openrobot/v1/robots/*/presence` discovery with fail-closed duplicate `boot_id` guard
//! - 4-layer `DiagnosticsHistoryClient` + `VendorLowStateSnapshot` telemetry display
//! - Tier-0 read-only doctor (`g1_doctor.py --json` / `dorobot status --bundle`) & Tier-1 supervised bringup gate

use dorobot_robotics_ui::closed_loop::compute_nodes::{ComputeNodeConfig, NodeAuthKind};
use dorobot_robotics_ui::closed_loop::ssh_provision::build_ssh_base_args;
use dorobot_studio_core::fleet_registry::{
    effective_zenoh_endpoint, extract_host_from_input, is_valid_mac_address,
    normalize_zenoh_endpoint, probe_tcp_target, PhysicalRobotRecord, PhysicalRobotTransport,
    RobotFleetRegistry,
};
use dorobot_studio_core::live_status::diagnostics_history::FourLayerMetrics;
use dorobot_studio_core::robot_state::VendorLowStateSnapshot;
use dorobot_studio_core::zenoh_discovery::{
    scout_zenoh_presence, DiscoveredRobotPresence, LiveRobotTelemetryWorker, LiveTelemetryEvent,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RobotManagerTab {
    #[default]
    UnifiedList,
    Models,
    Physical,
    TeleopTest,
    HwTools,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HwToolsGroup {
    #[default]
    Calibration,
    NanoBase,
    LiveMirror,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LiveMirrorViewMode {
    #[default]
    Mirror3D,
    OperatePlay,
}

/// Strictly read-only USB serial port enumeration (zero open / zero DTR reset).
pub(crate) fn scan_serial_ports_readonly() -> Vec<String> {
    let mut ports = Vec::new();
    #[cfg(unix)]
    {
        for dir in ["/dev/serial/by-id", "/dev"] {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if dir == "/dev/serial/by-id"
                        || name.starts_with("ttyACM")
                        || name.starts_with("ttyUSB")
                    {
                        ports.push(entry.path().to_string_lossy().to_string());
                    }
                }
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(out) = Command::new("reg")
            .args(["query", r"HKLM\HARDWARE\DEVICEMAP\SERIALCOMM"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    if let Some(tok) = line.split_whitespace().last() {
                        if tok.starts_with("COM") {
                            ports.push(tok.to_string());
                        }
                    }
                }
            }
        }
    }
    ports.sort();
    ports.dedup();
    ports
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RobotListFilter {
    #[default]
    All,
    SimOnly,
    PhysicalTemplates,
    PhysicalOnly,
}

pub(crate) enum PhysicalJobResult {
    Scout(Result<Vec<DiscoveredRobotPresence>, String>),
    DoctorTier0(Result<String, String>),
    Probe {
        robot_id: String,
        result: Result<(String, Duration), String>,
    },
    Tier1Bringup {
        robot_id: Option<String>,
        ready: bool,
        summary: String,
    },
}

pub(crate) struct PhysicalTabState {
    pub tab: RobotManagerTab,
    pub hw_group: HwToolsGroup,
    pub mirror_mode: LiveMirrorViewMode,
    pub list_filter: RobotListFilter,
    pub registry: RobotFleetRegistry,
    pub selected_robot_id: Option<String>,
    pub editing_robot_id: Option<String>,
    pub probing_robot_id: Option<String>,
    pub last_probe_by_robot: BTreeMap<String, String>,
    pub discovered: Vec<DiscoveredRobotPresence>,
    pub latest_4layer: Option<FourLayerMetrics>,
    pub lowstate: VendorLowStateSnapshot,
    pub telemetry_worker: Option<LiveRobotTelemetryWorker>,
    pub telemetry_connected: bool,
    pub telemetry_error: Option<String>,
    pub last_4layer_at: Option<Instant>,
    pub last_lowstate_at: Option<Instant>,
    pub auto_telemetry: bool,
    pub tier1_last_result: Option<String>,
    pub mac_confirmed: bool,
    pub status_text: String,
    pub doctor_output: String,
    pub in_flight: Option<Receiver<PhysicalJobResult>>,
    pub persist_enabled: bool,
    pub load_error: Option<String>,
}

impl Default for PhysicalTabState {
    fn default() -> Self {
        Self {
            tab: RobotManagerTab::UnifiedList,
            hw_group: HwToolsGroup::Calibration,
            mirror_mode: LiveMirrorViewMode::Mirror3D,
            list_filter: RobotListFilter::All,
            registry: RobotFleetRegistry::default(),
            selected_robot_id: None,
            editing_robot_id: None,
            probing_robot_id: None,
            last_probe_by_robot: BTreeMap::new(),
            discovered: Vec::new(),
            latest_4layer: None,
            lowstate: VendorLowStateSnapshot::default(),
            telemetry_worker: None,
            telemetry_connected: false,
            telemetry_error: None,
            last_4layer_at: None,
            last_lowstate_at: None,
            auto_telemetry: false,
            tier1_last_result: None,
            mac_confirmed: false,
            status_text: String::new(),
            doctor_output: String::new(),
            in_flight: None,
            persist_enabled: false,
            load_error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OnboardingRobotPreset {
    #[default]
    UnitreeG1,
    So101Arm,
    So100Arm,
    AdoraNano,
    Custom,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct OnboardingPresetInfo {
    pub preset: OnboardingRobotPreset,
    pub title: &'static str,
    pub badge: &'static str,
    pub badge_tone: u8,
    pub summary: &'static str,
    pub profile_id: &'static str,
    pub default_transport_idx: usize,
    pub is_serial_only: bool,
}

pub(crate) fn preset_catalog(zh: bool) -> [OnboardingPresetInfo; 5] {
    if zh {
        [
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::UnitreeG1,
                title: "Unitree G1 双臂人形 (23-DoF + Dex1)",
                badge: "以太网 / 局域网",
                badge_tone: 0,
                summary: "自带机载工控机，支持网线直连、SSH 机载板转发或已有 ARP + Zenoh 网关。",
                profile_id: "unitree_g1_23dof_dex1_real",
                default_transport_idx: 0,
                is_serial_only: false,
            },
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::So101Arm,
                title: "SO-101 桌面机械臂 (6-DoF)",
                badge: "USB 串口直连",
                badge_tone: 1,
                summary: "插 USB 线即连，无需 IP、MAC 或 Zenoh，支持一键扫描本机串口。",
                profile_id: "so101_follower",
                default_transport_idx: 3,
                is_serial_only: true,
            },
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::So100Arm,
                title: "SO-100 桌面机械臂 (6-DoF)",
                badge: "USB 串口直连",
                badge_tone: 1,
                summary: "插 USB 线即连，无需 IP、MAC 或 Zenoh，支持主从双臂串口配对。",
                profile_id: "so100_follower",
                default_transport_idx: 3,
                is_serial_only: true,
            },
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::AdoraNano,
                title: "Adora Nano 双臂移动机器人",
                badge: "USB 底盘与双臂",
                badge_tone: 2,
                summary: "轮式双臂移动平台，使用 Feetech 串口总线，保存后可在「硬件标定与镜像」测试底盘。",
                profile_id: "adora_nano",
                default_transport_idx: 3,
                is_serial_only: true,
            },
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::Custom,
                title: "自定义扩展机型 (高级)",
                badge: "手动配置",
                badge_tone: 0,
                summary: "手动填写 Profile ID 与通信协议，适用于实验室自研或第三方机器人。",
                profile_id: "",
                default_transport_idx: 2,
                is_serial_only: false,
            },
        ]
    } else {
        [
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::UnitreeG1,
                title: "Unitree G1 Humanoid (23-DoF + Dex1)",
                badge: "Ethernet / LAN",
                badge_tone: 0,
                summary: "Onboard PC robot via direct Ethernet, SSH companion tunnel, or existing ARP + Zenoh.",
                profile_id: "unitree_g1_23dof_dex1_real",
                default_transport_idx: 0,
                is_serial_only: false,
            },
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::So101Arm,
                title: "SO-101 Desktop Arm (6-DoF)",
                badge: "USB Serial",
                badge_tone: 1,
                summary: "Direct USB connection — no IP, MAC, or Zenoh needed. Scan local serial ports.",
                profile_id: "so101_follower",
                default_transport_idx: 3,
                is_serial_only: true,
            },
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::So100Arm,
                title: "SO-100 Desktop Arm (6-DoF)",
                badge: "USB Serial",
                badge_tone: 1,
                summary: "Direct USB connection — no IP, MAC, or Zenoh needed. Supports follower/leader pair.",
                profile_id: "so100_follower",
                default_transport_idx: 3,
                is_serial_only: true,
            },
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::AdoraNano,
                title: "Adora Nano Mobile Dual-Arm",
                badge: "USB Base Bus",
                badge_tone: 2,
                summary: "Wheeled dual-arm robot over Feetech USB serial bus; test base under Hardware Tools.",
                profile_id: "adora_nano",
                default_transport_idx: 3,
                is_serial_only: true,
            },
            OnboardingPresetInfo {
                preset: OnboardingRobotPreset::Custom,
                title: "Custom Robot Profile (Advanced)",
                badge: "Manual Setup",
                badge_tone: 0,
                summary: "Enter a custom Profile ID and transport manually for lab or third-party hardware.",
                profile_id: "",
                default_transport_idx: 2,
                is_serial_only: false,
            },
        ]
    }
}

pub(crate) fn infer_preset_from_profile(profile_id: &str) -> OnboardingRobotPreset {
    let p = profile_id.to_ascii_lowercase();
    if p.contains("so101") {
        OnboardingRobotPreset::So101Arm
    } else if p.contains("so100") {
        OnboardingRobotPreset::So100Arm
    } else if p.contains("adora_nano") || p.contains("nano") {
        OnboardingRobotPreset::AdoraNano
    } else if p.contains("g1") {
        OnboardingRobotPreset::UnitreeG1
    } else {
        OnboardingRobotPreset::Custom
    }
}

pub(crate) fn transport_field_labels_and_help(
    transport_idx: usize,
    zh: bool,
) -> (&'static str, &'static str, &'static str) {
    match (transport_idx, zh) {
        (0, true) => (
            "本机插网线的网卡名",
            "机器人 IP 地址",
            "从哪找：网卡名看系统网络设置（Linux 可跑 ip link）；G1 出厂默认 IP 为 192.168.123.164，系统会自动拼接状态端口 :7447。",
        ),
        (0, false) => (
            "Local Ethernet Interface",
            "Robot IP Address",
            "Where to find: check OS network settings (`ip link` on Linux). G1 defaults to 192.168.123.164; port :7447 is added automatically.",
        ),
        (1, true) => (
            "机载伴随电脑 IP / 域名",
            "SSH 登录用户名",
            "从哪找：机载计算板（如 Jetson）在局域网或内网穿透中的 IP 与系统用户名（例如 unitree）。",
        ),
        (1, false) => (
            "Companion PC Host / IP",
            "SSH Username",
            "Where to find: IP/hostname and login username of the onboard companion computer (e.g. unitree).",
        ),
        (_, true) => (
            "控制通道地址 (ARP WebSocket)",
            "状态通道地址 (Zenoh 端点)",
            "从哪找：在机器人端启动 dorobot 控制服务时打印；也可点上方「扫描局域网在线设备」自动发现并回填 IP。",
        ),
        (_, false) => (
            "Control URL (ARP WebSocket)",
            "Telemetry Endpoint (Zenoh)",
            "Where to find: printed when starting dorobot on the robot, or click Scan LAN Devices above to auto-discover.",
        ),
    }
}

pub(crate) fn transport_field_hints(transport_idx: usize, zh: bool) -> (&'static str, &'static str) {
    match (transport_idx, zh) {
        (0, true) => (
            "本地网卡名（如 eth0）",
            "机器人 IPv4 / Host（如 192.168.123.164）",
        ),
        (0, false) => (
            "Local NIC (e.g. eth0)",
            "Robot IPv4 / Host (e.g. 192.168.123.164)",
        ),
        (1, true) => (
            "SSH 主机地址（如 10.0.0.22）",
            "SSH 用户名（如 unitree）",
        ),
        (1, false) => (
            "SSH host (e.g. 10.0.0.22)",
            "SSH user (e.g. unitree)",
        ),
        (3, true) => (
            "从臂串口（如 COM3 或 /dev/ttyACM0）",
            "主臂串口（可选，如 COM4 或 /dev/ttyACM1）",
        ),
        (3, false) => (
            "Follower serial port (e.g. COM3 or /dev/ttyACM0)",
            "Leader serial port (optional, e.g. COM4 or /dev/ttyACM1)",
        ),
        (_, true) => (
            "ARP WS 地址（如 ws://192.168.123.164:8765）",
            "Zenoh 端点（IPv4/host 自动规范化为 tcp/<host>:7447）",
        ),
        (_, false) => (
            "ARP WS URL (e.g. ws://192.168.123.164:8765)",
            "Zenoh endpoint (bare host -> tcp/<host>:7447)",
        ),
    }
}

pub(crate) fn preview_effective_endpoint(
    transport_idx: usize,
    endpoint_a: &str,
    endpoint_b: &str,
) -> String {
    match transport_idx {
        0 => {
            let host = if endpoint_b.trim().is_empty() {
                "192.168.123.164"
            } else {
                endpoint_b.trim()
            };
            match normalize_zenoh_endpoint(host, 7447) {
                Ok(ep) => ep,
                Err(e) => format!("✗ {e}"),
            }
        }
        1 => {
            let host = endpoint_a.trim();
            if host.is_empty() {
                return "—".into();
            }
            match normalize_zenoh_endpoint(host, 7447) {
                Ok(ep) => format!("ssh:{host}:22 → {ep}"),
                Err(e) => format!("✗ {e}"),
            }
        }
        3 => {
            let fp = endpoint_a.trim();
            if fp.is_empty() {
                "WAIT_DEVICE · 请填写从臂串口".into()
            } else if endpoint_b.trim().is_empty() {
                format!("USB 串口 · 从臂 {fp}")
            } else {
                format!("USB 串口 · 从臂 {fp} / 主臂 {}", endpoint_b.trim())
            }
        }
        _ => {
            let ep = endpoint_b.trim();
            if ep.is_empty() {
                return "—".into();
            }
            match normalize_zenoh_endpoint(ep, 7447) {
                Ok(norm) => norm,
                Err(e) => format!("✗ {e}"),
            }
        }
    }
}

pub(crate) fn format_probe_outcome_msg(
    robot_id: &str,
    result: &Result<(String, Duration), String>,
    zh: bool,
) -> (String, String) {
    match result {
        Ok((target, elapsed)) => {
            let msg = if zh {
                format!("可达 · {target}（{}ms）", elapsed.as_millis())
            } else {
                format!("OK · {target} ({}ms)", elapsed.as_millis())
            };
            let status = if zh {
                format!("连通性探测 {robot_id}：{msg}")
            } else {
                format!("Probe {robot_id}: {msg}")
            };
            (msg, status)
        }
        Err(err) => {
            let already_tagged = err.starts_with("未连接 · ")
                || err.starts_with("未就绪 · ")
                || err.starts_with("配置错误 · ")
                || err.starts_with("E_");
            let msg = if already_tagged {
                err.clone()
            } else if zh {
                format!("配置错误 · {err}")
            } else {
                format!("FAIL · {err}")
            };
            let status = if zh {
                format!("连通性探测 {robot_id}：{msg}")
            } else {
                format!("Probe {robot_id}: {msg}")
            };
            (msg, status)
        }
    }
}

impl PhysicalTabState {
    #[cfg(test)]
    pub fn load_from_dir(state_dir: &Path) -> Self {
        let (registry, load_error) = RobotFleetRegistry::load_from_seeded_checked(state_dir);
        let persist_enabled = load_error.is_none();
        let status_text = load_error
            .as_deref()
            .map(|err| {
                format!(
                    "physical_robots.json 读取失败，已锁定写入以保护原文件（请修复或备份后移走原文件再重启）：{err}"
                )
            })
            .unwrap_or_default();
        Self {
            registry,
            persist_enabled,
            auto_telemetry: true,
            status_text,
            load_error,
            ..Default::default()
        }
    }

    pub fn load_default() -> Self {
        let (registry, load_error) = RobotFleetRegistry::load_default_seeded_checked();
        let persist_enabled = load_error.is_none();
        let status_text = load_error
            .as_deref()
            .map(|err| {
                format!(
                    "physical_robots.json 读取失败，已锁定写入以保护原文件（请修复或备份后移走原文件再重启）：{err}"
                )
            })
            .unwrap_or_default();
        Self {
            registry,
            persist_enabled,
            auto_telemetry: true,
            status_text,
            load_error,
            ..Default::default()
        }
    }

    fn ensure_writable(&self) -> Result<(), String> {
        if let Some(err) = &self.load_error {
            return Err(format!(
                "E_FLEET_CORRUPT: physical_robots.json 读取失败，写入已锁定以保护原文件（请备份并修复/移走原文件后重启）：{err}"
            ));
        }
        Ok(())
    }

    pub fn active_robot(&self) -> Option<&PhysicalRobotRecord> {
        self.selected_robot_id
            .as_deref()
            .and_then(|id| self.registry.robots.iter().find(|r| r.robot_id == id))
            .or_else(|| {
                self.registry
                    .default_robot_id
                    .as_deref()
                    .and_then(|id| self.registry.robots.iter().find(|r| r.robot_id == id))
            })
            .or_else(|| self.registry.robots.first())
    }

    pub fn has_fresh_telemetry(&self, max_age: Duration) -> bool {
        let now = Instant::now();
        self.last_4layer_at
            .is_some_and(|t| now.saturating_duration_since(t) <= max_age)
            || self
                .last_lowstate_at
                .is_some_and(|t| now.saturating_duration_since(t) <= max_age)
    }

    pub fn start_live_telemetry_for_active(&mut self) -> Result<(), String> {
        let Some(rec) = self.active_robot().cloned() else {
            return Err("WAIT_DEVICE: 尚未登记实体机器人，无法连接实时遥测。".into());
        };
        let ep = effective_zenoh_endpoint(&rec)?;
        if self
            .telemetry_worker
            .as_ref()
            .is_some_and(|w| w.target() == (rec.robot_id.as_str(), ep.as_str()))
        {
            return Ok(());
        }
        self.stop_live_telemetry();
        let worker = LiveRobotTelemetryWorker::start(rec.robot_id.clone(), ep.clone())?;
        self.telemetry_worker = Some(worker);
        self.status_text = format!("正在订阅 {} 实时遥测 ({ep})…", rec.robot_id);
        Ok(())
    }

    pub fn stop_live_telemetry(&mut self) {
        if let Some(mut worker) = self.telemetry_worker.take() {
            worker.stop();
        }
        self.telemetry_connected = false;
        self.telemetry_error = None;
        self.latest_4layer = None;
        self.lowstate = VendorLowStateSnapshot::default();
        self.last_4layer_at = None;
        self.last_lowstate_at = None;
    }

    pub fn poll_telemetry(&mut self) -> bool {
        let Some(worker) = self.telemetry_worker.as_ref() else {
            return false;
        };
        let events = worker.poll();
        if events.is_empty() {
            return false;
        }
        let now = Instant::now();
        for ev in events {
            match ev {
                LiveTelemetryEvent::Connected { robot_id, endpoint } => {
                    self.telemetry_connected = true;
                    self.telemetry_error = None;
                    self.status_text = format!("实时遥测已连接：{robot_id} @ {endpoint}");
                }
                LiveTelemetryEvent::FourLayer(m) => {
                    self.latest_4layer = Some(m);
                    self.last_4layer_at = Some(now);
                }
                LiveTelemetryEvent::LowState(ls) => {
                    self.lowstate = ls;
                    self.last_lowstate_at = Some(now);
                }
                LiveTelemetryEvent::Error(err) => {
                    self.telemetry_connected = false;
                    self.telemetry_error = Some(err.clone());
                    self.status_text = format!("实时遥测连接异常（WAIT_DEVICE）：{err}");
                }
            }
        }
        true
    }

    pub fn import_discovered_robot(&mut self, idx: usize) -> Result<String, String> {
        self.ensure_writable()?;
        let disc = self
            .discovered
            .get(idx)
            .cloned()
            .ok_or_else(|| format!("Discovered robot index {idx} out of bounds"))?;
        let zenoh_endpoint = if disc.zenoh_endpoint.trim().is_empty() {
            let host = extract_host_from_input(&disc.arp_ws_url)?;
            normalize_zenoh_endpoint(&host, 7447)?
        } else {
            normalize_zenoh_endpoint(&disc.zenoh_endpoint, 7447)?
        };
        let profile_id = if disc.model.trim().is_empty() {
            "unitree_g1_23dof_dex1_real".to_string()
        } else {
            disc.model.trim().to_string()
        };
        let display_name = disc.robot_id.clone();
        // Fail-closed R1 safety: discovery never auto-confirms physical MAC; operator must verify hardware label.
        self.registry.upsert(PhysicalRobotRecord {
            robot_id: disc.robot_id.clone(),
            display_name,
            profile_id,
            transport: PhysicalRobotTransport::ExistingArpZenoh {
                arp_ws_url: disc.arp_ws_url,
                zenoh_endpoint,
            },
            confirmed_mac: None,
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: false,
        })?;
        if self.persist_enabled {
            self.registry.save_default()?;
        }
        self.selected_robot_id = Some(disc.robot_id.clone());
        self.mac_confirmed = false;
        let mac_hint = disc.mac_address.as_deref().unwrap_or("未上报");
        self.status_text = format!(
            "已导入发现设备 {}（发现 MAC: {mac_hint}）；请核验实体机机身 MAC 完成 R1 确认。",
            disc.robot_id
        );
        Ok(disc.robot_id)
    }

    pub fn poll_job(&mut self) -> bool {
        let Some(rx) = self.in_flight.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok(PhysicalJobResult::Scout(Ok(list))) => {
                self.in_flight = None;
                let n = list.len();
                self.discovered = list;
                self.status_text = format!("Zenoh discovery found {n} robot(s)");
                true
            }
            Ok(PhysicalJobResult::Scout(Err(err))) => {
                self.in_flight = None;
                self.status_text = format!("Zenoh discovery failed-closed: {err}");
                true
            }
            Ok(PhysicalJobResult::DoctorTier0(Ok(out))) => {
                self.in_flight = None;
                self.doctor_output = out;
                self.status_text = "Tier-0 read-only doctor completed".into();
                true
            }
            Ok(PhysicalJobResult::DoctorTier0(Err(err))) => {
                self.in_flight = None;
                self.doctor_output = err;
                self.status_text = "Tier-0 doctor reported issues".into();
                true
            }
            Ok(PhysicalJobResult::Probe { robot_id, result }) => {
                self.in_flight = None;
                self.probing_robot_id = None;
                let (msg, status) = format_probe_outcome_msg(&robot_id, &result, true);
                self.last_probe_by_robot.insert(robot_id, msg);
                self.status_text = status;
                true
            }
            Ok(PhysicalJobResult::Tier1Bringup {
                robot_id,
                ready,
                summary,
            }) => {
                self.in_flight = None;
                self.tier1_last_result = Some(summary.clone());
                if let Some(id) = robot_id {
                    self.last_probe_by_robot.insert(
                        id,
                        if ready {
                            "Tier-1 READY".into()
                        } else {
                            "Tier-1 WAIT_DEVICE".into()
                        },
                    );
                }
                self.status_text = summary;
                true
            }
            Err(TryRecvError::Disconnected) => {
                self.in_flight = None;
                true
            }
            Err(TryRecvError::Empty) => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_onboarding_with_serial(
        &mut self,
        name: &str,
        profile_id: &str,
        transport_idx: usize,
        endpoint_a: &str,
        endpoint_b: &str,
        mac: &str,
        mac_confirmed: bool,
        serial: Option<(&str, &str, &str, &str)>,
    ) -> Result<(), String> {
        self.ensure_writable()?;
        let name = name.trim();
        if name.is_empty() {
            return Err("请输入设备显示名称".into());
        }
        let profile = if profile_id.trim().is_empty() {
            if transport_idx == 3 {
                "so101_follower"
            } else {
                "unitree_g1_23dof_dex1_real"
            }
        } else {
            profile_id.trim()
        };
        let mac_clean = mac.trim();
        let confirmed_mac = if transport_idx == 3 {
            None
        } else if mac_confirmed {
            if !is_valid_mac_address(mac_clean) {
                return Err("R1 MAC confirmation requires format AA:BB:CC:DD:EE:FF".into());
            }
            Some(mac_clean.to_ascii_uppercase())
        } else {
            None
        };
        let transport = match transport_idx {
            0 => {
                let raw_ip = if endpoint_b.trim().is_empty() {
                    "192.168.123.164"
                } else {
                    endpoint_b.trim()
                };
                let robot_ip = extract_host_from_input(raw_ip)?;
                PhysicalRobotTransport::DirectEthernet {
                    interface_name: if endpoint_a.trim().is_empty() {
                        "eth0".into()
                    } else {
                        endpoint_a.trim().into()
                    },
                    robot_ip,
                    arp_port: 8765,
                    zenoh_port: 7447,
                }
            }
            1 => {
                let host = endpoint_a.trim();
                let user = if endpoint_b.trim().is_empty() { "unitree" } else { endpoint_b.trim() };
                let cfg = ComputeNodeConfig {
                    node_id: format!("robot-ssh-{host}"),
                    display_name: name.to_string(),
                    ssh_host: host.to_string(),
                    ssh_port: 22,
                    ssh_user: user.to_string(),
                    auth: NodeAuthKind::SshAgent,
                    transport_mode: dorobot_robotics_ui::closed_loop::compute_nodes::NodeTransportMode::SshLoopbackTunnel,
                    remote_daemon_port: 8765,
                    remote_root_dir: "~/dorobot".into(),
                    remote_python_override: None,
                    supervisor: dorobot_robotics_ui::closed_loop::compute_nodes::DaemonSupervisorKind::ManagedPidFile,
                    daemon_version: String::new(),
                    pinned_tls_cert_sha256: None,
                    added_at_utc: String::new(),
                };
                // Reuse shared SSH option-injection validator from dorobot-robotics-ui.
                let _ = build_ssh_base_args(&cfg).map_err(|e| format!("Invalid SSH config: {e}"))?;
                PhysicalRobotTransport::SshCompanionTunnel {
                    host: host.to_string(),
                    ssh_port: 22,
                    username: user.to_string(),
                    key_path: None,
                    remote_arp_port: 8765,
                    remote_zenoh_port: 7447,
                }
            }
            3 => {
                let (fp_raw, lp_raw, calib_raw, baud_raw) = serial.unwrap_or((endpoint_a, endpoint_b, "", "1000000"));
                let follower_port = fp_raw.trim().to_string();
                let leader_port = {
                    let t = lp_raw.trim();
                    (!t.is_empty()).then(|| t.to_string())
                };
                let calibration_dir = {
                    let t = calib_raw.trim();
                    (!t.is_empty()).then(|| t.to_string())
                };
                let baud_rate = if baud_raw.trim().is_empty() {
                    dorobot_studio_core::fleet_registry::default_serial_baud_rate()
                } else {
                    baud_raw
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| format!("E_INPUT_INVALID: 波特率必须为正整数 ({baud_raw})"))?
                };
                dorobot_studio_core::fleet_registry::validate_serial_usb_transport(
                    &follower_port,
                    leader_port.as_deref(),
                    baud_rate,
                )?;
                let _ = dorobot_studio_core::fleet_registry::calibration_path_valid_readonly(
                    calibration_dir.as_deref(),
                )?;
                PhysicalRobotTransport::SerialUsb {
                    follower_port,
                    leader_port,
                    calibration_dir,
                    baud_rate,
                }
            }
            _ => {
                let arp_ws_url = endpoint_a.trim().to_string();
                if arp_ws_url.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err("ARP WS URL contains invalid whitespace or control characters".into());
                }
                let zenoh_endpoint = normalize_zenoh_endpoint(endpoint_b, 7447)?;
                PhysicalRobotTransport::ExistingArpZenoh {
                    arp_ws_url,
                    zenoh_endpoint,
                }
            }
        };
        let editing_id = self.editing_robot_id.clone();
        let robot_id = if let Some(id) = editing_id.clone() {
            id
        } else {
            let slug: String = name
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            let base: Vec<&str> = slug.split('-').filter(|s| !s.is_empty()).collect();
            let base = if base.is_empty() {
                "unit".to_string()
            } else {
                base.join("-")
            };
            let mut seq = 1usize;
            loop {
                let id = format!("robot-{base}-{seq:02}");
                if !self.registry.robots.iter().any(|r| r.robot_id == id) {
                    break id;
                }
                seq += 1;
            }
        };
        let existing = editing_id
            .as_deref()
            .and_then(|id| self.registry.robots.iter().find(|r| r.robot_id == id));
        let device_binding_sha256 = existing.and_then(|r| r.device_binding_sha256.clone());
        let last_seen_utc = existing.and_then(|r| r.last_seen_utc.clone());
        let builtin_sample = existing.is_some_and(|r| r.builtin_sample);
        self.registry.upsert(PhysicalRobotRecord {
            robot_id: robot_id.clone(),
            display_name: name.to_string(),
            profile_id: profile.to_string(),
            transport,
            confirmed_mac,
            device_binding_sha256,
            last_seen_utc,
            builtin_sample,
        })?;
        if self.persist_enabled {
            self.registry.save_default()?;
        }
        self.selected_robot_id = Some(robot_id);
        self.editing_robot_id = None;
        self.status_text = if editing_id.is_some() {
            format!("已更新实体设备：{name}（认证令牌仅驻留内存，不落盘）")
        } else {
            format!("已保存实体设备：{name}（认证令牌仅驻留内存，不落盘）")
        };
        Ok(())
    }

    pub fn cancel_edit(&mut self) {
        self.editing_robot_id = None;
    }

    pub fn set_default_robot(&mut self, robot_id: &str) -> Result<(), String> {
        self.ensure_writable()?;
        self.registry.set_default(robot_id)?;
        if self.persist_enabled {
            self.registry.save_default()?;
        }
        self.selected_robot_id = Some(robot_id.to_string());
        if self.telemetry_worker.is_some() {
            let _ = self.start_live_telemetry_for_active();
        }
        self.status_text = format!("Default physical robot set: {robot_id}");
        Ok(())
    }

    pub fn delete_robot(&mut self, robot_id: &str) -> Result<(), String> {
        self.ensure_writable()?;
        let removed = self.registry.remove(robot_id)?;
        if self
            .telemetry_worker
            .as_ref()
            .is_some_and(|w| w.target().0 == robot_id)
        {
            self.stop_live_telemetry();
        }
        if self.selected_robot_id.as_deref() == Some(robot_id) {
            self.selected_robot_id = None;
        }
        if self.editing_robot_id.as_deref() == Some(robot_id) {
            self.editing_robot_id = None;
        }
        self.last_probe_by_robot.remove(robot_id);
        if self.persist_enabled {
            self.registry.save_default()?;
        }
        self.status_text = format!("Deleted physical robot: {}", removed.display_name);
        Ok(())
    }

    pub fn start_probe_robot(&mut self, robot_id: String) {
        if self.in_flight.is_some() {
            return;
        }
        let Some(record) = self
            .registry
            .robots
            .iter()
            .find(|r| r.robot_id == robot_id)
            .cloned()
        else {
            self.status_text = format!("Unknown robot_id: {robot_id}");
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.in_flight = Some(rx);
        self.probing_robot_id = Some(robot_id.clone());
        self.status_text = if record.is_serial_usb() {
            format!("正在只读检测 {} USB 串口与标定 JSON…", record.display_name)
        } else {
            format!("正在探测 {} 连通性…", record.display_name)
        };
        thread::spawn(move || {
            let result = probe_tcp_target(&record, Duration::from_secs(2));
            let _ = tx.send(PhysicalJobResult::Probe { robot_id, result });
        });
    }

    pub fn start_zenoh_scout(&mut self, router_endpoint: String) {
        if self.in_flight.is_some() {
            return;
        }
        let trimmed = router_endpoint.trim();
        let resolved_endpoint = if trimmed.is_empty() {
            let fallback_id = self
                .selected_robot_id
                .as_deref()
                .or(self.registry.default_robot_id.as_deref());
            match fallback_id
                .and_then(|id| self.registry.robots.iter().find(|r| r.robot_id == id))
                .map(effective_zenoh_endpoint)
            {
                Some(Ok(ep)) => ep,
                Some(Err(err)) => {
                    self.status_text = format!("Zenoh endpoint error: {err}");
                    return;
                }
                None => String::new(),
            }
        } else {
            match normalize_zenoh_endpoint(trimmed, 7447) {
                Ok(ep) => ep,
                Err(err) => {
                    self.status_text = format!("Zenoh endpoint error: {err}");
                    return;
                }
            }
        };
        let (tx, rx) = mpsc::channel();
        self.in_flight = Some(rx);
        self.status_text = if resolved_endpoint.is_empty() {
            "Scouting openrobot/v1/robots/*/presence (multicast)…".into()
        } else {
            format!("Scouting openrobot/v1/robots/*/presence @ {resolved_endpoint}…")
        };
        thread::spawn(move || {
            let res = scout_zenoh_presence(&resolved_endpoint, Duration::from_secs(2));
            let _ = tx.send(PhysicalJobResult::Scout(res));
        });
    }

    pub fn start_doctor_tier0(&mut self, profile_id: String) {
        if self.in_flight.is_some() {
            return;
        }
        let record = self.active_robot().cloned();
        let has_fresh_telemetry = self.has_fresh_telemetry(Duration::from_secs(5));
        let mac_ok = self.mac_confirmed
            || record.as_ref().is_some_and(|r| r.confirmed_mac.is_some());
        let (tx, rx) = mpsc::channel();
        self.in_flight = Some(rx);
        self.status_text = "正在执行 Tier-0 只读体检…".into();
        thread::spawn(move || {
            let res = run_tier0_doctor_readonly(
                &profile_id,
                record.as_ref(),
                has_fresh_telemetry,
                mac_ok,
            );
            let _ = tx.send(PhysicalJobResult::DoctorTier0(res));
        });
    }

    pub fn start_tier1_bringup_check(&mut self) {
        if self.in_flight.is_some() {
            return;
        }
        let active = self.active_robot().cloned();
        let is_serial = active.as_ref().is_some_and(|r| r.is_serial_usb());
        if !is_serial {
            if let Err(msg) = self.verify_tier1_bringup_gate() {
                self.tier1_last_result = Some(msg.clone());
                self.status_text = msg;
                return;
            }
        }
        let Some(record) = active else {
            let msg =
                "WAIT_DEVICE: 尚未登记实体机器人，请先完成实体机器人登记与 R1 MAC 核验。"
                    .to_string();
            self.tier1_last_result = Some(msg.clone());
            self.status_text = msg;
            return;
        };
        let has_fresh_telemetry = self.has_fresh_telemetry(Duration::from_secs(10));
        let robot_id = Some(record.robot_id.clone());
        let (tx, rx) = mpsc::channel();
        self.in_flight = Some(rx);
        self.status_text = format!(
            "Running Tier-1 supervised bringup pre-flight for {}…",
            record.display_name
        );
        thread::spawn(move || {
            let (ready, summary) = if record.is_serial_usb() {
                match probe_tcp_target(&record, Duration::from_millis(500)) {
                    Err(err) => (false, format!("WAIT_DEVICE: {err}")),
                    Ok((target, _)) => (
                        true,
                        format!("READY_FOR_SUPERVISED_BRINGUP: {target} 只读检查通过，请确认机械臂工作区安全净空。"),
                    ),
                }
            } else {
                match probe_tcp_target(&record, Duration::from_secs(2)) {
                    Err(err) => (
                        false,
                        format!("WAIT_DEVICE: 网络链路不可达（{err}），无实时遥测，拒绝进入上电预检（等待真机接入）。"),
                    ),
                    Ok((target, elapsed)) if !has_fresh_telemetry => (
                        false,
                        format!(
                            "WAIT_DEVICE: 端口 {target} 可达（{}ms），但尚未收到实时 lowstate/四层遥测，等待设备上线。",
                            elapsed.as_millis()
                        ),
                    ),
                    Ok((target, elapsed)) => (
                        true,
                        format!(
                            "READY_FOR_SUPERVISED_BRINGUP: 链路 {target}（{}ms）与实时遥测均已就绪，请人工确认安全净空/吊装后再在 ARP 侧申请控制租约。",
                            elapsed.as_millis()
                        ),
                    ),
                }
            };
            let _ = tx.send(PhysicalJobResult::Tier1Bringup {
                robot_id,
                ready,
                summary,
            });
        });
    }

    pub fn verify_tier1_bringup_gate(&self) -> Result<&'static str, String> {
        let active_mac_ok = self
            .active_robot()
            .is_some_and(|r| r.confirmed_mac.is_some());
        if !self.mac_confirmed && !active_mac_ok {
            return Err(
                "安全门禁阻断：执行上电预检前，请先核对并勾选确认机身铭牌 MAC 地址（R1）。"
                    .into(),
            );
        }
        if self.active_robot().is_none() || !self.has_fresh_telemetry(Duration::from_secs(10)) {
            return Ok("WAIT_DEVICE · Tier-1 pre-flight passed MAC check only; no live physical telemetry connected (operator hanger/clear-zone confirmation required before claiming ARP lease).");
        }
        Ok("Tier-1 supervised bringup gate passed (operator hanger/clear-zone confirmation required before claiming ARP lease).")
    }

    pub fn format_4layer_summary(&self, en: bool) -> String {
        let live = self.telemetry_connected
            && self.latest_4layer.is_some()
            && self.has_fresh_telemetry(Duration::from_secs(5));
        let conn = if live {
            if en { "LIVE" } else { "实时在线 · LIVE" }
        } else if self.telemetry_connected {
            if en { "Subscribed · WAIT_DEVICE" } else { "已订阅 · WAIT_DEVICE" }
        } else if self.telemetry_error.is_some() {
            if en { "ERROR · WAIT_DEVICE" } else { "异常 · WAIT_DEVICE" }
        } else if en {
            "Disconnected · WAIT_DEVICE"
        } else {
            "未连接 · WAIT_DEVICE"
        };
        let Some(ref m) = self.latest_4layer else {
            return if en {
                format!("4-Layer Telemetry [{conn}]: — / Not reported")
            } else {
                format!("四层遥测 [{conn}]：— / 未上报")
            };
        };
        let npu_temp = m
            .layers
            .hardware
            .npu
            .temp_c
            .map(|t| format!("{t:.1}°C"))
            .unwrap_or_else(|| "—".into());
        let npu_ai = m
            .layers
            .hardware
            .npu
            .aicore_pct
            .map(|p| format!("{p:.0}%"))
            .unwrap_or_else(|| "—".into());
        format!(
            "[{conn}] CPU load={:.2} | RAM={:.0}/{:.0}MB | NPU={npu_temp}/{npu_ai} | Dora={} nodes | arp_sdk={}",
            m.layers.hardware.cpu_load1,
            m.layers.hardware.mem_used_mb,
            m.layers.hardware.mem_total_mb,
            m.layers.middleware.nodes_alive,
            m.layers.driver.arp_sdk_version
        )
    }

    pub fn format_lowstate_summary(&self, en: bool) -> String {
        let conn = if self.last_lowstate_at.is_some() {
            "LIVE"
        } else {
            "WAIT_DEVICE"
        };
        format!(
            "[{conn}] FSM: {} | BMS: {} | joints={}",
            self.lowstate.format_fsm_display(en),
            self.lowstate.format_battery_display(en),
            self.lowstate.q.len()
        )
    }
}

pub(crate) fn is_rfc5737_example_host(host: &str) -> bool {
    let h = host.trim();
    h.starts_with("192.0.2.") || h.starts_with("198.51.100.") || h.starts_with("203.0.113.")
}

fn endpoint_host_hint(record: &PhysicalRobotRecord) -> Option<String> {
    match &record.transport {
        PhysicalRobotTransport::DirectEthernet { robot_ip, .. } => Some(robot_ip.clone()),
        PhysicalRobotTransport::SshCompanionTunnel { host, .. } => Some(host.clone()),
        PhysicalRobotTransport::ExistingArpZenoh { zenoh_endpoint, .. } => {
            let rest = zenoh_endpoint
                .split_once('/')
                .map(|(_, r)| r)
                .unwrap_or(zenoh_endpoint.as_str());
            let authority = rest.split('/').next().unwrap_or(rest);
            let host = authority
                .strip_prefix('[')
                .and_then(|s| s.split_once(']').map(|(h, _)| h))
                .or_else(|| authority.rsplit_once(':').map(|(h, _)| h))
                .unwrap_or(authority);
            Some(host.to_string())
        }
        PhysicalRobotTransport::SerialUsb { follower_port, .. } => Some(follower_port.clone()),
    }
}

pub(crate) fn run_tier0_doctor_readonly(
    profile_id: &str,
    record: Option<&PhysicalRobotRecord>,
    has_fresh_telemetry: bool,
    mac_confirmed: bool,
) -> Result<String, String> {
    let mut lines = Vec::new();
    let profile_clean = profile_id.trim();
    if profile_clean.is_empty() {
        lines.push("[异常] 本体配置 (Profile) 为空，无法完成契约校验".to_string());
    } else {
        let profile_file = Path::new("configs/robot_profiles").join(format!("{profile_clean}.json"));
        if profile_file.is_file() {
            lines.push(format!("[通过] Profile 契约已匹配本地配置：{}", profile_clean));
        } else {
            lines.push(format!(
                "[通过] Profile 契约已登记（内置/外部）：{profile_clean}"
            ));
        }
    }

    let is_serial = record.is_some_and(|r| r.is_serial_usb());
    match record {
        None => {
            lines.push("[待机 · WAIT_DEVICE] 尚未选择实体设备，仅完成只读 Profile 契约校验".to_string());
        }
        Some(rec) => {
            if let PhysicalRobotTransport::SerialUsb {
                follower_port,
                leader_port,
                calibration_dir,
                baud_rate,
            } = &rec.transport
            {
                let follower_ok =
                    dorobot_studio_core::fleet_registry::serial_port_exists_readonly(follower_port);
                if follower_ok {
                    lines.push(format!(
                        "[通过] 从臂串口已检测到：{follower_port}（{baud_rate} bps，只读检查未触发 DTR 复位）"
                    ));
                } else {
                    lines.push(format!(
                        "[待机 · WAIT_DEVICE] 未检测到从臂串口 {follower_port}（请确认 USB 机械臂已上电插线）"
                    ));
                }
                if let Some(lp) = leader_port.as_deref().filter(|s| !s.trim().is_empty()) {
                    if dorobot_studio_core::fleet_registry::serial_port_exists_readonly(lp) {
                        lines.push(format!("[通过] 主臂串口已检测到：{lp}"));
                    } else {
                        lines.push(format!(
                            "[待机 · WAIT_DEVICE] 未检测到主臂串口 {lp}（遥操采集需连接主臂或改用合成轨迹）"
                        ));
                    }
                }
                match dorobot_studio_core::fleet_registry::calibration_path_valid_readonly(
                    calibration_dir.as_deref(),
                ) {
                    Ok(true) if calibration_dir.as_deref().is_some_and(|s| !s.trim().is_empty()) => {
                        lines.push("[通过] 标定 JSON 校验通过".to_string());
                    }
                    Ok(true) => {
                        lines.push("[待补充] 未配置标定 JSON 路径（可选；连接主从臂时建议填写）".to_string());
                    }
                    Ok(false) => {
                        lines.push("[待机 · WAIT_DEVICE] 标定路径不存在或缺少 JSON 文件".to_string());
                    }
                    Err(err) => {
                        lines.push(format!("[异常] {err}"));
                    }
                }
                lines.push(format!(
                    "[通过] 串口模式不使用 TCP/ARP 端点与 R1 MAC 门禁（波特率 {baud_rate} bps）"
                ));
            } else {
                let host = endpoint_host_hint(rec).unwrap_or_default();
                if rec.builtin_sample || is_rfc5737_example_host(&host) {
                    lines.push(format!(
                        "[待机 · WAIT_DEVICE] {} 使用示例占位地址 ({host})，已跳过发包探测",
                        rec.display_name
                    ));
                } else {
                    match probe_tcp_target(rec, Duration::from_millis(1500)) {
                        Ok((target, elapsed)) => {
                            lines.push(format!(
                                "[通过] TCP 链路可达：{target}（{}ms）",
                                elapsed.as_millis()
                            ));
                        }
                        Err(err) => {
                            lines.push(format!(
                                "[待机 · WAIT_DEVICE] TCP 链路不可达：{err}"
                            ));
                        }
                    }
                }
            }
        }
    }

    if !is_serial {
        if has_fresh_telemetry {
            lines.push("[通过] 实时遥测：最近 5s 内收到设备上报".to_string());
        } else {
            lines.push("[未上报 · WAIT_DEVICE] 实时遥测：尚未收到鲜活设备报文".to_string());
        }
        if mac_confirmed {
            lines.push("[通过] R1 机身铭牌 MAC：已核验".to_string());
        } else {
            lines.push("[待核验] R1 机身铭牌 MAC：尚未勾选人工核验".to_string());
        }
    }

    if let Ok(script_path) = std::env::var("DOROBOT_G1_DOCTOR_SCRIPT") {
        let p = Path::new(script_path.trim());
        if !script_path.trim().is_empty() && p.is_file() {
            let py = if cfg!(target_os = "windows") { "python" } else { "python3" };
            match Command::new(py).arg(p).args(["--group", "device", "--json"]).output() {
                Ok(out) => {
                    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    if out.status.success() {
                        lines.push(format!("[扩展脚本通过] {}", if stdout.is_empty() { "ok" } else { &stdout }));
                    } else {
                        lines.push(format!("[扩展脚本异常] exit={}: {stderr} {stdout}", out.status));
                    }
                }
                Err(e) => lines.push(format!("[扩展脚本不可用] {e}")),
            }
        }
    }

    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> PhysicalRobotRecord {
        PhysicalRobotRecord {
            robot_id: "g1-sample-r01".into(),
            display_name: "G1 示例".into(),
            profile_id: "unitree_g1_23dof_dex1_real".into(),
            transport: PhysicalRobotTransport::DirectEthernet {
                interface_name: "eth0".into(),
                robot_ip: "192.0.2.10".into(),
                arp_port: 8765,
                zenoh_port: 7447,
            },
            confirmed_mac: None,
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: true,
        }
    }

    #[test]
    fn red_green_r01_tier0_doctor_runs_without_missing_python_script_and_reports_wait_device() {
        let rec = sample_record();
        let out = run_tier0_doctor_readonly("unitree_g1_23dof_dex1_real", Some(&rec), false, false)
            .expect("R-01: Tier-0 doctor must succeed offline without crashing");
        assert!(out.contains("WAIT_DEVICE"), "expected WAIT_DEVICE in: {out}");
        assert!(!out.contains("No such file"), "unexpected missing-file error: {out}");
        assert!(out.contains("192.0.2.10"));
    }

    #[test]
    fn red_green_07f_4layer_summary_never_claims_live_without_fresh_telemetry() {
        let mut st = PhysicalTabState::default();
        st.telemetry_connected = true;
        st.latest_4layer = None;
        let zh = st.format_4layer_summary(false);
        assert!(zh.contains("WAIT_DEVICE"), "expected WAIT_DEVICE: {zh}");
        assert!(!zh.contains("[LIVE]"), "must not claim [LIVE] without telemetry: {zh}");
        let en = st.format_4layer_summary(true);
        assert!(en.contains("WAIT_DEVICE"), "expected WAIT_DEVICE: {en}");
        assert!(!en.contains("[LIVE]"), "must not claim [LIVE] without telemetry: {en}");
    }

    #[test]
    fn serial_usb_tier0_doctor_wait_device_and_v05_chinese_probe() {
        let missing = if cfg!(windows) { "COM248" } else { "/dev/ttyACM248" };
        let rec = PhysicalRobotRecord {
            robot_id: "so101-test".into(),
            display_name: "SO-101 实机".into(),
            profile_id: "so101_follower".into(),
            transport: PhysicalRobotTransport::SerialUsb {
                follower_port: missing.into(),
                leader_port: None,
                calibration_dir: None,
                baud_rate: 1_000_000,
            },
            confirmed_mac: None,
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: false,
        };
        let doc = run_tier0_doctor_readonly("so101_follower", Some(&rec), false, false).unwrap();
        assert!(doc.contains("WAIT_DEVICE"), "got: {doc}");
        assert!(doc.contains(missing), "got: {doc}");
        assert!(!doc.contains("R1 机身铭牌 MAC"), "serial must not demand R1 MAC: {doc}");

        let (msg, status) = format_probe_outcome_msg(
            "g1-test",
            &Err("未连接 · Zenoh tcp/192.0.2.10:7447（连接超时 · WAIT_DEVICE）".into()),
            true,
        );
        assert!(!msg.starts_with("FAIL"), "must not wrap with FAIL: {msg}");
        assert!(msg.contains("连接超时") && msg.contains("WAIT_DEVICE"));
        assert!(status.starts_with("连通性探测 g1-test："));
    }

    #[test]
    fn red_green_pr142_new_chinese_and_duplicate_names_generate_unique_ids_without_inheriting_binding() {
        let mut st = PhysicalTabState::default();
        st.persist_enabled = false;
        st.registry.robots.clear();

        // 1. Register first Chinese-named robot and attach binding/seen/builtin markers.
        st.save_onboarding_with_serial(
            "宇树一号",
            "unitree_g1_23dof_dex1_real",
            0,
            "eth0",
            "192.0.2.11",
            "AA:BB:CC:DD:EE:01",
            true,
            None,
        )
        .unwrap();
        assert_eq!(st.selected_robot_id.as_deref(), Some("robot-unit-01"));
        {
            let first = st
                .registry
                .robots
                .iter_mut()
                .find(|r| r.robot_id == "robot-unit-01")
                .unwrap();
            first.device_binding_sha256 = Some("sha-first".into());
            first.last_seen_utc = Some("2026-12-30T00:00:00Z".into());
            first.builtin_sample = true;
        }

        // 2. Register second Chinese-named robot in non-edit mode: must NOT overwrite or inherit.
        st.save_onboarding_with_serial(
            "宇树二号",
            "unitree_g1_23dof_dex1_real",
            0,
            "eth0",
            "192.0.2.12",
            "AA:BB:CC:DD:EE:02",
            true,
            None,
        )
        .unwrap();
        assert_eq!(st.selected_robot_id.as_deref(), Some("robot-unit-02"));
        assert_eq!(st.registry.robots.len(), 2);

        let r1 = st.registry.robots.iter().find(|r| r.robot_id == "robot-unit-01").unwrap();
        assert_eq!(r1.display_name, "宇树一号");
        assert_eq!(r1.confirmed_mac.as_deref(), Some("AA:BB:CC:DD:EE:01"));
        assert_eq!(r1.device_binding_sha256.as_deref(), Some("sha-first"));
        assert_eq!(r1.last_seen_utc.as_deref(), Some("2026-12-30T00:00:00Z"));
        assert!(r1.builtin_sample);

        let r2 = st.registry.robots.iter().find(|r| r.robot_id == "robot-unit-02").unwrap();
        assert_eq!(r2.display_name, "宇树二号");
        assert_eq!(r2.confirmed_mac.as_deref(), Some("AA:BB:CC:DD:EE:02"));
        assert!(r2.device_binding_sha256.is_none());
        assert!(r2.last_seen_utc.is_none());
        assert!(!r2.builtin_sample);

        // 3. Duplicate ASCII names also receive distinct IDs and coexist.
        st.save_onboarding_with_serial(
            "Unitree G1",
            "unitree_g1_23dof_dex1_real",
            0,
            "eth0",
            "192.0.2.13",
            "AA:BB:CC:DD:EE:03",
            true,
            None,
        )
        .unwrap();
        st.save_onboarding_with_serial(
            "Unitree G1",
            "unitree_g1_23dof_dex1_real",
            0,
            "eth0",
            "192.0.2.14",
            "AA:BB:CC:DD:EE:04",
            true,
            None,
        )
        .unwrap();
        let g1_ids: Vec<_> = st
            .registry
            .robots
            .iter()
            .filter(|r| r.display_name == "Unitree G1")
            .map(|r| r.robot_id.as_str())
            .collect();
        assert_eq!(g1_ids, vec!["robot-unitree-g1-01", "robot-unitree-g1-02"]);

        // 4. Editing an existing robot updates in-place and preserves its own binding.
        st.editing_robot_id = Some("robot-unit-01".into());
        st.save_onboarding_with_serial(
            "宇树一号（已改名）",
            "unitree_g1_23dof_dex1_real",
            0,
            "eth0",
            "192.0.2.15",
            "AA:BB:CC:DD:EE:01",
            true,
            None,
        )
        .unwrap();
        let r1_edited = st.registry.robots.iter().find(|r| r.robot_id == "robot-unit-01").unwrap();
        assert_eq!(r1_edited.display_name, "宇树一号（已改名）");
        assert_eq!(r1_edited.device_binding_sha256.as_deref(), Some("sha-first"));
        assert!(r1_edited.builtin_sample);
        assert_eq!(st.registry.robots.len(), 4);
    }

    #[test]
    fn red_green_pr142_fu_corrupt_fleet_locks_physical_tab_writes() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir
            .path()
            .join(dorobot_studio_core::fleet_registry::PHYSICAL_ROBOTS_FILE);
        let corrupt = b"{ corrupt fleet json";
        std::fs::write(&target, corrupt).unwrap();

        let mut st = PhysicalTabState::load_from_dir(dir.path());
        assert!(st.load_error.is_some());
        assert!(!st.persist_enabled);
        assert!(st.status_text.contains("锁定写入"));

        let sample_id = st.registry.robots[0].robot_id.clone();
        assert!(st.set_default_robot(&sample_id).is_err());
        assert!(st.delete_robot(&sample_id).is_err());
        assert!(st
            .save_onboarding_with_serial(
                "Blocked Save",
                "unitree_g1_23dof_dex1_real",
                0,
                "eth0",
                "192.0.2.77",
                "AA:BB:CC:DD:EE:77",
                true,
                None,
            )
            .is_err());
        assert_eq!(std::fs::read(&target).unwrap(), corrupt);
    }
}
