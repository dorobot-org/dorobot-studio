//! Zero-CLI local service supervisor, Python/script discovery, dependency pre-flight probe,
//! virtual-NIC-filtered LAN IPv4 discovery, and zero-orphan child process lifecycle.
//!
//! Gate C security guarantees:
//! - Only the hardcoded [`ManagedServiceKind`] scripts under canonical `studio_root` may be spawned.
//! - Untrusted manifest `worker_python` values are never read or executed here.
//! - `ServiceOwnership::External` servers are attached read-only and NEVER terminated on stop/drop.
//! - `ServiceOwnership::Managed` servers are bound to a Windows Kill-On-Close Job Object or Unix
//!   process group + `--parent-watchdog-stdin` so Stop / Drop / window close leaves zero orphans.

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_LOG_RING_LINES: usize = 40;
const MAX_LOG_LINE_CHARS: usize = 512;
const MAX_LOG_TAIL_LINES: usize = 6;
const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;
const PROBE_CACHE_TTL: Duration = Duration::from_secs(30);

/// Hardcoded allowlist of bundled local helper scripts that Studio may launch on user action.
/// (PICO 4 WebXR HTTPS/WSS runs in-process in Rust via `unified_orchestration::pico4_xr`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedServiceKind {
    DsimMujoco,
    TrainWorker,
}

impl ManagedServiceKind {
    pub const fn script_rel_path(self) -> &'static str {
        match self {
            Self::DsimMujoco => "tools/g1_workbench/dsim_mujoco_server.py",
            Self::TrainWorker => "tools/g1_workbench/train_worker.py",
        }
    }

    pub const fn log_name(self) -> &'static str {
        match self {
            Self::DsimMujoco => "dsim_mujoco",
            Self::TrainWorker => "train_worker",
        }
    }

    pub const fn stop_grace(self) -> Duration {
        match self {
            Self::TrainWorker => Duration::from_millis(3000),
            Self::DsimMujoco => Duration::from_millis(1500),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceOwnership {
    #[default]
    None,
    /// Spawned by this Studio process; stopped cleanly on Stop / Drop / window close.
    Managed,
    /// Pre-existing healthy server detected before launch; attached only, never killed.
    External,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedServicePhase {
    #[default]
    Stopped,
    Probing,
    Starting,
    Running,
    Stopping,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedServiceStatus {
    pub phase: ManagedServicePhase,
    pub ownership: ServiceOwnership,
    pub endpoint: Option<String>,
    pub pid: Option<u32>,
    pub cuda_available: Option<bool>,
    pub device_label: Option<String>,
    pub error_zh: Option<String>,
    pub error_en: Option<String>,
    pub log_tail: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanInterfaceCandidate {
    pub ip: String,
    pub adapter: String,
    pub is_relay: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonProbeReport {
    pub python_path: PathBuf,
    pub missing_modules: Vec<String>,
    pub openssl_found: bool,
    pub cuda_available: Option<bool>,
    pub device_label: Option<String>,
    pub error_zh: Option<String>,
    pub error_en: Option<String>,
}

impl PythonProbeReport {
    pub fn is_ready(&self) -> bool {
        self.error_zh.is_none() && self.error_en.is_none() && self.missing_modules.is_empty()
    }
}

/// Strip Windows extended-length verbatim prefix (`\\?\`) for child CLI arguments.
pub fn strip_win_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{stripped}"))
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

fn has_bundled_workbench(dir: &Path) -> bool {
    dir.join(ManagedServiceKind::DsimMujoco.script_rel_path())
        .is_file()
}

/// Resolve the Studio root directory containing `tools/g1_workbench/*.py`.
/// If `DOROBOT_STUDIO_SOURCE_ROOT` is explicitly set and invalid, fails closed.
pub fn resolve_studio_root() -> Result<PathBuf, (String, String)> {
    if let Some(explicit) = std::env::var_os("DOROBOT_STUDIO_SOURCE_ROOT") {
        let p = PathBuf::from(explicit);
        if has_bundled_workbench(&p) {
            return Ok(strip_win_prefix(&p));
        }
        return Err((
            format!(
                "环境变量 DOROBOT_STUDIO_SOURCE_ROOT 无效（缺少内置服务脚本）: {}",
                p.display()
            ),
            format!(
                "DOROBOT_STUDIO_SOURCE_ROOT is invalid (missing bundled scripts): {}",
                p.display()
            ),
        ));
    }

    if let Some(res) = dorobot_studio_core::runtime::resources() {
        let cand = res.join("studio");
        if has_bundled_workbench(&cand) {
            return Ok(strip_win_prefix(&cand));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for rel in [
                "resources/studio",
                "studio",
                "../share/dorobot-studio/studio",
                "../lib/dorobot-studio/studio",
            ] {
                let cand = exe_dir.join(rel);
                if has_bundled_workbench(&cand) {
                    return Ok(strip_win_prefix(&cand));
                }
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors().take(5) {
            if has_bundled_workbench(anc) {
                return Ok(strip_win_prefix(anc));
            }
        }
    }

    let manifest_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    if has_bundled_workbench(&manifest_root) {
        return Ok(strip_win_prefix(&manifest_root));
    }

    Err((
        "未找到 DoRobot Studio 内置服务脚本目录（请检查安装完整性或设置 DOROBOT_STUDIO_SOURCE_ROOT）".into(),
        "Could not locate bundled DoRobot Studio scripts (reinstall or set DOROBOT_STUDIO_SOURCE_ROOT)".into(),
    ))
}

/// Resolve one of the allowlisted scripts and enforce canonical containment inside `studio_root`.
pub fn resolve_allowlisted_script(
    studio_root: &Path,
    kind: ManagedServiceKind,
) -> Result<PathBuf, (String, String)> {
    let canonical_root = fs::canonicalize(studio_root).map_err(|e| {
        (
            format!("无法解析 Studio 根目录 {}: {e}", studio_root.display()),
            format!("Cannot canonicalize studio root {}: {e}", studio_root.display()),
        )
    })?;
    let candidates: &[&str] = match kind {
        ManagedServiceKind::TrainWorker => &[
            "train_worker.py",
            "worker/train_worker.py",
            "tools/g1_workbench/train_worker.py",
        ],
        _ => &[kind.script_rel_path()],
    };
    let mut last_err: Option<std::io::Error> = None;
    for rel in candidates {
        let candidate = studio_root.join(rel);
        let canonical_script = match fs::canonicalize(&candidate) {
            Ok(p) => p,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        if !canonical_script.starts_with(&canonical_root) {
            return Err((
                format!("安全校验拒绝：脚本路径越界 {}", candidate.display()),
                format!("Security check rejected script outside studio_root: {}", candidate.display()),
            ));
        }
        if !canonical_script.is_file() {
            return Err((
                format!("内置脚本不是普通文件: {rel}"),
                format!("Bundled script is not a regular file: {rel}"),
            ));
        }
        return Ok(strip_win_prefix(&canonical_script));
    }
    let e = last_err
        .map(|err| err.to_string())
        .unwrap_or_else(|| "not found".to_string());
    Err((
        format!("内置脚本缺失 {}: {e}", kind.script_rel_path()),
        format!("Bundled script missing {}: {e}", kind.script_rel_path()),
    ))
}

fn is_windows_apps_stub(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    lower.contains(r"microsoft\windowsapps\")
}

fn parse_git_worktree_parent(studio_root: &Path) -> Option<PathBuf> {
    let dot_git = studio_root.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let content = fs::read_to_string(&dot_git).ok()?;
    let gitdir_raw = content
        .lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))?
        .trim();
    let gitdir = if Path::new(gitdir_raw).is_absolute() {
        PathBuf::from(gitdir_raw)
    } else {
        studio_root.join(gitdir_raw)
    };
    let canonical = fs::canonicalize(&gitdir).unwrap_or(gitdir);
    let normalized = canonical.to_string_lossy().replace('\\', "/");
    let marker = "/.git/worktrees/";
    let idx = normalized.find(marker)?;
    let parent_str = &normalized[..idx];
    let parent_path = strip_win_prefix(Path::new(parent_str));
    parent_path.is_dir().then_some(parent_path)
}

fn venv_python_in(base: &Path, name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        base.join(name).join("Scripts").join("python.exe")
    }
    #[cfg(not(windows))]
    {
        base.join(name).join("bin").join("python")
    }
}

fn find_on_path(binary_names: &[&str], skip_windows_apps: bool) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in binary_names {
            let cand = dir.join(name);
            if cand.is_file() && !(skip_windows_apps && is_windows_apps_stub(&cand)) {
                return Some(cand);
            }
        }
    }
    None
}

fn probe_python_executable(candidate: &Path) -> bool {
    if !candidate.is_file() || is_windows_apps_stub(candidate) {
        return false;
    }
    let mut cmd = Command::new(candidate);
    cmd.args(["-c", "import sys; assert sys.version_info >= (3, 10)"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_hidden_window(&mut cmd);
    cmd.status().is_ok_and(|s| s.success())
}

/// Discover Python interpreter following the Zero-CLI priority hierarchy.
/// If `DOROBOT_PYTHON` is explicitly set and invalid, fails closed without falling back.
pub fn discover_python(studio_root: &Path) -> Result<PathBuf, (String, String)> {
    if let Some(explicit) = std::env::var_os("DOROBOT_PYTHON") {
        let p = PathBuf::from(explicit);
        if probe_python_executable(&p) {
            return Ok(strip_win_prefix(&p));
        }
        return Err((
            format!(
                "环境变量 DOROBOT_PYTHON 无效或不是可用的 Python 3.10+ 解释器: {}",
                p.display()
            ),
            format!(
                "DOROBOT_PYTHON is invalid or not a working Python 3.10+ executable: {}",
                p.display()
            ),
        ));
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(res) = dorobot_studio_core::runtime::resources() {
        #[cfg(windows)]
        candidates.push(res.join("python").join("python.exe"));
        #[cfg(not(windows))]
        candidates.push(res.join("python").join("bin").join("python3"));
    }

    for venv in [".venv-robotics", ".venv"] {
        candidates.push(venv_python_in(studio_root, venv));
    }
    if let Some(parent_repo) = parse_git_worktree_parent(studio_root) {
        for venv in [".venv-robotics", ".venv"] {
            candidates.push(venv_python_in(&parent_repo, venv));
        }
    }

    for cand in candidates {
        if cand.is_file() && !is_windows_apps_stub(&cand) && probe_python_executable(&cand) {
            return Ok(strip_win_prefix(&cand));
        }
    }

    #[cfg(windows)]
    {
        // Try Windows py launcher for Python 3.12 first.
        if let Some(py_launcher) = find_on_path(&["py.exe"], true) {
            let mut cmd = Command::new(py_launcher);
            cmd.args(["-3.12", "-c", "import sys; print(sys.executable)"])
                .stdin(Stdio::null())
                .stderr(Stdio::null());
            configure_hidden_window(&mut cmd);
            if let Ok(out) = cmd.output() {
                if out.status.success() {
                    let exe = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let p = PathBuf::from(&exe);
                    if p.is_file() && !is_windows_apps_stub(&p) && probe_python_executable(&p) {
                        return Ok(strip_win_prefix(&p));
                    }
                }
            }
        }
        if let Some(sys_py) = find_on_path(&["python.exe"], true) {
            if probe_python_executable(&sys_py) {
                return Ok(strip_win_prefix(&sys_py));
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(sys_py) = find_on_path(&["python3.12", "python3"], false) {
            if probe_python_executable(&sys_py) {
                return Ok(sys_py);
            }
        }
    }

    Err((
        "未检测到可用 Python 3.10+ 环境（请安装 Python 3.12 或设置 DOROBOT_PYTHON 指向虚拟环境）".into(),
        "No working Python 3.10+ interpreter found (install Python 3.12 or set DOROBOT_PYTHON)".into(),
    ))
}

fn probe_cache() -> &'static Mutex<HashMap<(PathBuf, ManagedServiceKind), (Instant, PythonProbeReport)>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, ManagedServiceKind), (Instant, PythonProbeReport)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Probe Python dependencies for the specified managed service (cached for 30s).
pub fn probe_service_dependencies(python: &Path, kind: ManagedServiceKind) -> PythonProbeReport {
    let key = (python.to_path_buf(), kind);
    if let Ok(guard) = probe_cache().lock() {
        if let Some((at, report)) = guard.get(&key) {
            if at.elapsed() < PROBE_CACHE_TTL {
                return report.clone();
            }
        }
    }

    let report = run_python_dependency_probe(python, kind);
    if let Ok(mut guard) = probe_cache().lock() {
        guard.insert(key, (Instant::now(), report.clone()));
    }
    report
}

fn run_python_dependency_probe(python: &Path, kind: ManagedServiceKind) -> PythonProbeReport {
    let openssl_found = true;
    let script = match kind {
        ManagedServiceKind::DsimMujoco => {
            "import json, importlib.util; miss=[m for m in ('mujoco','numpy') if importlib.util.find_spec(m) is None]; print(json.dumps({'missing':miss}))"
        }
        ManagedServiceKind::TrainWorker => {
            "import json, importlib.util; mods=('torch','numpy','pyarrow','PIL'); miss=[m for m in mods if importlib.util.find_spec(m) is None]; cuda=None; dev=None\nif 'torch' not in miss:\n import torch\n cuda=bool(torch.cuda.is_available())\n dev=(torch.cuda.get_device_name(0) if cuda else 'CPU')\nprint(json.dumps({'missing':miss,'cuda':cuda,'device':dev}))"
        }
    };

    let mut cmd = Command::new(python);
    cmd.args(["-u", "-c", script])
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_hidden_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return PythonProbeReport {
                python_path: python.to_path_buf(),
                missing_modules: Vec::new(),
                openssl_found,
                cuda_available: None,
                device_label: None,
                error_zh: Some(format!("无法启动 Python 探测进程 ({}): {e}", python.display())),
                error_en: Some(format!("Failed to launch Python probe ({}): {e}", python.display())),
            };
        }
    };

    let timeout = match kind {
        ManagedServiceKind::TrainWorker => Duration::from_secs(6),
        ManagedServiceKind::DsimMujoco => Duration::from_secs(4),
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let Some(status) = status else {
        return PythonProbeReport {
            python_path: python.to_path_buf(),
            missing_modules: Vec::new(),
            openssl_found,
            cuda_available: None,
            device_label: None,
            error_zh: Some(format!(
                "Python 依赖预检超时（>{}s）：{}",
                timeout.as_secs(),
                python.display()
            )),
            error_en: Some(format!(
                "Python dependency probe timed out (>{}s): {}",
                timeout.as_secs(),
                python.display()
            )),
        };
    };

    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    let last_line = stdout.lines().rev().find(|l| l.trim().starts_with('{')).unwrap_or("");
    let parsed: Option<serde_json::Value> = serde_json::from_str(last_line).ok();
    if !status.success() || parsed.is_none() {
        return PythonProbeReport {
            python_path: python.to_path_buf(),
            missing_modules: Vec::new(),
            openssl_found,
            cuda_available: None,
            device_label: None,
            error_zh: Some(format!(
                "Python 依赖预检失败（退出码 {}），请检查 DOROBOT_PYTHON={}",
                status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "信号终止".into()),
                python.display()
            )),
            error_en: Some(format!(
                "Python dependency probe failed (rc={}); check DOROBOT_PYTHON={}",
                status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".into()),
                python.display()
            )),
        };
    }

    let doc = parsed.unwrap();
    let missing: Vec<String> = doc
        .get("missing")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let cuda_available = doc.get("cuda").and_then(serde_json::Value::as_bool);
    let device_label = doc
        .get("device")
        .and_then(serde_json::Value::as_str)
        .map(sanitize_log_line);

    let (error_zh, error_en) = if !missing.is_empty() {
        let pip_hint = match kind {
            ManagedServiceKind::DsimMujoco => "pip install mujoco numpy",
            ManagedServiceKind::TrainWorker => "pip install torch numpy pyarrow pillow",
        };
        (
            Some(format!(
                "缺少 Python 依赖 [{}]（当前: {}）。请运行 `{pip_hint}` 或设置 DOROBOT_PYTHON。",
                missing.join(", "),
                python.display()
            )),
            Some(format!(
                "Missing Python modules [{}] ({}). Run `{pip_hint}` or set DOROBOT_PYTHON.",
                missing.join(", "),
                python.display()
            )),
        )
    } else {
        (None, None)
    };

    PythonProbeReport {
        python_path: python.to_path_buf(),
        missing_modules: missing,
        openssl_found,
        cuda_available,
        device_label,
        error_zh,
        error_en,
    }
}

/// Pure filter used by both OS enumeration and S5 unit tests.
pub fn filter_lan_ipv4_candidates(
    raw: Vec<(String, String)>,
    include_relay: bool,
) -> Vec<LanInterfaceCandidate> {
    const VIRTUAL_TOKENS: &[&str] = &[
        "docker",
        "br-",
        "veth",
        "virbr",
        "tun",
        "tap",
        "utun",
        "vethernet",
        "wsl",
        "vmware",
        "virtualbox",
        "meta",
        "clash",
        "mihomo",
        "sing-box",
        "tailscale",
        "wireguard",
        "zerotier",
    ];
    let mut parsed: Vec<(Ipv4Addr, String, bool)> = Vec::new();
    let mut seen: Vec<Ipv4Addr> = Vec::new();
    for (adapter, ip_str) in raw {
        let Ok(addr) = ip_str.trim().parse::<Ipv4Addr>() else {
            continue;
        };
        if seen.contains(&addr) {
            continue;
        }
        let o = addr.octets();
        let is_loopback = o[0] == 127;
        let is_link_local = o[0] == 169 && o[1] == 254;
        let is_tun_fake = o[0] == 198 && (o[1] == 18 || o[1] == 19);
        let is_cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
        if is_loopback || is_link_local || is_tun_fake {
            continue;
        }
        if is_cgnat && !include_relay {
            continue;
        }
        let low = adapter.to_ascii_lowercase();
        let is_virtual = VIRTUAL_TOKENS.iter().any(|tok| low.contains(tok));
        if is_virtual && !(include_relay && is_cgnat) {
            continue;
        }
        seen.push(addr);
        parsed.push((addr, adapter.trim().to_string(), is_cgnat));
    }

    let is_192_or_10 = |ip: Ipv4Addr| {
        let o = ip.octets();
        (o[0] == 192 && o[1] == 168) || o[0] == 10
    };
    let is_172_priv = |ip: Ipv4Addr| {
        let o = ip.octets();
        o[0] == 172 && (16..=31).contains(&o[1])
    };
    let has_primary_lan = parsed.iter().any(|(ip, _, _)| is_192_or_10(*ip));
    parsed.retain(|(ip, _, _)| !(has_primary_lan && is_172_priv(*ip)));

    parsed.sort_by_key(|(ip, adapter, is_relay)| {
        let o = ip.octets();
        let rank = if o[0] == 192 && o[1] == 168 {
            0u8
        } else if o[0] == 10 {
            1
        } else if is_172_priv(*ip) {
            2
        } else if *is_relay {
            3
        } else {
            4
        };
        (rank, adapter.to_ascii_lowercase(), o)
    });

    parsed
        .into_iter()
        .map(|(ip, adapter, is_relay)| LanInterfaceCandidate {
            ip: ip.to_string(),
            adapter,
            is_relay,
        })
        .collect()
}

/// Enumerate real physical LAN IPv4 addresses on this machine.
pub fn list_lan_ipv4_candidates(include_relay: bool) -> Vec<LanInterfaceCandidate> {
    let mut raw: Vec<(String, String)> = Vec::new();
    #[cfg(windows)]
    {
        let mut cmd = Command::new("ipconfig");
        cmd.stdin(Stdio::null()).stderr(Stdio::null());
        configure_hidden_window(&mut cmd);
        if let Ok(output) = cmd.output() {
            let text = String::from_utf8_lossy(&output.stdout);
            let mut adapter = String::new();
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                if !line.starts_with(char::is_whitespace) && line.trim_end().ends_with(':') {
                    adapter = line.trim_end().trim_end_matches(':').trim().to_string();
                    continue;
                }
                let low = line.to_ascii_lowercase();
                if low.contains("ipv4") || low.contains("ip address") {
                    if let Some(ip) = extract_first_ipv4(line) {
                        raw.push((adapter.clone(), ip));
                    }
                }
            }
        }
    }
    #[cfg(unix)]
    {
        unsafe {
            let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
            if libc::getifaddrs(&mut head) == 0 && !head.is_null() {
                let mut cur = head;
                while !cur.is_null() {
                    let ifa = &*cur;
                    let flags = ifa.ifa_flags as i32;
                    let up = (flags & libc::IFF_UP) != 0;
                    let loopback = (flags & libc::IFF_LOOPBACK) != 0;
                    if up && !loopback && !ifa.ifa_addr.is_null() && !ifa.ifa_name.is_null() {
                        if (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET {
                            let sa_in = ifa.ifa_addr as *const libc::sockaddr_in;
                            let bytes = (*sa_in).sin_addr.s_addr.to_ne_bytes();
                            let ip = Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]);
                            let name = std::ffi::CStr::from_ptr(ifa.ifa_name)
                                .to_string_lossy()
                                .into_owned();
                            raw.push((name, ip.to_string()));
                        }
                    }
                    cur = ifa.ifa_next;
                }
                libc::freeifaddrs(head);
            }
        }
    }
    filter_lan_ipv4_candidates(raw, include_relay)
}

#[cfg(windows)]
fn extract_first_ipv4(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            let token = &line[start..i];
            if token.parse::<Ipv4Addr>().is_ok() {
                return Some(token.to_string());
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Probe plain loopback `http://127.0.0.1:<port>/health` (hardcoded loopback only).
pub fn probe_http_health_json(port: u16, timeout: Duration) -> Option<serde_json::Value> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 1024];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > 64 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let split = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header = std::str::from_utf8(&buf[..split]).ok()?;
    if !header.lines().next()?.contains(" 200 ") {
        return None;
    }
    serde_json::from_slice(&buf[split + 4..]).ok()
}

/// Check if a loopback TCP port is currently bound/listening.
#[cfg(test)]
fn is_loopback_port_open(port: u16, timeout: Duration) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), timeout).is_ok()
}

/// Find an available loopback TCP port starting at `base`, checking up to `attempts` offsets.
#[cfg(test)]
fn find_available_port(base: u16, attempts: u16) -> Option<u16> {
    for k in 0..attempts {
        let Some(p) = base.checked_add(k) else {
            break;
        };
        if p == 0 {
            continue;
        }
        if TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return Some(p);
        }
    }
    None
}

/// Find an available loopback `(control_port, data_port)` pair starting at `(base_ctrl, base_ctrl+1)`.
pub fn find_available_port_pair(base_ctrl: u16, attempts: u16) -> Option<(u16, u16)> {
    for k in 0..attempts {
        let Some(ctrl) = base_ctrl.checked_add(k.saturating_mul(2)) else {
            break;
        };
        let Some(data) = ctrl.checked_add(1) else {
            break;
        };
        if let (Ok(l1), Ok(l2)) = (
            TcpListener::bind(("127.0.0.1", ctrl)),
            TcpListener::bind(("127.0.0.1", data)),
        ) {
            drop(l2);
            drop(l1);
            return Some((ctrl, data));
        }
    }
    None
}

/// Strip ASCII control characters and truncate to `<= 512` chars for safe UI/log display.
pub fn sanitize_log_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_LOG_LINE_CHARS));
    for ch in raw.chars() {
        if ch.is_control() && ch != '\t' {
            continue;
        }
        out.push(ch);
        if out.chars().count() >= MAX_LOG_LINE_CHARS {
            break;
        }
    }
    out.trim_end().to_string()
}

fn push_log_ring(ring: &Arc<Mutex<VecDeque<String>>>, line: &str) {
    let clean = sanitize_log_line(line);
    if clean.is_empty() {
        return;
    }
    if let Ok(mut guard) = ring.lock() {
        if guard.len() >= MAX_LOG_RING_LINES {
            guard.pop_front();
        }
        guard.push_back(clean);
    }
}

fn open_bounded_log_file(kind: ManagedServiceKind) -> Option<fs::File> {
    let dir = dorobot_studio_core::runtime::user_data().join("logs");
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{}.log", kind.log_name()));
    let truncate = fs::metadata(&path)
        .map(|m| m.len() >= MAX_LOG_FILE_BYTES)
        .unwrap_or(false);
    OpenOptions::new()
        .create(true)
        .write(true)
        .append(!truncate)
        .truncate(truncate)
        .open(&path)
        .ok()
}

#[cfg(windows)]
fn configure_hidden_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn configure_hidden_window(_cmd: &mut Command) {}

#[cfg(windows)]
mod win_job {
    use std::{ffi::c_void, io, mem::size_of, mem::zeroed, ptr};

    pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct JobObjectBasicLimitInformation {
        pub per_process_user_time_limit: i64,
        pub per_job_user_time_limit: i64,
        pub limit_flags: u32,
        pub minimum_working_set_size: usize,
        pub maximum_working_set_size: usize,
        pub active_process_limit: u32,
        pub affinity: usize,
        pub priority_class: u32,
        pub scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct IoCounters {
        pub read_operation_count: u64,
        pub write_operation_count: u64,
        pub other_operation_count: u64,
        pub read_transfer_count: u64,
        pub write_transfer_count: u64,
        pub other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct JobObjectExtendedLimitInformation {
        pub basic_limit_information: JobObjectBasicLimitInformation,
        pub io_info: IoCounters,
        pub process_memory_limit: usize,
        pub job_memory_limit: usize,
        pub peak_process_memory_used: usize,
        pub peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_info_class: i32,
            lp_job_object_info: *const c_void,
            cb_job_object_info_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn TerminateJobObject(h_job: *mut c_void, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub struct KillOnCloseJob {
        handle: *mut c_void,
    }

    // Win32 job handles are safe to transfer across threads.
    unsafe impl Send for KillOnCloseJob {}

    impl KillOnCloseJob {
        pub fn create_and_assign(process_handle: *mut c_void) -> io::Result<Self> {
            let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self { handle: raw };
            let mut info: JobObjectExtendedLimitInformation = unsafe { zeroed() };
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&info as *const JobObjectExtendedLimitInformation).cast(),
                    size_of::<JobObjectExtendedLimitInformation>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let assigned = unsafe { AssignProcessToJobObject(job.handle, process_handle) };
            if assigned == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }

        pub fn terminate(&self, exit_code: u32) {
            if !self.handle.is_null() {
                unsafe {
                    TerminateJobObject(self.handle, exit_code);
                }
            }
        }
    }

    impl Drop for KillOnCloseJob {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    CloseHandle(self.handle);
                }
                self.handle = ptr::null_mut();
            }
        }
    }
}

/// Owned child process bound to a kill-on-close Job Object (Windows) or process group (Unix).
pub struct ManagedChild {
    pub kind: ManagedServiceKind,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    pid: u32,
    log_ring: Arc<Mutex<VecDeque<String>>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    stopped: bool,
    #[cfg(windows)]
    win_job: Option<win_job::KillOnCloseJob>,
}

#[cfg(target_os = "linux")]
type SpawnJob = (Command, mpsc::SyncSender<std::io::Result<Child>>);

#[cfg(target_os = "linux")]
fn linux_spawner_tx() -> &'static Mutex<mpsc::Sender<SpawnJob>> {
    static SPAWNER: OnceLock<Mutex<mpsc::Sender<SpawnJob>>> = OnceLock::new();
    SPAWNER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SpawnJob>();
        thread::Builder::new()
            .name("dorobot-linux-spawner".into())
            .spawn(move || {
                while let Ok((mut cmd, reply_tx)) = rx.recv() {
                    let _ = reply_tx.send(cmd.spawn());
                }
            })
            .expect("spawn process-lifetime dorobot-linux-spawner thread");
        Mutex::new(tx)
    })
}

/// Spawn a managed child process with process-group isolation and (on Linux)
/// `PR_SET_PDEATHSIG` bound to a process-lifetime spawner thread so exiting a
/// short-lived caller thread never kills the child.
fn spawn_managed_command(mut cmd: Command) -> std::io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        #[cfg(target_os = "linux")]
        {
            let parent_pid = unsafe { libc::getpid() };
            unsafe {
                cmd.pre_exec(move || {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    if libc::getppid() != parent_pid {
                        libc::kill(libc::getpid(), libc::SIGTERM);
                    }
                    Ok(())
                });
            }
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let tx = linux_spawner_tx()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            tx.send((cmd, reply_tx)).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "dorobot-linux-spawner thread exited",
                )
            })?;
            drop(tx);
            return reply_rx.recv().map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "dorobot-linux-spawner dropped reply",
                )
            })?;
        }
    }
    cmd.spawn()
}

impl ManagedChild {
    #[cfg(test)]
    pub(crate) fn spawn_test_shell(kind: ManagedServiceKind, sh_cmd: &str) -> Self {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", sh_cmd]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", sh_cmd]);
            c
        };
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_hidden_window(&mut cmd);
        let mut raw_child = spawn_managed_command(cmd).expect("spawn test shell child");
        let pid = raw_child.id();
        #[cfg(windows)]
        let job = {
            use std::os::windows::io::AsRawHandle;
            win_job::KillOnCloseJob::create_and_assign(raw_child.as_raw_handle()).ok()
        };
        Self {
            kind,
            stdin: raw_child.stdin.take(),
            child: Some(raw_child),
            pid,
            log_ring: Arc::new(Mutex::new(VecDeque::new())),
            stdout_thread: None,
            stderr_thread: None,
            stopped: false,
            #[cfg(windows)]
            win_job: job,
        }
    }

    /// Spawn an allowlisted bundled Python service with watchdog stdin and bounded log capture.
    pub fn spawn_allowlisted(
        kind: ManagedServiceKind,
        studio_root: &Path,
        python: &Path,
        args: &[String],
        envs: &[(&str, &str)],
        unset_envs: &[&str],
        stdout_line_tx: Option<mpsc::Sender<String>>,
    ) -> Result<Self, (String, String)> {
        Self::spawn_allowlisted_inner(
            kind,
            studio_root,
            python,
            args,
            envs,
            unset_envs,
            false,
            stdout_line_tx,
        )
    }

    /// Spawn an allowlisted worker with `env_clear()` + explicit runtime-only env allowlist,
    /// preventing parent secrets (`DOROBOT_TRAIN_GATEWAY_TOKEN`, `DOROBOT_VLM_*`, `HF_TOKEN`, etc.)
    /// from leaking into training subprocesses.
    pub fn spawn_allowlisted_sanitized_env(
        kind: ManagedServiceKind,
        studio_root: &Path,
        python: &Path,
        args: &[String],
        envs: &[(&str, &str)],
        unset_envs: &[&str],
        stdout_line_tx: Option<mpsc::Sender<String>>,
    ) -> Result<Self, (String, String)> {
        Self::spawn_allowlisted_inner(
            kind,
            studio_root,
            python,
            args,
            envs,
            unset_envs,
            true,
            stdout_line_tx,
        )
    }

    fn spawn_allowlisted_inner(
        kind: ManagedServiceKind,
        studio_root: &Path,
        python: &Path,
        args: &[String],
        envs: &[(&str, &str)],
        unset_envs: &[&str],
        clear_parent_env: bool,
        stdout_line_tx: Option<mpsc::Sender<String>>,
    ) -> Result<Self, (String, String)> {
        let script = resolve_allowlisted_script(studio_root, kind)?;
        let mut cmd = Command::new(python);
        cmd.current_dir(studio_root)
            .arg("-u")
            .arg(&script)
            .args(args)
            .arg("--parent-watchdog-stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if clear_parent_env {
            let allowlisted = build_sanitized_worker_env(std::env::vars_os());
            cmd.env_clear();
            for (k, v) in allowlisted {
                cmd.env(k, v);
            }
        }
        cmd.env("PYTHONUTF8", "1");
        for k in unset_envs {
            cmd.env_remove(k);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        configure_hidden_window(&mut cmd);
        let mut child = spawn_managed_command(cmd).map_err(|e| {
            (
                format!("启动 {} 失败: {e}", kind.script_rel_path()),
                format!("Failed to spawn {}: {e}", kind.script_rel_path()),
            )
        })?;
        let pid = child.id();

        #[cfg(windows)]
        let win_job = {
            use std::os::windows::io::AsRawHandle;
            match win_job::KillOnCloseJob::create_and_assign(child.as_raw_handle()) {
                Ok(j) => Some(j),
                Err(_) => None,
            }
        };

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let log_ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_RING_LINES)));
        let log_file = Arc::new(Mutex::new(open_bounded_log_file(kind)));

        let stdout_thread = stdout.map(|out| {
            let ring = Arc::clone(&log_ring);
            let file = Arc::clone(&log_file);
            thread::Builder::new()
                .name(format!("svc-{}-out", kind.log_name()))
                .spawn(move || {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        if let Some(ref tx) = stdout_line_tx {
                            let _ = tx.send(line.clone());
                        }
                        if !line.starts_with("PICO4_READY_JSON:")
                            && !line.starts_with("PICO4_PIN_JSON:")
                            && !line.starts_with("DOROBOT_TRAIN_EVENT:")
                        {
                            push_log_ring(&ring, &line);
                            if let Ok(mut f_guard) = file.lock() {
                                if let Some(f) = f_guard.as_mut() {
                                    let _ = writeln!(f, "{}", sanitize_log_line(&line));
                                }
                            }
                        }
                    }
                })
                .ok()
        }).flatten();

        let stderr_thread = stderr.map(|err| {
            let ring = Arc::clone(&log_ring);
            let file = Arc::clone(&log_file);
            thread::Builder::new()
                .name(format!("svc-{}-err", kind.log_name()))
                .spawn(move || {
                    for line in BufReader::new(err).lines().map_while(Result::ok) {
                        push_log_ring(&ring, &line);
                        if let Ok(mut f_guard) = file.lock() {
                            if let Some(f) = f_guard.as_mut() {
                                let _ = writeln!(f, "{}", sanitize_log_line(&line));
                            }
                        }
                    }
                })
                .ok()
        }).flatten();

        Ok(Self {
            kind,
            child: Some(child),
            stdin,
            pid,
            log_ring,
            stdout_thread,
            stderr_thread,
            stopped: false,
            #[cfg(windows)]
            win_job,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_alive(&mut self) -> bool {
        if self.stopped {
            return false;
        }
        let Some(child) = &mut self.child else {
            return false;
        };
        matches!(child.try_wait(), Ok(None))
    }

    pub fn log_tail(&self) -> Vec<String> {
        self.log_ring
            .lock()
            .map(|g| {
                let skip = g.len().saturating_sub(MAX_LOG_TAIL_LINES);
                g.iter().skip(skip).cloned().collect()
            })
            .unwrap_or_default()
    }

    pub fn full_log_text(&self) -> String {
        self.log_ring
            .lock()
            .map(|g| g.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default()
    }

    pub fn stop_graceful(&mut self, grace: Duration) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        // Close stdin first to trigger the Python `--parent-watchdog-stdin` graceful shutdown.
        self.stdin.take();

        let exited = if let Some(child) = &mut self.child {
            let deadline = Instant::now() + grace;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break true,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(30));
                    }
                    _ => break false,
                }
            }
        } else {
            true
        };

        if !exited {
            #[cfg(windows)]
            {
                if let Some(job) = &self.win_job {
                    job.terminate(1);
                }
                if let Some(child) = &mut self.child {
                    let _ = child.kill();
                }
            }
            #[cfg(unix)]
            {
                unsafe {
                    if libc::kill(-(self.pid as libc::pid_t), libc::SIGTERM) != 0 {
                        libc::kill(self.pid as libc::pid_t, libc::SIGTERM);
                    }
                }
                let kill_deadline = Instant::now() + Duration::from_millis(800);
                let mut done = false;
                if let Some(child) = &mut self.child {
                    while Instant::now() < kill_deadline {
                        if matches!(child.try_wait(), Ok(Some(_))) {
                            done = true;
                            break;
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                }
                if !done {
                    unsafe {
                        if libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL) != 0 {
                            libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
                        }
                    }
                }
            }
        }

        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
        #[cfg(windows)]
        {
            self.win_job.take();
        }
        if let Some(t) = self.stdout_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.stop_graceful(Duration::from_millis(800));
    }
}

/// Spawn `dsim_mujoco_server.py` with Linux GL auto-fallback (`egl -> unset/glfw -> osmesa`)
/// when `MUJOCO_GL` is not explicitly set by the user (fixes P1-8 on Linux GUI sessions).
pub fn spawn_dsim_with_gl_fallback(
    studio_root: &Path,
    python: &Path,
    control_port: u16,
    data_port: u16,
    profile_id: &str,
    cancel: &AtomicBool,
) -> Result<ManagedChild, (String, String)> {
    spawn_dsim_with_scene_and_gl_fallback(
        studio_root,
        python,
        control_port,
        data_port,
        profile_id,
        None,
        None,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_dsim_with_scene_and_gl_fallback(
    studio_root: &Path,
    python: &Path,
    control_port: u16,
    data_port: u16,
    profile_id: &str,
    scene_id: Option<&str>,
    mjcf_path: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<ManagedChild, (String, String)> {
    let mut base_args = vec![
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--control-port".to_string(),
        control_port.to_string(),
        "--data-port".to_string(),
        data_port.to_string(),
        "--profile".to_string(),
        profile_id.to_string(),
    ];
    if let Some(sid) = scene_id.map(str::trim).filter(|s| !s.is_empty()) {
        base_args.push("--scene-id".to_string());
        base_args.push(sid.to_string());
    }
    if let Some(mp) = mjcf_path {
        base_args.push("--mjcf-path".to_string());
        base_args.push(mp.to_string_lossy().into_owned());
    }

    let gl_attempts: Vec<Option<&'static str>> = if cfg!(target_os = "linux")
        && std::env::var_os("MUJOCO_GL").is_none_or(|v| v.is_empty())
    {
        let has_egl = Path::new("/usr/lib/x86_64-linux-gnu/libEGL.so.1").is_file()
            || Path::new("/usr/lib/aarch64-linux-gnu/libEGL.so.1").is_file()
            || Path::new("/usr/lib/libEGL.so.1").is_file();
        if has_egl {
            vec![Some("egl"), None, Some("osmesa")]
        } else {
            vec![None, Some("osmesa")]
        }
    } else {
        vec![None]
    };

    let mut last_err = (
        "MuJoCo DSIM 启动失败".to_string(),
        "MuJoCo DSIM failed to start".to_string(),
    );

    for (idx, gl_choice) in gl_attempts.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(("已取消启动仿真环境".into(), "Simulation startup cancelled".into()));
        }
        let envs: Vec<(&str, &str)> = match gl_choice {
            Some(v) => vec![("MUJOCO_GL", *v)],
            None => Vec::new(),
        };
        let unset_envs: Vec<&str> = if cfg!(target_os = "linux")
            && gl_choice.is_none()
            && std::env::var_os("MUJOCO_GL").is_none_or(|v| v.is_empty())
        {
            vec!["MUJOCO_GL"]
        } else {
            Vec::new()
        };
        let mut child = ManagedChild::spawn_allowlisted(
            ManagedServiceKind::DsimMujoco,
            studio_root,
            python,
            &base_args,
            &envs,
            &unset_envs,
            None,
        )?;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if cancel.load(Ordering::SeqCst) {
                child.stop_graceful(Duration::from_millis(800));
                return Err(("已取消启动仿真环境".into(), "Simulation startup cancelled".into()));
            }
            if let Some(health) = probe_http_health_json(control_port, Duration::from_millis(300)) {
                if health.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
                    && health.get("control_port").is_some()
                {
                    return Ok(child);
                }
            }
            if !child.is_alive() {
                let logs = child.full_log_text();
                let gl_err = {
                    let low = logs.to_ascii_lowercase();
                    low.contains("glfw")
                        || low.contains("egl")
                        || low.contains("osmesa")
                        || low.contains("opengl")
                        || low.contains("display")
                };
                let tail_snip = child.log_tail().join(" | ");
                last_err = (
                    format!("MuJoCo DSIM 异常退出（GL={gl_choice:?}）：{tail_snip}"),
                    format!("MuJoCo DSIM exited (GL={gl_choice:?}): {tail_snip}"),
                );
                child.stop_graceful(Duration::from_millis(300));
                if gl_err && idx + 1 < gl_attempts.len() {
                    break; // Retry with next GL backend.
                }
                return Err(last_err);
            }
            if Instant::now() >= deadline {
                let tail_snip = child.log_tail().join(" | ");
                child.stop_graceful(Duration::from_millis(800));
                return Err((
                    format!("MuJoCo DSIM 启动超时（>15s）：{tail_snip}"),
                    format!("MuJoCo DSIM startup timed out (>15s): {tail_snip}"),
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_and_canonical_containment_and_missing_env_fail_closed() {
        let root = resolve_studio_root().unwrap();
        for kind in [
            ManagedServiceKind::DsimMujoco,
            ManagedServiceKind::TrainWorker,
        ] {
            let p = resolve_allowlisted_script(&root, kind).unwrap();
            assert!(p.is_file(), "missing allowlisted script: {}", p.display());
            assert!(
                !p.to_string_lossy().starts_with(r"\\?\"),
                "Windows verbatim prefix should be stripped"
            );
        }

        // Canonical root with missing script fails closed.
        let tmp = tempfile::tempdir().unwrap();
        assert!(resolve_allowlisted_script(tmp.path(), ManagedServiceKind::DsimMujoco).is_err());

        // Windows x86_64 Job Object struct size matches Win32 ABI (144 bytes).
        #[cfg(all(windows, target_pointer_width = "64"))]
        assert_eq!(
            std::mem::size_of::<win_job::JobObjectExtendedLimitInformation>(),
            144
        );
    }

    #[test]
    fn s5_filter_lan_ipv4_candidates_excludes_tun_virtual_docker_and_loopback() {
        let raw = vec![
            ("Loopback Pseudo-Interface 1".into(), "127.0.0.1".into()),
            ("Meta".into(), "198.19.0.1".into()),
            ("Tailscale".into(), "100.64.0.5".into()),
            ("vEthernet (WSL)".into(), "172.17.0.1".into()),
            ("docker0".into(), "172.18.0.1".into()),
            ("LinkLocal".into(), "169.254.1.2".into()),
            ("Wireless LAN adapter WLAN".into(), "192.168.123.103".into()),
        ];
        let direct = filter_lan_ipv4_candidates(raw.clone(), false);
        assert_eq!(direct.len(), 1, "unexpected candidates: {direct:?}");
        assert_eq!(direct[0].ip, "192.168.123.103");
        assert!(!direct[0].is_relay);

        // When relay mode is enabled, CGNAT/Tailscale is surfaced after physical LAN.
        let with_relay = filter_lan_ipv4_candidates(raw, true);
        assert_eq!(with_relay[0].ip, "192.168.123.103");
        assert!(with_relay.iter().any(|c| c.ip == "100.64.0.5" && c.is_relay));
        assert!(!with_relay.iter().any(|c| c.ip == "198.19.0.1"));
        assert!(!with_relay.iter().any(|c| c.ip == "172.17.0.1"));
        assert!(!with_relay.iter().any(|c| c.ip == "169.254.1.2"));
    }

    #[test]
    fn log_ring_truncates_bounds_and_strips_control_chars() {
        let ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_RING_LINES)));
        for i in 0..60 {
            push_log_ring(&ring, &format!("line-{i}\x1b[31m-{}", "a".repeat(600)));
        }
        let guard = ring.lock().unwrap();
        assert_eq!(guard.len(), MAX_LOG_RING_LINES);
        assert!(guard.back().unwrap().starts_with("line-59[31m-"));
        assert!(guard.back().unwrap().chars().count() <= MAX_LOG_LINE_CHARS);
        assert!(!guard.back().unwrap().chars().any(|c| c.is_control() && c != '\t'));
    }

    #[test]
    fn s5_external_survives_and_managed_grandchild_reaped_on_drop() {
        let root = resolve_studio_root().unwrap();
        let py = match discover_python(&root) {
            Ok(p) => p,
            Err(_) => return,
        };

        // External TCP server is never touched by our supervisor.
        let external_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ext_port = external_listener.local_addr().unwrap().port();
        assert!(is_loopback_port_open(ext_port, Duration::from_millis(200)));

        // Managed parent spawning a grandchild TCP listener MUST be reaped within < 2s on Drop.
        let free_port = find_available_port(19620, 20).unwrap();
        let code = format!(
            "import subprocess,sys,time; gc=subprocess.Popen([sys.executable,'-c','import socket,time;s=socket.socket();s.bind((\"127.0.0.1\",{free_port}));s.listen(1);time.sleep(30)'],stdin=subprocess.DEVNULL); sys.stdout.write('READY\\n'); sys.stdout.flush(); time.sleep(30)"
        );
        let mut cmd = Command::new(&py);
        cmd.args(["-u", "-c", &code])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_hidden_window(&mut cmd);
        let mut raw_child = spawn_managed_command(cmd).unwrap();
        let pid = raw_child.id();
        #[cfg(windows)]
        let job = {
            use std::os::windows::io::AsRawHandle;
            Some(win_job::KillOnCloseJob::create_and_assign(raw_child.as_raw_handle()).unwrap())
        };
        let mut managed = ManagedChild {
            kind: ManagedServiceKind::TrainWorker,
            stdin: raw_child.stdin.take(),
            child: Some(raw_child),
            pid,
            log_ring: Arc::new(Mutex::new(VecDeque::new())),
            stdout_thread: None,
            stderr_thread: None,
            stopped: false,
            #[cfg(windows)]
            win_job: job,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !is_loopback_port_open(free_port, Duration::from_millis(100)) {
            assert!(Instant::now() < deadline, "grandchild never opened port {free_port}");
            thread::sleep(Duration::from_millis(50));
        }

        let t0 = Instant::now();
        managed.stop_graceful(Duration::from_millis(200));
        drop(managed);
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_secs(2), "stop took {elapsed:?}");

        // Port must be released once grandchild is killed.
        let release_deadline = Instant::now() + Duration::from_secs(2);
        while is_loopback_port_open(free_port, Duration::from_millis(80)) {
            assert!(
                Instant::now() < release_deadline,
                "grandchild orphan kept port {free_port} open!"
            );
            thread::sleep(Duration::from_millis(40));
        }
        assert!(is_loopback_port_open(ext_port, Duration::from_millis(200)));
        drop(external_listener);
    }

    #[test]
    fn p0_p2_short_lived_thread_spawn_survives_exit_and_reaps_promptly() {
        let sh_cmd = if cfg!(windows) {
            "ping -n 30 127.0.0.1 >nul"
        } else {
            "sleep 30"
        };
        let mut child = thread::spawn(move || {
            ManagedChild::spawn_test_shell(ManagedServiceKind::DsimMujoco, sh_cmd)
        })
        .join()
        .expect("short-lived spawner thread panicked");

        // Exiting the caller thread must NOT trigger PR_SET_PDEATHSIG.
        thread::sleep(Duration::from_millis(350));
        assert!(
            child.is_alive(),
            "managed child died after short-lived caller thread exited"
        );

        let t0 = Instant::now();
        child.stop_graceful(Duration::from_millis(100));
        let elapsed = t0.elapsed();
        assert!(!child.is_alive());
        assert!(
            elapsed < Duration::from_secs(3),
            "stop_graceful took {elapsed:?} (process group reap broken?)"
        );
    }

    #[test]
    fn p2_7_discover_python_skips_broken_venv_launcher() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_root = tmp.path();
        let venv_py = venv_python_in(fake_root, ".venv-robotics");
        fs::create_dir_all(venv_py.parent().unwrap()).unwrap();
        fs::write(&venv_py, b"not-a-valid-python-binary").unwrap();
        // If discover_python succeeds via another valid system python, it MUST NOT pick the broken stub.
        if let Ok(found) = discover_python(fake_root) {
            assert_ne!(
                strip_win_prefix(&found),
                strip_win_prefix(&venv_py),
                "discover_python selected unprobed broken venv launcher"
            );
        }
    }

    #[test]
    fn s5_resolve_allowlisted_script_supports_deployed_worker_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(resolve_allowlisted_script(root, ManagedServiceKind::TrainWorker).is_err());

        let wb = root.join("tools").join("g1_workbench");
        fs::create_dir_all(&wb).unwrap();
        let p_wb = wb.join("train_worker.py");
        fs::write(&p_wb, b"# wb\n").unwrap();
        assert_eq!(
            resolve_allowlisted_script(root, ManagedServiceKind::TrainWorker).unwrap(),
            strip_win_prefix(&fs::canonicalize(&p_wb).unwrap())
        );

        let wk = root.join("worker");
        fs::create_dir_all(&wk).unwrap();
        let p_wk = wk.join("train_worker.py");
        fs::write(&p_wk, b"# wk\n").unwrap();
        assert_eq!(
            resolve_allowlisted_script(root, ManagedServiceKind::TrainWorker).unwrap(),
            strip_win_prefix(&fs::canonicalize(&p_wk).unwrap())
        );

        let p_direct = root.join("train_worker.py");
        fs::write(&p_direct, b"# direct\n").unwrap();
        assert_eq!(
            resolve_allowlisted_script(root, ManagedServiceKind::TrainWorker).unwrap(),
            strip_win_prefix(&fs::canonicalize(&p_direct).unwrap())
        );
    }

    #[test]
    fn red_green_v203_sanitized_worker_env_strips_secrets() {
        let input = vec![
            (std::ffi::OsString::from("PATH"), std::ffi::OsString::from("/usr/bin")),
            (std::ffi::OsString::from("CUDA_VISIBLE_DEVICES"), std::ffi::OsString::from("0")),
            (std::ffi::OsString::from("TORCH_HOME"), std::ffi::OsString::from("/cache/torch")),
            (std::ffi::OsString::from("NCCL_DEBUG"), std::ffi::OsString::from("INFO")),
            (std::ffi::OsString::from("DOROBOT_TRAIN_GATEWAY_TOKEN"), std::ffi::OsString::from("secret-gw")),
            (std::ffi::OsString::from("DOROBOT_VLM_API_KEY"), std::ffi::OsString::from("secret-vlm")),
            (std::ffi::OsString::from("DOROBOT_ROBOTICS_LLM_API_KEY"), std::ffi::OsString::from("secret-llm")),
            (std::ffi::OsString::from("DOROBOT_CLOUD_TOKEN"), std::ffi::OsString::from("secret-cloud")),
            (std::ffi::OsString::from("HF_TOKEN"), std::ffi::OsString::from("hf_secret")),
            (std::ffi::OsString::from("HUGGING_FACE_HUB_TOKEN"), std::ffi::OsString::from("hf_hub_secret")),
            (std::ffi::OsString::from("OPENAI_API_KEY"), std::ffi::OsString::from("sk-secret")),
            (std::ffi::OsString::from("ANTHROPIC_API_KEY"), std::ffi::OsString::from("ant-secret")),
            (std::ffi::OsString::from("AWS_SECRET_ACCESS_KEY"), std::ffi::OsString::from("aws-secret")),
        ];
        let filtered = build_sanitized_worker_env(input);
        let keys: Vec<String> = filtered
            .into_iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert!(keys.contains(&"PATH".to_string()));
        assert!(keys.contains(&"CUDA_VISIBLE_DEVICES".to_string()));
        assert!(keys.contains(&"TORCH_HOME".to_string()));
        assert!(keys.contains(&"NCCL_DEBUG".to_string()));
        for forbidden in [
            "DOROBOT_TRAIN_GATEWAY_TOKEN",
            "DOROBOT_VLM_API_KEY",
            "DOROBOT_ROBOTICS_LLM_API_KEY",
            "DOROBOT_CLOUD_TOKEN",
            "HF_TOKEN",
            "HUGGING_FACE_HUB_TOKEN",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert!(!keys.iter().any(|k| k == forbidden), "secret env leaked: {forbidden}");
        }
    }
}

fn is_allowed_worker_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    const EXACT: &[&str] = &[
        "PATH",
        "PATHEXT",
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "HOME",
        "USER",
        "USERNAME",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "COMMONPROGRAMFILES",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "OS",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
        "CONDA_DEFAULT_ENV",
        "PYTHONPATH",
        "PYTHONHOME",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "CUDA_VISIBLE_DEVICES",
        "CUDA_HOME",
        "CUDA_PATH",
        "CUDNN_PATH",
        "TORCH_HOME",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "HF_HOME",
        "HF_ENDPOINT",
        "HF_HUB_OFFLINE",
        "TRANSFORMERS_OFFLINE",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "REQUESTS_CA_BUNDLE",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
    ];
    if EXACT.contains(&upper.as_str()) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "NCCL_",
        "TORCH_",
        "CUDA_",
        "ROCM_",
        "HIP_",
        "OMP_",
        "MKL_",
        "OPENBLAS_",
    ];
    PREFIXES.iter().any(|p| upper.starts_with(p))
}

fn build_sanitized_worker_env(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    vars.into_iter()
        .filter(|(k, _)| k.to_str().is_some_and(is_allowed_worker_env_key))
        .collect()
}
