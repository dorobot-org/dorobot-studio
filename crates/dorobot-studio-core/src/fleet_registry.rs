//! Persistent physical robot fleet registry stored strictly under
//! `<studio_state_dir>/physical_robots.json` (zero secrets allowed on disk).

use crate::preferences::studio_state_dir;
use serde::{Deserialize, Serialize};
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

pub const PHYSICAL_ROBOTS_FILE: &str = "physical_robots.json";

static FLEET_WRITE_GEN: AtomicU64 = AtomicU64::new(0);
static FLEET_SAVE_LOCK: Mutex<()> = Mutex::new(());
static FLEET_CACHE: Mutex<Option<CachedFleet>> = Mutex::new(None);

struct CachedFleet {
    path: PathBuf,
    write_gen: u64,
    stamp: Option<(SystemTime, u64)>,
    registry: RobotFleetRegistry,
}

enum FleetLoadStatus {
    Loaded(RobotFleetRegistry),
    NotFound,
    Corrupt(String),
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub const fn default_serial_baud_rate() -> u32 {
    1_000_000
}

pub fn default_so101_serial_transport() -> PhysicalRobotTransport {
    PhysicalRobotTransport::SerialUsb {
        follower_port: if cfg!(windows) {
            "COM3".into()
        } else {
            "/dev/ttyACM0".into()
        },
        leader_port: Some(if cfg!(windows) {
            "COM4".into()
        } else {
            "/dev/ttyACM1".into()
        }),
        calibration_dir: None,
        baud_rate: default_serial_baud_rate(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PhysicalRobotTransport {
    DirectEthernet {
        interface_name: String,
        robot_ip: String,
        arp_port: u16,
        zenoh_port: u16,
    },
    SshCompanionTunnel {
        host: String,
        ssh_port: u16,
        username: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_path: Option<String>,
        remote_arp_port: u16,
        remote_zenoh_port: u16,
    },
    ExistingArpZenoh {
        arp_ws_url: String,
        zenoh_endpoint: String,
    },
    SerialUsb {
        follower_port: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        leader_port: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        calibration_dir: Option<String>,
        #[serde(default = "default_serial_baud_rate")]
        baud_rate: u32,
    },
}

impl PhysicalRobotTransport {
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::DirectEthernet { .. } => "Direct Ethernet",
            Self::SshCompanionTunnel { .. } => "SSH Companion Tunnel",
            Self::ExistingArpZenoh { .. } => "Existing ARP+Zenoh",
            Self::SerialUsb { .. } => "USB Serial (SO-100/SO-101)",
        }
    }
}

/// Validate syntactic naming for Windows COM ports or Unix serial device paths.
pub fn is_valid_serial_port_syntax(port: &str) -> bool {
    let trimmed = port.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\''))
        || trimmed.contains("://")
    {
        return false;
    }
    let upper = trimmed.to_ascii_uppercase();
    let com_tail = upper
        .strip_prefix(r"\\.\COM")
        .or_else(|| upper.strip_prefix("COM"));
    if let Some(num_str) = com_tail {
        return !num_str.is_empty()
            && num_str.bytes().all(|b| b.is_ascii_digit())
            && num_str
                .parse::<u16>()
                .is_ok_and(|n| (1..=256).contains(&n));
    }
    trimmed.starts_with("/dev/tty")
        || trimmed.starts_with("/dev/cu.")
        || trimmed.starts_with("/dev/serial/")
}

/// Read-only serial device presence probe (zero port open / zero DTR reset).
pub fn serial_port_exists_readonly(port: &str) -> bool {
    let trimmed = port.trim();
    if trimmed.is_empty() {
        return false;
    }
    #[cfg(unix)]
    {
        Path::new(trimmed).exists()
    }
    #[cfg(windows)]
    {
        let upper = trimmed.to_ascii_uppercase();
        let com_num = upper
            .strip_prefix(r"\\.\COM")
            .or_else(|| upper.strip_prefix("COM"));
        if let Some(num) = com_num {
            if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
                let target = format!("COM{num}");
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let output = std::process::Command::new("reg")
                    .args(["query", r"HKLM\HARDWARE\DEVICEMAP\SERIALCOMM"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
                if let Ok(out) = output {
                    if out.status.success() {
                        let text = String::from_utf8_lossy(&out.stdout).to_ascii_uppercase();
                        return text.split_whitespace().any(|tok| tok == target);
                    }
                }
                return false;
            }
        }
        Path::new(trimmed).is_file()
    }
}

/// Read-only validation of an optional calibration JSON file or folder.
/// Returns `Ok(true)` if omitted or valid, `Ok(false)` if path missing / no `.json` (`WAIT_DEVICE`),
/// or `Err("E_CALIB_JSON_INVALID: ...")` on malformed JSON.
pub fn calibration_path_valid_readonly(calib: Option<&str>) -> Result<bool, String> {
    let Some(raw) = calib.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(true);
    };
    let path = Path::new(raw);
    if !path.exists() {
        return Ok(false);
    }
    if path.is_file() {
        let bytes = fs::read(path)
            .map_err(|e| format!("E_CALIB_JSON_INVALID: 无法读取标定文件 {raw}: {e}"))?;
        serde_json::from_slice::<serde_json::Value>(&bytes)
            .map_err(|e| format!("E_CALIB_JSON_INVALID: 标定 JSON 解析失败 ({raw}): {e}"))?;
        return Ok(true);
    }
    if path.is_dir() {
        let entries = fs::read_dir(path)
            .map_err(|e| format!("E_CALIB_JSON_INVALID: 无法读取标定目录 {raw}: {e}"))?;
        let mut found_json = false;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            {
                let bytes = fs::read(&p).map_err(|e| {
                    format!("E_CALIB_JSON_INVALID: 无法读取标定文件 {}: {e}", p.display())
                })?;
                serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|e| {
                    format!("E_CALIB_JSON_INVALID: 标定 JSON 解析失败 ({}): {e}", p.display())
                })?;
                found_json = true;
            }
        }
        return Ok(found_json);
    }
    Ok(false)
}

pub fn validate_serial_usb_transport(
    follower_port: &str,
    leader_port: Option<&str>,
    baud_rate: u32,
) -> Result<(), String> {
    let fp = follower_port.trim();
    if fp.is_empty() || !is_valid_serial_port_syntax(fp) {
        return Err(format!(
            "E_INPUT_INVALID: 从臂串口格式无效 ({follower_port})，请输入 COM3 或 /dev/ttyACM0"
        ));
    }
    if let Some(lp_raw) = leader_port {
        let lp = lp_raw.trim();
        if !lp.is_empty() {
            if !is_valid_serial_port_syntax(lp) {
                return Err(format!(
                    "E_INPUT_INVALID: 主臂串口格式无效 ({lp_raw})，请输入 COM4 或 /dev/ttyACM1"
                ));
            }
            if lp.eq_ignore_ascii_case(fp) {
                return Err("E_PORT_CONFLICT: 从臂与主臂串口不能相同".into());
            }
        }
    }
    if !(9_600..=4_000_000).contains(&baud_rate) {
        return Err(format!(
            "E_INPUT_INVALID: 波特率超出范围 ({baud_rate})，支持 9600..=4000000 bps"
        ));
    }
    Ok(())
}

pub fn localize_probe_io_err_zh(err: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::TimedOut => "连接超时",
        ErrorKind::ConnectionRefused => "目标拒绝连接",
        ErrorKind::NotFound => "端点不存在",
        ErrorKind::AddrNotAvailable | ErrorKind::PermissionDenied => "本地地址或权限受限",
        _ => {
            let low = err.to_string().to_ascii_lowercase();
            if low.contains("timed out") {
                "连接超时"
            } else if low.contains("unreachable") {
                "网络不可达"
            } else if low.contains("refused") {
                "目标拒绝连接"
            } else {
                "端点未响应"
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalRobotRecord {
    pub robot_id: String,
    pub display_name: String,
    pub profile_id: String,
    pub transport: PhysicalRobotTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_mac: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_binding_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_utc: Option<String>,
    #[serde(default)]
    pub builtin_sample: bool,
}

impl PhysicalRobotRecord {
    pub fn is_serial_usb(&self) -> bool {
        matches!(self.transport, PhysicalRobotTransport::SerialUsb { .. })
    }

    pub fn hardware_identity_ready(&self) -> bool {
        match &self.transport {
            PhysicalRobotTransport::SerialUsb {
                follower_port,
                calibration_dir,
                ..
            } => {
                is_valid_serial_port_syntax(follower_port)
                    && serial_port_exists_readonly(follower_port)
                    && calibration_path_valid_readonly(calibration_dir.as_deref()).unwrap_or(false)
            }
            PhysicalRobotTransport::DirectEthernet { .. }
            | PhysicalRobotTransport::SshCompanionTunnel { .. }
            | PhysicalRobotTransport::ExistingArpZenoh { .. } => self.confirmed_mac.is_some(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RobotFleetRegistry {
    #[serde(default)]
    pub robots: Vec<PhysicalRobotRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_robot_id: Option<String>,
    #[serde(default)]
    pub seeded_v2: bool,
}

/// Normalize a user-supplied Zenoh router endpoint into canonical Zenoh locator syntax.
///
/// Examples:
/// - `192.168.123.164` -> `tcp/192.168.123.164:7447`
/// - `robot.local:17447` -> `tcp/robot.local:17447`
/// - `tcp://192.168.123.164:7447` -> `tcp/192.168.123.164:7447`
/// - `TCP/192.168.123.164:7447` -> `tcp/192.168.123.164:7447`
/// - `[::1]` -> `tcp/[::1]:7447`
pub fn normalize_zenoh_endpoint(raw: &str, default_port: u16) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Zenoh endpoint is required".into());
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\'))
    {
        return Err(format!(
            "Zenoh endpoint contains invalid whitespace, quotes, or control characters: {trimmed}"
        ));
    }
    let port = if default_port == 0 { 7447 } else { default_port };
    let lower = trimmed.to_ascii_lowercase();

    const KNOWN_SCHEMES: [&str; 7] = [
        "tcp",
        "udp",
        "tls",
        "quic",
        "ws",
        "wss",
        "unixsock-stream",
    ];

    if let Some((raw_scheme, rest)) = trimmed.split_once("://") {
        let scheme = raw_scheme.to_ascii_lowercase();
        if !KNOWN_SCHEMES.contains(&scheme.as_str()) {
            return Err(format!(
                "Unsupported Zenoh transport scheme '{raw_scheme}://' (use tcp/<host>:{port})"
            ));
        }
        return format_locator_with_scheme(&scheme, rest, port);
    }

    for scheme in KNOWN_SCHEMES {
        let prefix = format!("{scheme}/");
        if lower.starts_with(&prefix) {
            let rest = &trimmed[prefix.len()..];
            return format_locator_with_scheme(scheme, rest, port);
        }
    }

    format_locator_with_scheme("tcp", trimmed, port)
}

fn format_locator_with_scheme(scheme: &str, rest: &str, default_port: u16) -> Result<String, String> {
    if rest.is_empty() {
        return Err(format!("Zenoh {scheme} endpoint is missing host/path"));
    }
    if matches!(scheme, "unixsock-stream" | "ws" | "wss") {
        return Ok(format!("{scheme}/{rest}"));
    }
    let (host, port_opt) = split_host_and_optional_port(rest)?;
    if host.is_empty() {
        return Err(format!("Zenoh {scheme} endpoint is missing host"));
    }
    let host_formatted = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let port = port_opt.unwrap_or(default_port);
    Ok(format!("{scheme}/{host_formatted}:{port}"))
}

fn split_host_and_optional_port(addr: &str) -> Result<(&str, Option<u16>), String> {
    if let Some(after_open) = addr.strip_prefix('[') {
        let (inside, tail) = after_open
            .split_once(']')
            .ok_or_else(|| format!("Unclosed IPv6 bracket in endpoint: {addr}"))?;
        if tail.is_empty() {
            return Ok((inside, None));
        }
        let port_str = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("Invalid IPv6 endpoint suffix: {addr}"))?;
        let port = port_str
            .parse::<u16>()
            .map_err(|_| format!("Invalid port '{port_str}' in endpoint: {addr}"))?;
        if port == 0 {
            return Err(format!("Port must be > 0 in endpoint: {addr}"));
        }
        return Ok((inside, Some(port)));
    }
    let colon_count = addr.bytes().filter(|&b| b == b':').count();
    if colon_count == 0 {
        return Ok((addr, None));
    }
    if colon_count > 1 {
        return Ok((addr, None));
    }
    let (host, port_str) = addr.split_once(':').unwrap();
    if port_str.is_empty() {
        return Err(format!("Missing port after ':' in endpoint: {addr}"));
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| format!("Invalid port '{port_str}' in endpoint: {addr}"))?;
    if port == 0 {
        return Err(format!("Port must be > 0 in endpoint: {addr}"));
    }
    Ok((host, Some(port)))
}

/// Extract the bare host (stripping optional `tcp://` / `tcp/` scheme and `:port`) for Direct Ethernet IP fields.
pub fn extract_host_from_input(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Host / IP address is required".into());
    }
    let normalized = normalize_zenoh_endpoint(trimmed, 7447)?;
    let (host, _) = parse_tcp_host_port(&normalized)?;
    Ok(host)
}

pub fn effective_zenoh_endpoint(record: &PhysicalRobotRecord) -> Result<String, String> {
    match &record.transport {
        PhysicalRobotTransport::DirectEthernet {
            robot_ip,
            zenoh_port,
            ..
        } => {
            let port = if *zenoh_port == 0 { 7447 } else { *zenoh_port };
            normalize_zenoh_endpoint(robot_ip, port)
        }
        PhysicalRobotTransport::SshCompanionTunnel {
            host,
            remote_zenoh_port,
            ..
        } => {
            let port = if *remote_zenoh_port == 0 {
                7447
            } else {
                *remote_zenoh_port
            };
            normalize_zenoh_endpoint(host, port)
        }
        PhysicalRobotTransport::ExistingArpZenoh { zenoh_endpoint, .. } => {
            normalize_zenoh_endpoint(zenoh_endpoint, 7447)
        }
        PhysicalRobotTransport::SerialUsb { .. } => {
            Err("USB 串口直连设备不使用 ARP/Zenoh 网络端点 (SerialUsb)".into())
        }
    }
}

fn parse_tcp_host_port(endpoint: &str) -> Result<(String, u16), String> {
    let trimmed = endpoint.trim();
    let rest = if let Some((_, after)) = trimmed.split_once("://") {
        after
    } else if let Some((scheme, after)) = trimmed.split_once('/') {
        if matches!(
            scheme.to_ascii_lowercase().as_str(),
            "tcp" | "udp" | "tls" | "quic" | "ws" | "wss"
        ) {
            after
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port_opt) = split_host_and_optional_port(authority)?;
    let port = port_opt.ok_or_else(|| format!("Endpoint missing TCP port: {endpoint}"))?;
    Ok((host.to_string(), port))
}

fn tcp_probe_once(host: &str, port: u16, timeout: Duration) -> Result<Duration, String> {
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("无法解析 {host}:{port}（{}）", localize_probe_io_err_zh(&e)))?;
    let mut last_err = None;
    let started = Instant::now();
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(_) => return Ok(started.elapsed()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(match last_err {
        Some(e) => localize_probe_io_err_zh(&e).to_string(),
        None => "未解析到可用地址".to_string(),
    })
}

/// Probe reachability of a registered physical robot using its configured transport endpoint.
/// Network transports perform a bounded TCP connect; `SerialUsb` performs a read-only presence
/// and calibration JSON check without opening the serial port or toggling DTR.
pub fn probe_tcp_target(
    record: &PhysicalRobotRecord,
    timeout: Duration,
) -> Result<(String, Duration), String> {
    if let PhysicalRobotTransport::SerialUsb {
        follower_port,
        leader_port,
        calibration_dir,
        baud_rate,
    } = &record.transport
    {
        validate_serial_usb_transport(follower_port, leader_port.as_deref(), *baud_rate)?;
        if !serial_port_exists_readonly(follower_port) {
            return Err(format!(
                "未连接 · 从臂串口 {follower_port} 未检测到（WAIT_DEVICE · 请连接 USB 机械臂）"
            ));
        }
        match calibration_path_valid_readonly(calibration_dir.as_deref()) {
            Ok(true) => {}
            Ok(false) => {
                let path_hint = calibration_dir.as_deref().unwrap_or("—");
                return Err(format!(
                    "未就绪 · 标定路径 {path_hint} 不存在或缺少 JSON（WAIT_DEVICE）"
                ));
            }
            Err(e) => return Err(e),
        }
        let leader_note = match leader_port.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(lp) if !serial_port_exists_readonly(lp) => format!(" · 主臂 {lp} 未检测到 (WAIT_DEVICE)"),
            Some(lp) => format!(" · 主臂 {lp} 就绪"),
            None => String::new(),
        };
        return Ok((
            format!("USB 串口 {follower_port} ({baud_rate} bps){leader_note}"),
            Duration::ZERO,
        ));
    }

    let candidates: Vec<(String, String, u16)> = match &record.transport {
        PhysicalRobotTransport::DirectEthernet {
            robot_ip,
            arp_port,
            zenoh_port,
            ..
        } => {
            let host = extract_host_from_input(robot_ip)?;
            let mut list = vec![(
                format!("Zenoh tcp/{host}:{zenoh_port}"),
                host.clone(),
                *zenoh_port,
            )];
            if *arp_port != *zenoh_port && *arp_port > 0 {
                list.push((format!("ARP {host}:{arp_port}"), host, *arp_port));
            }
            list
        }
        PhysicalRobotTransport::SshCompanionTunnel { host, ssh_port, .. } => {
            let clean = extract_host_from_input(host)?;
            vec![(format!("SSH {clean}:{ssh_port}"), clean, *ssh_port)]
        }
        PhysicalRobotTransport::ExistingArpZenoh {
            arp_ws_url,
            zenoh_endpoint,
        } => {
            let mut list = Vec::new();
            let norm = normalize_zenoh_endpoint(zenoh_endpoint, 7447)?;
            if let Ok((host, port)) = parse_tcp_host_port(&norm) {
                list.push((format!("Zenoh {norm}"), host, port));
            }
            if !arp_ws_url.trim().is_empty() {
                if let Ok((host, port)) = parse_tcp_host_port(arp_ws_url) {
                    list.push((format!("ARP {arp_ws_url}"), host, port));
                }
            }
            if list.is_empty() {
                return Err(format!("配置错误 · {} 缺少可探测的 TCP 端点", record.robot_id));
            }
            list
        }
        PhysicalRobotTransport::SerialUsb { .. } => unreachable!(),
    };

    let mut errors = Vec::new();
    for (label, host, port) in candidates {
        match tcp_probe_once(&host, port, timeout) {
            Ok(elapsed) => return Ok((label, elapsed)),
            Err(reason_zh) => errors.push(format!("未连接 · {label}（{reason_zh} · WAIT_DEVICE）")),
        }
    }
    Err(errors.join("；"))
}

pub fn is_valid_mac_address(mac: &str) -> bool {
    let parts: Vec<&str> = mac.trim().split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn reject_secrets_json(raw: &str) -> Result<(), String> {
    let lower = raw.to_ascii_lowercase();
    for forbidden in ["arp_token", "ssh_password", "\"password\"", "bearer "] {
        if lower.contains(forbidden) {
            return Err(format!(
                "Refusing to persist secret field ({forbidden}) in {PHYSICAL_ROBOTS_FILE}"
            ));
        }
    }
    Ok(())
}

impl RobotFleetRegistry {
    pub fn default_path() -> Option<PathBuf> {
        studio_state_dir().map(|d| d.join(PHYSICAL_ROBOTS_FILE))
    }

    fn load_from_status(state_dir: &Path) -> FleetLoadStatus {
        let p = state_dir.join(PHYSICAL_ROBOTS_FILE);
        match fs::read_to_string(&p) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(reg) => FleetLoadStatus::Loaded(reg),
                Err(err) => FleetLoadStatus::Corrupt(err.to_string()),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => FleetLoadStatus::NotFound,
            Err(err) => FleetLoadStatus::Corrupt(err.to_string()),
        }
    }

    pub fn load_from(state_dir: &Path) -> Self {
        match Self::load_from_status(state_dir) {
            FleetLoadStatus::Loaded(reg) => reg,
            FleetLoadStatus::NotFound | FleetLoadStatus::Corrupt(_) => Self::default(),
        }
    }

    pub fn load_from_cached(state_dir: &Path) -> Self {
        let target = state_dir.join(PHYSICAL_ROBOTS_FILE);
        let gen_before = FLEET_WRITE_GEN.load(Ordering::Acquire);
        let stamp = file_stamp(&target);
        {
            let guard = FLEET_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.as_ref() {
                if entry.path == target && entry.write_gen == gen_before && entry.stamp == stamp {
                    return entry.registry.clone();
                }
            }
        }
        let reg = Self::load_from(state_dir);
        let mut guard = FLEET_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if FLEET_WRITE_GEN.load(Ordering::Acquire) == gen_before {
            *guard = Some(CachedFleet {
                path: target,
                write_gen: gen_before,
                stamp,
                registry: reg.clone(),
            });
        }
        reg
    }

    pub fn load_default() -> Self {
        studio_state_dir()
            .map(|d| Self::load_from(&d))
            .unwrap_or_default()
    }

    pub fn load_default_cached() -> Self {
        studio_state_dir()
            .map(|d| Self::load_from_cached(&d))
            .unwrap_or_default()
    }

    /// Idempotently populate RFC 5737 TEST-NET-1 placeholder physical robots for UI preview.
    /// Allocates zero network connections and never marks MAC as confirmed.
    pub fn ensure_builtin_samples(&mut self) -> bool {
        if self.seeded_v2 {
            return false;
        }
        let samples = [
            PhysicalRobotRecord {
                robot_id: "sample-g1-lab-01".into(),
                display_name: "宇树 G1 实机 #01 [示例]".into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                transport: PhysicalRobotTransport::DirectEthernet {
                    interface_name: "eth0".into(),
                    robot_ip: "192.0.2.101".into(),
                    arp_port: 8090,
                    zenoh_port: 7447,
                },
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: true,
            },
            PhysicalRobotRecord {
                robot_id: "sample-so101-desk-02".into(),
                display_name: "SO-101 桌面实机 #02 [示例]".into(),
                profile_id: "so101_follower".into(),
                transport: default_so101_serial_transport(),
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: true,
            },
        ];
        for rec in samples {
            if !self.robots.iter().any(|r| r.robot_id == rec.robot_id) {
                self.robots.push(rec);
            }
        }
        self.seeded_v2 = true;
        true
    }

    /// Upgrade an already-present legacy builtin `sample-so101-desk-02` record from the old
    /// RFC 5737 placeholder (`ws://192.0.2.102:8090/ws`) to `SerialUsb`. Never re-inserts a
    /// deleted record and never touches user-edited records.
    pub fn upgrade_legacy_seeded_so101_sample(&mut self) -> bool {
        let mut changed = false;
        for rec in &mut self.robots {
            if rec.robot_id == "sample-so101-desk-02"
                && rec.builtin_sample
                && matches!(
                    &rec.transport,
                    PhysicalRobotTransport::ExistingArpZenoh { arp_ws_url, .. }
                        if arp_ws_url == "ws://192.0.2.102:8090/ws"
                )
            {
                rec.transport = default_so101_serial_transport();
                changed = true;
            }
        }
        changed
    }

    pub fn load_from_seeded_checked(state_dir: &Path) -> (Self, Option<String>) {
        match Self::load_from_status(state_dir) {
            FleetLoadStatus::NotFound => {
                let mut reg = Self::default();
                let seeded = reg.ensure_builtin_samples();
                if seeded {
                    let _ = reg.save_to(state_dir);
                }
                (reg, None)
            }
            FleetLoadStatus::Loaded(mut reg) => {
                let seeded = reg.ensure_builtin_samples();
                let upgraded = reg.upgrade_legacy_seeded_so101_sample();
                if seeded || upgraded {
                    let _ = reg.save_to(state_dir);
                }
                (reg, None)
            }
            FleetLoadStatus::Corrupt(err) => {
                log::warn!("Refusing to overwrite unreadable {PHYSICAL_ROBOTS_FILE}: {err}");
                let mut reg = Self::default();
                reg.ensure_builtin_samples();
                (reg, Some(err))
            }
        }
    }

    pub fn load_from_seeded(state_dir: &Path) -> Self {
        Self::load_from_seeded_checked(state_dir).0
    }

    pub fn load_default_seeded_checked() -> (Self, Option<String>) {
        studio_state_dir()
            .map(|d| Self::load_from_seeded_checked(&d))
            .unwrap_or_else(|| {
                let mut reg = Self::default();
                reg.ensure_builtin_samples();
                (reg, None)
            })
    }

    pub fn load_default_seeded() -> Self {
        Self::load_default_seeded_checked().0
    }

    pub fn save_to(&self, state_dir: &Path) -> Result<PathBuf, String> {
        use std::io::Write;
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize physical_robots: {e}"))?;
        reject_secrets_json(&json)?;
        fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
        let target = state_dir.join(PHYSICAL_ROBOTS_FILE);
        let tmp = state_dir.join(format!(
            ".{PHYSICAL_ROBOTS_FILE}.{}.{}.tmp",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("create physical_robots tmp: {e}"))?;
        let write_res = (|| -> Result<(), String> {
            file.write_all(json.as_bytes())
                .map_err(|e| format!("write physical_robots tmp: {e}"))?;
            file.sync_all()
                .map_err(|e| format!("sync physical_robots tmp: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("chmod 0600 physical_robots tmp: {e}"))?;
            }
            Ok(())
        })();
        drop(file);
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        let _save_guard = FLEET_SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = fs::rename(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("commit physical_robots: {e}"));
        }
        let gen = FLEET_WRITE_GEN.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let stamp = file_stamp(&target);
        let mut guard = FLEET_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(CachedFleet {
            path: target.clone(),
            write_gen: gen,
            stamp,
            registry: self.clone(),
        });
        Ok(target)
    }

    pub fn save_default(&self) -> Result<PathBuf, String> {
        let dir = studio_state_dir()
            .ok_or_else(|| "Unable to resolve Studio state directory".to_string())?;
        self.save_to(&dir)
    }

    pub fn upsert(&mut self, record: PhysicalRobotRecord) -> Result<(), String> {
        let raw = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        reject_secrets_json(&raw)?;
        if let Some(ref mac) = record.confirmed_mac {
            if !is_valid_mac_address(mac) {
                return Err(format!("Invalid MAC address: {mac}"));
            }
        }
        if let PhysicalRobotTransport::SerialUsb {
            follower_port,
            leader_port,
            baud_rate,
            ..
        } = &record.transport
        {
            validate_serial_usb_transport(follower_port, leader_port.as_deref(), *baud_rate)?;
        }
        if let Some(existing) = self.robots.iter_mut().find(|r| r.robot_id == record.robot_id) {
            *existing = record;
        } else {
            self.robots.push(record);
        }
        Ok(())
    }

    pub fn remove(&mut self, robot_id: &str) -> Result<PhysicalRobotRecord, String> {
        let Some(pos) = self.robots.iter().position(|r| r.robot_id == robot_id) else {
            return Err(format!("Unknown robot_id: {robot_id}"));
        };
        let removed = self.robots.remove(pos);
        if self.default_robot_id.as_deref() == Some(robot_id) {
            self.default_robot_id = None;
        }
        Ok(removed)
    }

    pub fn set_default(&mut self, robot_id: &str) -> Result<(), String> {
        if !self.robots.iter().any(|r| r.robot_id == robot_id) {
            return Err(format!("Unknown robot_id: {robot_id}"));
        }
        self.default_robot_id = Some(robot_id.to_string());
        Ok(())
    }

    /// R1 hardware identity gate: live control requires an explicitly confirmed valid MAC.
    pub fn confirm_mac(&mut self, robot_id: &str, mac: &str) -> Result<(), String> {
        if !is_valid_mac_address(mac) {
            return Err(format!("Invalid MAC address format (expected AA:BB:CC:DD:EE:FF): {mac}"));
        }
        let rec = self
            .robots
            .iter_mut()
            .find(|r| r.robot_id == robot_id)
            .ok_or_else(|| format!("Unknown robot_id: {robot_id}"))?;
        rec.confirmed_mac = Some(mac.trim().to_ascii_uppercase());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_registry_persists_all_three_transports_without_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = RobotFleetRegistry::default();
        reg.upsert(PhysicalRobotRecord {
            robot_id: "robot-g1-01".into(),
            display_name: "G1 Lab 1".into(),
            profile_id: "unitree_g1_23dof_dex1_real".into(),
            transport: PhysicalRobotTransport::DirectEthernet {
                interface_name: "eth0".into(),
                robot_ip: "192.168.123.164".into(),
                arp_port: 8765,
                zenoh_port: 7447,
            },
            confirmed_mac: None,
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: false,
        })
        .unwrap();
        reg.upsert(PhysicalRobotRecord {
            robot_id: "robot-g1-02".into(),
            display_name: "G1 Tunnel".into(),
            profile_id: "unitree_g1_23dof_dex1_real".into(),
            transport: PhysicalRobotTransport::SshCompanionTunnel {
                host: "10.0.0.22".into(),
                ssh_port: 22,
                username: "unitree".into(),
                key_path: Some("~/.ssh/id_ed25519".into()),
                remote_arp_port: 8765,
                remote_zenoh_port: 7447,
            },
            confirmed_mac: Some("AA:BB:CC:DD:EE:01".into()),
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: false,
        })
        .unwrap();
        reg.upsert(PhysicalRobotRecord {
            robot_id: "robot-rebot-01".into(),
            display_name: "Rebot B601".into(),
            profile_id: "rebot_b601_rs".into(),
            transport: PhysicalRobotTransport::ExistingArpZenoh {
                arp_ws_url: "wss://robot.example.com/arp".into(),
                zenoh_endpoint: "tcp/robot.example.com:7447".into(),
            },
            confirmed_mac: Some("AA:BB:CC:DD:EE:02".into()),
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: false,
        })
        .unwrap();
        reg.confirm_mac("robot-g1-01", "aa:bb:cc:dd:ee:ff").unwrap();

        let saved = reg.save_to(dir.path()).unwrap();
        let raw = fs::read_to_string(&saved).unwrap();
        assert!(!raw.contains("arp_token") && !raw.contains("ssh_password"));
        let loaded = RobotFleetRegistry::load_from(dir.path());
        assert_eq!(loaded, reg);

        assert!(reject_secrets_json(r#"{"arp_token":"secret"}"#).is_err());
        assert!(reject_secrets_json(r#"{"ssh_password":"secret"}"#).is_err());
        assert!(reg
            .upsert(PhysicalRobotRecord {
                robot_id: "bad-mac".into(),
                display_name: "Bad".into(),
                profile_id: "q1".into(),
                transport: PhysicalRobotTransport::ExistingArpZenoh {
                    arp_ws_url: "ws://127.0.0.1:8765".into(),
                    zenoh_endpoint: "tcp/127.0.0.1:7447".into(),
                },
                confirmed_mac: Some("not-a-mac".into()),
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: false,
            })
            .is_err());

        reg.set_default("robot-g1-02").unwrap();
        assert_eq!(reg.default_robot_id.as_deref(), Some("robot-g1-02"));
        assert!(reg.set_default("nonexistent").is_err());
        let saved = reg.save_to(dir.path()).unwrap();
        let reloaded = RobotFleetRegistry::load_from(dir.path());
        assert_eq!(reloaded.default_robot_id.as_deref(), Some("robot-g1-02"));
        assert!(saved.exists());

        let removed = reg.remove("robot-g1-02").unwrap();
        assert_eq!(removed.robot_id, "robot-g1-02");
        assert!(reg.default_robot_id.is_none());
        assert!(reg.remove("robot-g1-02").is_err());
    }

    #[test]
    fn zenoh_endpoint_normalization_and_tcp_probe() {
        assert_eq!(
            normalize_zenoh_endpoint("192.168.123.164", 7447).unwrap(),
            "tcp/192.168.123.164:7447"
        );
        assert_eq!(
            normalize_zenoh_endpoint("robot.local:17447", 7447).unwrap(),
            "tcp/robot.local:17447"
        );
        assert_eq!(
            normalize_zenoh_endpoint("tcp://192.168.123.164:7447", 7447).unwrap(),
            "tcp/192.168.123.164:7447"
        );
        assert_eq!(
            normalize_zenoh_endpoint("TCP/10.0.0.5", 7447).unwrap(),
            "tcp/10.0.0.5:7447"
        );
        assert_eq!(
            normalize_zenoh_endpoint("[::1]", 7447).unwrap(),
            "tcp/[::1]:7447"
        );
        assert_eq!(
            normalize_zenoh_endpoint("[::1]:17447", 7447).unwrap(),
            "tcp/[::1]:17447"
        );
        assert_eq!(
            normalize_zenoh_endpoint("unixsock-stream//tmp/zenoh.sock", 7447).unwrap(),
            "unixsock-stream//tmp/zenoh.sock"
        );
        assert!(normalize_zenoh_endpoint("", 7447).is_err());
        assert!(normalize_zenoh_endpoint("192.168.1.1 foo", 7447).is_err());
        assert!(normalize_zenoh_endpoint("tcp/192.168.1.1\":7447", 7447).is_err());
        assert!(normalize_zenoh_endpoint("http://192.168.1.1:7447", 7447).is_err());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_thread = std::thread::spawn(move || {
            let _ = listener.accept();
        });
        let rec = PhysicalRobotRecord {
            robot_id: "probe-local".into(),
            display_name: "Local Probe".into(),
            profile_id: "unitree_g1_23dof_dex1_real".into(),
            transport: PhysicalRobotTransport::ExistingArpZenoh {
                arp_ws_url: String::new(),
                zenoh_endpoint: format!("127.0.0.1:{port}"),
            },
            confirmed_mac: None,
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: false,
        };
        assert_eq!(
            effective_zenoh_endpoint(&rec).unwrap(),
            format!("tcp/127.0.0.1:{port}")
        );
        let (target, elapsed) = probe_tcp_target(&rec, Duration::from_secs(2)).unwrap();
        assert!(target.contains(&format!("tcp/127.0.0.1:{port}")));
        assert!(elapsed < Duration::from_secs(2));
        let _ = accept_thread.join();
    }

    #[test]
    fn red_green_m1_fleet_builtin_samples_idempotent_offline() {
        let mut reg = RobotFleetRegistry::default();
        assert!(reg.ensure_builtin_samples());
        assert!(reg.seeded_v2);
        assert_eq!(reg.robots.len(), 2);
        assert!(reg.robots.iter().all(|r| r.builtin_sample));
        assert!(reg.robots.iter().all(|r| r.confirmed_mac.is_none()));
        assert!(!reg.ensure_builtin_samples());

        // Removing a sample after v2 seeding must not re-add it on subsequent checks.
        reg.remove("sample-so101-desk-02").unwrap();
        assert!(!reg.ensure_builtin_samples());
        assert!(!reg.upgrade_legacy_seeded_so101_sample());
        assert_eq!(reg.robots.len(), 1);
    }

    #[test]
    fn red_green_serial_usb_missing_port_honestly_reports_wait_device_and_preserves_deleted_sample() {
        let missing_port = if cfg!(windows) {
            "COM249".to_string()
        } else {
            "/dev/ttyACM249".to_string()
        };
        let rec = PhysicalRobotRecord {
            robot_id: "so101-usb-test".into(),
            display_name: "SO-101 USB Test".into(),
            profile_id: "so101_follower".into(),
            transport: PhysicalRobotTransport::SerialUsb {
                follower_port: missing_port.clone(),
                leader_port: None,
                calibration_dir: None,
                baud_rate: default_serial_baud_rate(),
            },
            confirmed_mac: None,
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: false,
        };
        assert!(rec.is_serial_usb());
        assert!(!rec.hardware_identity_ready());
        assert!(effective_zenoh_endpoint(&rec).unwrap_err().contains("SerialUsb"));
        let err = probe_tcp_target(&rec, Duration::from_millis(200)).unwrap_err();
        assert!(err.contains("WAIT_DEVICE"), "expected WAIT_DEVICE, got: {err}");
        assert!(err.contains(&missing_port));

        // Legacy placeholder upgrade only upgrades an existing builtin record, never re-inserts.
        let mut reg = RobotFleetRegistry {
            robots: vec![PhysicalRobotRecord {
                robot_id: "sample-so101-desk-02".into(),
                display_name: "SO-101 Legacy".into(),
                profile_id: "so101_follower".into(),
                transport: PhysicalRobotTransport::ExistingArpZenoh {
                    arp_ws_url: "ws://192.0.2.102:8090/ws".into(),
                    zenoh_endpoint: "tcp/192.0.2.102:7447".into(),
                },
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: true,
            }],
            default_robot_id: None,
            seeded_v2: true,
        };
        assert!(reg.upgrade_legacy_seeded_so101_sample());
        assert!(reg.robots[0].is_serial_usb());
        assert!(!reg.upgrade_legacy_seeded_so101_sample());

        // User-edited record stays untouched.
        let mut custom = RobotFleetRegistry {
            robots: vec![PhysicalRobotRecord {
                robot_id: "sample-so101-desk-02".into(),
                display_name: "User Edited".into(),
                profile_id: "so101_follower".into(),
                transport: PhysicalRobotTransport::ExistingArpZenoh {
                    arp_ws_url: "ws://10.0.0.88:8090/ws".into(),
                    zenoh_endpoint: "tcp/10.0.0.88:7447".into(),
                },
                confirmed_mac: None,
                device_binding_sha256: None,
                last_seen_utc: None,
                builtin_sample: true,
            }],
            default_robot_id: None,
            seeded_v2: true,
        };
        assert!(!custom.upgrade_legacy_seeded_so101_sample());

        // Deleting sample keeps it deleted across ensure + upgrade.
        reg.remove("sample-so101-desk-02").unwrap();
        assert!(!reg.ensure_builtin_samples());
        assert!(!reg.upgrade_legacy_seeded_so101_sample());
        assert!(reg.robots.is_empty());
    }

    #[test]
    fn s3_serial_and_zenoh_error_contract_table() {
        let dir = tempfile::tempdir().unwrap();
        let bad_json = dir.path().join("bad.json");
        fs::write(&bad_json, b"{not valid json").unwrap();
        let good_json = dir.path().join("good.json");
        fs::write(&good_json, br#"{"homing_offset":0}"#).unwrap();
        let mock_dev = dir.path().join("mock_tty");
        fs::write(&mock_dev, b"").unwrap();

        // Validation table: (follower, leader, baud, expect_err_substr)
        let cases = [
            ("", None, 1_000_000, Some("E_INPUT_INVALID")),
            ("http://127.0.0.1:8080", None, 1_000_000, Some("E_INPUT_INVALID")),
            ("COM3", Some("COM3"), 1_000_000, Some("E_PORT_CONFLICT")),
            ("/dev/ttyACM0", Some("/dev/ttyACM0"), 1_000_000, Some("E_PORT_CONFLICT")),
            ("COM3", Some("COM4"), 1200, Some("E_INPUT_INVALID")),
            ("COM3", Some("COM4"), 1_000_000, None),
            ("/dev/ttyACM0", Some("/dev/ttyACM1"), 1_000_000, None),
        ];
        for (f, l, b, want) in cases {
            let res = validate_serial_usb_transport(f, l, b);
            match want {
                Some(code) => assert!(
                    res.as_ref().is_err_and(|e| e.contains(code)),
                    "case ({f}, {l:?}, {b}): expected {code}, got {res:?}"
                ),
                None => assert!(res.is_ok(), "case ({f}, {l:?}, {b}): {res:?}"),
            }
        }

        // Calibration table
        assert_eq!(calibration_path_valid_readonly(None).unwrap(), true);
        assert_eq!(
            calibration_path_valid_readonly(Some(dir.path().join("missing.json").to_str().unwrap()))
                .unwrap(),
            false
        );
        assert!(calibration_path_valid_readonly(Some(bad_json.to_str().unwrap()))
            .unwrap_err()
            .contains("E_CALIB_JSON_INVALID"));
        assert_eq!(
            calibration_path_valid_readonly(Some(good_json.to_str().unwrap())).unwrap(),
            true
        );

        // V-05 Chinese I/O error mapping
        assert_eq!(
            localize_probe_io_err_zh(&std::io::Error::from(std::io::ErrorKind::TimedOut)),
            "连接超时"
        );
        assert_eq!(
            localize_probe_io_err_zh(&std::io::Error::from(
                std::io::ErrorKind::ConnectionRefused
            )),
            "目标拒绝连接"
        );

        // Legacy physical_robots.json round-trip with SerialUsb alongside old variants
        let legacy_json = r#"{
          "robots": [
            {
              "robot_id": "g1-old",
              "display_name": "G1 Old",
              "profile_id": "unitree_g1_23dof_dex1_real",
              "transport": {
                "mode": "direct_ethernet",
                "interface_name": "eth0",
                "robot_ip": "192.168.123.164",
                "arp_port": 8090,
                "zenoh_port": 7447
              }
            }
          ],
          "seeded_v2": true
        }"#;
        let parsed: RobotFleetRegistry = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.robots.len(), 1);
        assert!(!parsed.robots[0].is_serial_usb());
        assert!(serial_port_exists_readonly(mock_dev.to_str().unwrap()));
    }

    #[test]
    fn red_green_pr142_fu_corrupt_json_never_overwritten_and_cache_invalidates_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(PHYSICAL_ROBOTS_FILE);
        let corrupt = b"{ invalid json content";
        fs::write(&target, corrupt).unwrap();

        let seeded = RobotFleetRegistry::load_from_seeded(dir.path());
        assert!(!seeded.robots.is_empty(), "returns in-memory samples when corrupt");
        assert_eq!(
            fs::read(&target).unwrap(),
            corrupt,
            "corrupt physical_robots.json must never be overwritten on startup"
        );

        let dir2 = tempfile::tempdir().unwrap();
        let mut reg = RobotFleetRegistry::default();
        reg.save_to(dir2.path()).unwrap();
        let c1 = RobotFleetRegistry::load_from_cached(dir2.path());
        assert!(c1.robots.is_empty());

        reg.upsert(PhysicalRobotRecord {
            robot_id: "cache-test-1".into(),
            display_name: "Cache Test".into(),
            profile_id: "unitree_g1_23dof_dex1".into(),
            transport: PhysicalRobotTransport::DirectEthernet {
                interface_name: "eth0".into(),
                robot_ip: "192.0.2.50".into(),
                arp_port: 8090,
                zenoh_port: 7447,
            },
            confirmed_mac: None,
            device_binding_sha256: None,
            last_seen_utc: None,
            builtin_sample: false,
        })
        .unwrap();
        reg.save_to(dir2.path()).unwrap();
        let c2 = RobotFleetRegistry::load_from_cached(dir2.path());
        assert_eq!(c2.robots.len(), 1);
        assert_eq!(c2.robots[0].robot_id, "cache-test-1");

        // Concurrent saves must use unique temp files, leave zero .tmp leftovers, and keep cache == disk.
        let dir3 = tempfile::tempdir().unwrap();
        let mut handles = Vec::new();
        for i in 0..8usize {
            let p = dir3.path().to_path_buf();
            handles.push(std::thread::spawn(move || {
                let mut r = RobotFleetRegistry::default();
                r.upsert(PhysicalRobotRecord {
                    robot_id: format!("concurrent-{i}"),
                    display_name: format!("Concurrent {i}"),
                    profile_id: "unitree_g1_23dof_dex1".into(),
                    transport: PhysicalRobotTransport::DirectEthernet {
                        interface_name: "eth0".into(),
                        robot_ip: format!("192.0.2.{}", 60 + i),
                        arp_port: 8090,
                        zenoh_port: 7447,
                    },
                    confirmed_mac: None,
                    device_binding_sha256: None,
                    last_seen_utc: None,
                    builtin_sample: false,
                })
                .unwrap();
                r.save_to(&p).unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let leftovers: Vec<_> = fs::read_dir(dir3.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover .tmp files: {leftovers:?}");
        let disk = RobotFleetRegistry::load_from(dir3.path());
        let cached = RobotFleetRegistry::load_from_cached(dir3.path());
        assert_eq!(disk.robots, cached.robots);
    }
}
