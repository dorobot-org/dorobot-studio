//! SSH compute-node lifecycle manager (`NodeProvisionManager`) & verified checkpoint pull/import.
//!
//! Uses system OpenSSH (`ssh` / `scp`) with strict `--` argument separation and character allowlists,
//! zero C cryptography dependencies, and never writes SSH passwords or bearer tokens to disk/argv.

use super::{
    compute_nodes::{
        validate_remote_deploy_root, ComputeNodeConfig, DaemonSupervisorKind, NodeAuthKind,
        NodeGpuTelemetry, NodeRuntimeSecret, NodeTransportMode,
    },
    is_valid_sha256_hex,
    train_gateway::{compute_checkpoint_sha256, safe_extract_tar, DAEMON_VERSION},
    training::{TrainingError, TrainingTransportClient},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Exact allowlist of Python worker scripts deployed to remote GPU nodes (§5.3).
pub const WORKER_ALLOWLIST_SCRIPTS: &[&str] = &[
    "train_worker.py",
    "studio_training.py",
    "studio_dataset_pipeline.py",
    "act_baseline.py",
    "studio_models.py",
    "studio_edge_export.py",
    "robot_profiles.py",
    "local_paths.py",
    "dataset.py",
    "data_releases.py",
    "machine_telemetry.py",
    "dorobot_profiles_snapshot.json",
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteNodeProbeReport {
    pub os_name: String,
    pub arch: String,
    pub gpus: Vec<NodeGpuTelemetry>,
    pub cuda_available: bool,
    pub disk_free_gib: Option<f64>,
    pub python_path: Option<String>,
    pub systemd_user_available: bool,
    pub recommended_supervisor: DaemonSupervisorKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshCommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait SshCommandRunner: Send + Sync {
    fn run_ssh(
        &self,
        cfg: &ComputeNodeConfig,
        secret: Option<&NodeRuntimeSecret>,
        remote_command: &str,
    ) -> Result<SshCommandOutput, TrainingError>;

    fn run_ssh_with_stdin(
        &self,
        cfg: &ComputeNodeConfig,
        secret: Option<&NodeRuntimeSecret>,
        remote_command: &str,
        stdin_bytes: &[u8],
    ) -> Result<SshCommandOutput, TrainingError>;

    fn upload_file(
        &self,
        cfg: &ComputeNodeConfig,
        secret: Option<&NodeRuntimeSecret>,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), TrainingError>;
}

/// Strictly validate a node bearer token before writing it to remote `token.env` or HTTP headers.
pub fn validate_node_bearer_token(token: &str) -> Result<&str, TrainingError> {
    if !(32..=256).contains(&token.len()) {
        return Err(TrainingError::InvalidConfig(
            "Node bearer token must be 32..=256 ASCII characters".into(),
        ));
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'='))
    {
        return Err(TrainingError::InvalidConfig(
            "Node bearer token contains disallowed characters".into(),
        ));
    }
    Ok(token)
}

/// Generate a 256-bit CSPRNG bearer token encoded as 64 lowercase hex characters.
pub fn generate_bearer_token_256bit() -> String {
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    format!("{}{}", a.simple(), b.simple())
}

/// Build safe OpenSSH base arguments with strict `--` separator and option-injection defense.
pub fn build_ssh_base_args(cfg: &ComputeNodeConfig) -> Result<Vec<String>, TrainingError> {
    cfg.validate().map_err(TrainingError::InvalidConfig)?;
    let mut args = vec![
        "-p".to_string(),
        cfg.ssh_port.to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
    ];
    match &cfg.auth {
        NodeAuthKind::SshAgent => {
            args.push("-o".to_string());
            args.push("BatchMode=yes".to_string());
        }
        NodeAuthKind::SshKeyFile { key_path } => {
            args.push("-o".to_string());
            args.push("BatchMode=yes".to_string());
            args.push("-i".to_string());
            args.push(key_path.to_string_lossy().into_owned());
        }
    }
    args.push("--".to_string());
    args.push(format!("{}@{}", cfg.ssh_user, cfg.ssh_host));
    Ok(args)
}

const SYSTEMD_USER_ENV_PREFIX: &str = "export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\" DBUS_SESSION_BUS_ADDRESS=\"${DBUS_SESSION_BUS_ADDRESS:-unix:path=/run/user/$(id -u)/bus}\"; ";

/// Expand a remote root path for POSIX shell double-quoted contexts (`~` -> `$HOME`).
pub fn expand_remote_root_for_sh(root: &str) -> String {
    let trimmed = root.trim();
    if trimmed == "~" {
        "$HOME".to_string()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("$HOME/{rest}")
    } else {
        trimmed.to_string()
    }
}

/// Expand a remote root path for systemd unit directives (`~` -> `%h`).
pub fn expand_remote_root_for_systemd(root: &str) -> String {
    let trimmed = root.trim();
    if trimmed == "~" {
        "%h".to_string()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("%h/{rest}")
    } else {
        trimmed.to_string()
    }
}

/// Expand a remote root path for `scp` destination specs (`~/x` -> `x`, relative to `$HOME`).
pub fn expand_remote_root_for_scp(root: &str) -> String {
    let trimmed = root.trim();
    if trimmed == "~" {
        ".".to_string()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        rest.to_string()
    } else {
        trimmed.to_string()
    }
}

fn scp_join(scp_root: &str, rel: &str) -> String {
    if scp_root == "." || scp_root.is_empty() {
        rel.to_string()
    } else {
        format!("{}/{rel}", scp_root.trim_end_matches('/'))
    }
}

fn validate_remote_python_arg(py: &str) -> Result<String, TrainingError> {
    let trimmed = py.trim();
    if trimmed.is_empty() {
        return Err(TrainingError::InvalidConfig(
            "remote_python_override must not be empty".into(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(TrainingError::InvalidConfig(
            "remote_python_override must not start with '-'".into(),
        ));
    }
    if trimmed.contains('\\') || trimmed.split('/').any(|s| s == "..") {
        return Err(TrainingError::InvalidConfig(
            "remote_python_override must not contain '..' or backslashes".into(),
        ));
    }
    if trimmed.contains('~') && trimmed != "~" && !trimmed.starts_with("~/") {
        return Err(TrainingError::InvalidConfig(
            "remote_python_override '~' is only allowed as exact '~' or '~/' prefix".into(),
        ));
    }
    if trimmed.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(
                c,
                ';' | '|' | '&' | '$' | '`' | '\'' | '"' | '(' | ')' | '<' | '>' | '\n' | '\r'
                    | '*' | '?' | '[' | ']' | '{' | '}' | '!' | '#'
            )
    }) {
        return Err(TrainingError::InvalidConfig(
            "remote_python_override contains forbidden shell characters or whitespace".into(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn render_systemd_unit(cfg: &ComputeNodeConfig) -> Result<String, TrainingError> {
    cfg.validate().map_err(TrainingError::InvalidConfig)?;
    let root = expand_remote_root_for_systemd(&cfg.remote_root_dir);
    let bind_host = match cfg.transport_mode {
        NodeTransportMode::SshLoopbackTunnel => "127.0.0.1",
    };
    let py_flag = match cfg.remote_python_override.as_deref().map(str::trim) {
        Some(py) if !py.is_empty() => {
            let safe_py = validate_remote_python_arg(py)?;
            format!(" --python {}", expand_remote_root_for_systemd(&safe_py))
        }
        _ => String::new(),
    };
    Ok(format!(
        "[Unit]\n\
Description=DoRobot Training Gateway Daemon ({node_id})\n\
After=network-online.target\n\n\
[Service]\n\
Type=simple\n\
EnvironmentFile=%h/.config/dorobot-node/token.env\n\
ExecStart={root}/bin/dorobot-train-gateway --node-id {node_id} --host {bind_host} --port {port} --work-dir {root}/work --worker-dir {root}/worker{py_flag}\n\
KillMode=control-group\n\
Restart=on-failure\n\
RestartSec=3\n\n\
[Install]\n\
WantedBy=default.target\n",
        node_id = cfg.node_id,
        root = root,
        bind_host = bind_host,
        port = cfg.remote_daemon_port,
        py_flag = py_flag,
    ))
}

pub fn render_pidfile_script(cfg: &ComputeNodeConfig) -> Result<String, TrainingError> {
    cfg.validate().map_err(TrainingError::InvalidConfig)?;
    let root = expand_remote_root_for_sh(&cfg.remote_root_dir);
    let bind_host = match cfg.transport_mode {
        NodeTransportMode::SshLoopbackTunnel => "127.0.0.1",
    };
    let py_flag = match cfg.remote_python_override.as_deref().map(str::trim) {
        Some(py) if !py.is_empty() => {
            let safe_py = validate_remote_python_arg(py)?;
            format!(" --python \"{}\"", expand_remote_root_for_sh(&safe_py))
        }
        _ => String::new(),
    };
    Ok(format!(
        "#!/usr/bin/env sh\n\
set -eu\n\
. \"$HOME/.config/dorobot-node/token.env\"\n\
export DOROBOT_TRAIN_TOKEN\n\
PID_FILE=\"{root}/daemon.pid\"\n\
mkdir -p \"{root}/work\"\n\
if [ -f \"$PID_FILE\" ]; then\n\
  OLD_PID=\"$(cat \"$PID_FILE\" 2>/dev/null || true)\"\n\
  if [ -n \"$OLD_PID\" ] && kill -0 \"$OLD_PID\" 2>/dev/null; then\n\
    kill \"$OLD_PID\" 2>/dev/null || true\n\
    i=0\n\
    while [ \"$i\" -lt 20 ] && kill -0 \"$OLD_PID\" 2>/dev/null; do\n\
      sleep 0.1\n\
      i=$((i + 1))\n\
    done\n\
    kill -9 \"$OLD_PID\" 2>/dev/null || true\n\
  fi\n\
fi\n\
nohup \"{root}/bin/dorobot-train-gateway\" --node-id \"{node_id}\" --host \"{bind_host}\" --port {port} --work-dir \"{root}/work\" --worker-dir \"{root}/worker\"{py_flag} >\"{root}/daemon.log\" 2>&1 </dev/null &\n\
echo $! > \"$PID_FILE\"\n",
        root = root,
        node_id = cfg.node_id,
        bind_host = bind_host,
        port = cfg.remote_daemon_port,
        py_flag = py_flag,
    ))
}

pub struct SystemOpenSshRunner;

impl SystemOpenSshRunner {
    fn map_ssh_io_error(err: std::io::Error) -> TrainingError {
        if err.kind() == std::io::ErrorKind::NotFound {
            TrainingError::Unreachable("OpenSSH client binary not found in PATH".into())
        } else {
            TrainingError::Transport(format!("SSH process launch failed: {err}"))
        }
    }
}

fn read_capped_stream<R: Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&buf[..n.min(remaining)]);
                }
            }
        }
    }
    out
}

fn finish_child_with_stdin_timeout(
    mut child: Child,
    stdin_bytes: &[u8],
    timeout: std::time::Duration,
) -> Result<SshCommandOutput, TrainingError> {
    const MAX_STREAM_BYTES: usize = 4 * 1024 * 1024;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_thread = stdout_pipe.map(|r| std::thread::spawn(move || read_capped_stream(r, MAX_STREAM_BYTES)));
    let stderr_thread = stderr_pipe.map(|r| std::thread::spawn(move || read_capped_stream(r, MAX_STREAM_BYTES)));

    let write_res = if let Some(mut stdin) = child.stdin.take() {
        let r = stdin.write_all(stdin_bytes);
        drop(stdin);
        r
    } else {
        Ok(())
    };
    if let Err(e) = write_res {
        let _ = child.kill();
        let _ = child.wait();
        if let Some(h) = stdout_thread {
            let _ = h.join();
        }
        if let Some(h) = stderr_thread {
            let _ = h.join();
        }
        return Err(TrainingError::Transport(format!(
            "SSH stdin write failed: {e}"
        )));
    }
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_thread {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_thread {
                        let _ = h.join();
                    }
                    return Err(TrainingError::Timeout(format!(
                        "SSH command timed out after {}s",
                        timeout.as_secs()
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stdout_thread {
                    let _ = h.join();
                }
                if let Some(h) = stderr_thread {
                    let _ = h.join();
                }
                return Err(SystemOpenSshRunner::map_ssh_io_error(e));
            }
        }
    };
    let stdout_bytes = stdout_thread
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_thread
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    Ok(SshCommandOutput {
        exit_code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

fn finish_child_with_stdin(
    child: Child,
    stdin_bytes: &[u8],
) -> Result<SshCommandOutput, TrainingError> {
    finish_child_with_stdin_timeout(child, stdin_bytes, std::time::Duration::from_secs(60))
}

impl SshCommandRunner for SystemOpenSshRunner {
    fn run_ssh(
        &self,
        cfg: &ComputeNodeConfig,
        _secret: Option<&NodeRuntimeSecret>,
        remote_command: &str,
    ) -> Result<SshCommandOutput, TrainingError> {
        let base_args = build_ssh_base_args(cfg)?;
        let mut cmd = Command::new("ssh");
        cmd.args(&base_args)
            .arg(remote_command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = cmd.output().map_err(Self::map_ssh_io_error)?;
        Ok(SshCommandOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn run_ssh_with_stdin(
        &self,
        cfg: &ComputeNodeConfig,
        _secret: Option<&NodeRuntimeSecret>,
        remote_command: &str,
        stdin_bytes: &[u8],
    ) -> Result<SshCommandOutput, TrainingError> {
        let base_args = build_ssh_base_args(cfg)?;
        let mut cmd = Command::new("ssh");
        cmd.args(&base_args)
            .arg(remote_command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = cmd.spawn().map_err(Self::map_ssh_io_error)?;
        finish_child_with_stdin(child, stdin_bytes)
    }

    fn upload_file(
        &self,
        cfg: &ComputeNodeConfig,
        _secret: Option<&NodeRuntimeSecret>,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), TrainingError> {
        cfg.validate().map_err(TrainingError::InvalidConfig)?;
        if !local_path.is_file() {
            return Err(TrainingError::InvalidRequest(format!(
                "Local upload file missing: {}",
                local_path.display()
            )));
        }
        if remote_path.starts_with('-')
            || remote_path.contains("..")
            || remote_path.contains('\\')
        {
            return Err(TrainingError::InvalidRequest(format!(
                "Unsafe remote upload path: {remote_path:?}"
            )));
        }
        let mut cmd = Command::new("scp");
        cmd.arg("-P").arg(cfg.ssh_port.to_string());
        cmd.arg("-o").arg("StrictHostKeyChecking=accept-new");
        match &cfg.auth {
            NodeAuthKind::SshAgent => {
                cmd.arg("-o").arg("BatchMode=yes");
            }
            NodeAuthKind::SshKeyFile { key_path } => {
                cmd.arg("-o").arg("BatchMode=yes");
                cmd.arg("-i").arg(key_path);
            }
        }
        cmd.arg("--")
            .arg(local_path)
            .arg(format!("{}@{}:{remote_path}", cfg.ssh_user, cfg.ssh_host))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = cmd.output().map_err(Self::map_ssh_io_error)?;
        if !output.status.success() {
            let msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if msg.to_ascii_lowercase().contains("permission denied") {
                TrainingError::Unauthorized(msg)
            } else {
                TrainingError::Transport(format!("scp upload failed: {msg}"))
            });
        }
        Ok(())
    }
}

/// Cloneable liveness probe shared between `ClosedLoopService` and its background
/// training worker so requests halt immediately after the SSH tunnel exits.
#[derive(Clone)]
pub(crate) struct TunnelLiveness(Arc<Mutex<Child>>);

impl TunnelLiveness {
    pub(crate) fn is_alive(&self) -> bool {
        self.0
            .lock()
            .ok()
            .is_some_and(|mut c| matches!(c.try_wait(), Ok(None)))
    }
}

pub struct SshTunnelHandle {
    child: Arc<Mutex<Child>>,
    local_port: u16,
}

impl SshTunnelHandle {
    #[cfg(test)]
    pub(crate) fn from_child_for_test(child: Child, local_port: u16) -> Self {
        Self {
            child: Arc::new(Mutex::new(child)),
            local_port,
        }
    }

    pub fn local_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.local_port)
    }

    pub(crate) fn liveness(&self) -> TunnelLiveness {
        TunnelLiveness(Arc::clone(&self.child))
    }

    pub fn is_alive(&mut self) -> bool {
        self.child
            .lock()
            .ok()
            .is_some_and(|mut c| matches!(c.try_wait(), Ok(None)))
    }
}

impl Drop for SshTunnelHandle {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn open_ssh_loopback_tunnel(
    cfg: &ComputeNodeConfig,
    local_port: u16,
) -> Result<SshTunnelHandle, TrainingError> {
    if local_port == 0 {
        return Err(TrainingError::InvalidConfig(
            "local_port must be 1..=65535".into(),
        ));
    }
    let base_args = build_ssh_base_args(cfg)?;
    let mut cmd = Command::new("ssh");
    cmd.arg("-N")
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-L")
        .arg(format!(
            "127.0.0.1:{local_port}:127.0.0.1:{}",
            cfg.remote_daemon_port
        ))
        .args(&base_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let child = cmd
        .spawn()
        .map_err(|e| TrainingError::Unreachable(format!("SSH tunnel spawn failed: {e}")))?;
    Ok(SshTunnelHandle {
        child: Arc::new(Mutex::new(child)),
        local_port,
    })
}

fn sha256_file_hex(path: &Path) -> Result<String, TrainingError> {
    let mut fh = fs::File::open(path)
        .map_err(|e| TrainingError::InvalidRequest(format!("open {} failed: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = fh
            .read(&mut buf)
            .map_err(|e| TrainingError::InvalidRequest(format!("read {} failed: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub fn parse_nvidia_smi_csv(raw: &str) -> Vec<NodeGpuTelemetry> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        if parts.len() < 5 {
            continue;
        }
        let Ok(gpu_index) = parts[0].parse::<u32>() else {
            continue;
        };
        let gpu_name = parts[1].to_string();
        let vram_used_mib = parts[2].parse::<u64>().unwrap_or(0);
        let vram_total_mib = parts[3].parse::<u64>().unwrap_or(0);
        let gpu_util_pct = parts[4].parse::<u64>().unwrap_or(0).min(100) as u8;
        let temp_celsius = parts
            .get(5)
            .and_then(|s| s.parse::<u64>().ok())
            .map(|t| t.min(125) as u8);
        out.push(NodeGpuTelemetry {
            gpu_index,
            gpu_name,
            vram_used_mib,
            vram_total_mib,
            gpu_util_pct,
            temp_celsius,
        });
    }
    out
}

pub struct NodeProvisionManager<R: SshCommandRunner> {
    runner: R,
}

impl<R: SshCommandRunner> NodeProvisionManager<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }

    pub fn probe_remote_node(
        &self,
        cfg: &ComputeNodeConfig,
        secret: Option<&NodeRuntimeSecret>,
    ) -> Result<RemoteNodeProbeReport, TrainingError> {
        cfg.validate().map_err(TrainingError::InvalidConfig)?;
        let script = format!(
            "{SYSTEMD_USER_ENV_PREFIX}\
            echo \"OS=$(uname -s)\"; echo \"ARCH=$(uname -m)\"; \
            echo \"SYSCTL=$(systemctl --user show-environment >/dev/null 2>&1 && echo yes || echo no)\"; \
            PY_BIN=\"\"; if [ -n \"${{DOROBOT_PYTHON:-}}\" ] && [ -x \"$DOROBOT_PYTHON\" ]; then PY_BIN=\"$DOROBOT_PYTHON\"; \
            elif [ -x \"$HOME/.venv-robotics/bin/python\" ]; then PY_BIN=\"$HOME/.venv-robotics/bin/python\"; \
            else PY_BIN=\"$(command -v python3 || true)\"; fi; echo \"PY=$PY_BIN\"; \
            echo \"DISK_KB=$(df -Pk ~ | awk 'NR==2{{print $4}}')\"; \
            if command -v nvidia-smi >/dev/null 2>&1; then \
            nvidia-smi --query-gpu=index,name,memory.used,memory.total,utilization.gpu,temperature.gpu --format=csv,noheader,nounits | sed 's/^/GPU=/'; \
            fi"
        );
        let out = self.runner.run_ssh(cfg, secret, &script)?;
        if out.exit_code != 0 {
            let err_low = out.stderr.to_ascii_lowercase();
            return Err(if err_low.contains("permission denied") {
                TrainingError::Unauthorized(out.stderr.trim().to_string())
            } else {
                TrainingError::Unreachable(format!("SSH probe failed ({}): {}", out.exit_code, out.stderr.trim()))
            });
        }
        let mut rep = RemoteNodeProbeReport::default();
        let mut gpu_csv = Vec::new();
        for line in out.stdout.lines() {
            let t = line.trim();
            if let Some(v) = t.strip_prefix("OS=") {
                rep.os_name = v.to_string();
            } else if let Some(v) = t.strip_prefix("ARCH=") {
                rep.arch = v.to_string();
            } else if let Some(v) = t.strip_prefix("SYSCTL=") {
                rep.systemd_user_available = v == "yes";
            } else if let Some(v) = t.strip_prefix("PY=") {
                if !v.is_empty() {
                    rep.python_path = Some(v.to_string());
                }
            } else if let Some(v) = t.strip_prefix("DISK_KB=") {
                if let Ok(kb) = v.trim().parse::<u64>() {
                    rep.disk_free_gib = Some(kb as f64 / (1024.0 * 1024.0));
                }
            } else if let Some(v) = t.strip_prefix("GPU=") {
                gpu_csv.push(v);
            }
        }
        rep.gpus = parse_nvidia_smi_csv(&gpu_csv.join("\n"));
        rep.cuda_available = !rep.gpus.is_empty();
        rep.recommended_supervisor = if rep.systemd_user_available {
            DaemonSupervisorKind::SystemdUser
        } else {
            DaemonSupervisorKind::ManagedPidFile
        };
        Ok(rep)
    }

    pub fn provision_daemon(
        &self,
        cfg: &ComputeNodeConfig,
        secret: Option<&NodeRuntimeSecret>,
        local_binary: &Path,
        workbench_dir: &Path,
    ) -> Result<String, TrainingError> {
        cfg.validate().map_err(TrainingError::InvalidConfig)?;
        validate_remote_deploy_root(&cfg.remote_root_dir).map_err(TrainingError::InvalidConfig)?;
        let token = match secret.and_then(|s| s.bearer_token.as_deref()) {
            Some(raw) if !raw.is_empty() => validate_node_bearer_token(raw)?.to_string(),
            _ => generate_bearer_token_256bit(),
        };
        let sh_root = expand_remote_root_for_sh(&cfg.remote_root_dir);
        let scp_root = expand_remote_root_for_scp(&cfg.remote_root_dir);
        let bin_sha = sha256_file_hex(local_binary)?;
        let stage_rel = format!("bin/dorobot-train-gateway.tmp.{}", Uuid::new_v4().simple());
        let mut manifest_lines = vec![format!("{bin_sha}  bin/dorobot-train-gateway")];
        let mut uploads: Vec<(PathBuf, String)> = vec![(
            local_binary.to_path_buf(),
            scp_join(&scp_root, &stage_rel),
        )];
        for name in WORKER_ALLOWLIST_SCRIPTS {
            let p = workbench_dir.join(name);
            if p.is_file() {
                let sha = sha256_file_hex(&p)?;
                let rel = format!("worker/{name}");
                manifest_lines.push(format!("{sha}  {rel}"));
                uploads.push((p, scp_join(&scp_root, &rel)));
            }
        }
        let mkdir_cmd = format!(
            "set -eu; ROOT=\"{sh_root}\"; \
            if [ -z \"$ROOT\" ] || [ \"$ROOT\" = \"/\" ] || [ \"$ROOT\" = \"$HOME\" ]; then echo \"refusing unsafe deploy root\" >&2; exit 2; fi; \
            if [ -L \"$ROOT\" ] || [ -L \"$ROOT/bin\" ] || [ -L \"$ROOT/worker\" ] || [ -L \"$ROOT/work\" ]; then echo \"refusing symlink deploy path\" >&2; exit 2; fi; \
            if [ -e \"$ROOT\" ]; then \
              REAL_ROOT=\"$(readlink -f \"$ROOT\" 2>/dev/null || echo \"$ROOT\")\"; \
              case \"$REAL_ROOT\" in /|\"$HOME\"|/tmp|/opt|/usr|/var|/etc|/home|/root) echo \"refusing system canonical deploy root: $REAL_ROOT\" >&2; exit 2;; esac; \
              if [ -d \"$ROOT\" ] && [ -n \"$(ls -A \"$ROOT\" 2>/dev/null)\" ]; then \
                if [ -f \"$ROOT/.dorobot-train-node\" ]; then \
                  grep -Fqx 'managed_by=dorobot-studio' \"$ROOT/.dorobot-train-node\" && grep -Fqx 'node_id={node_id}' \"$ROOT/.dorobot-train-node\" || {{ echo \"refusing deploy: ownership marker belongs to another node\" >&2; exit 4; }}; \
                elif [ ! -f \"$ROOT/bin/dorobot-train-gateway\" ]; then \
                  echo \"refusing deploy: target directory is non-empty and unmanaged\" >&2; exit 5; \
                fi; \
              fi; \
            fi; \
            mkdir -p \"$ROOT/bin\" \"$ROOT/worker\" \"$ROOT/work\" \"$HOME/.config/dorobot-node\" && chmod 700 \"$HOME/.config/dorobot-node\" && \
            printf 'managed_by=dorobot-studio\\nnode_id=%s\\nversion=%s\\n' '{node_id}' '{ver}' > \"$ROOT/.dorobot-train-node\"",
            node_id = cfg.node_id,
            ver = DAEMON_VERSION
        );
        let mk_out = self.runner.run_ssh(cfg, secret, &mkdir_cmd)?;
        if mk_out.exit_code != 0 {
            return Err(TrainingError::Internal(format!(
                "remote mkdir failed: {}",
                mk_out.stderr.trim()
            )));
        }
        for (local, remote) in &uploads {
            self.runner.upload_file(cfg, secret, local, remote)?;
        }
        let sums = manifest_lines.join("\n");
        let verify_cmd = format!(
            "cd \"{sh_root}\" && printf '%s  %s\\n' '{bin_sha}' '{stage_rel}' | sha256sum -c - && chmod 755 '{stage_rel}' && mv -f '{stage_rel}' bin/dorobot-train-gateway && printf '%s\\n' '{sums}' | sha256sum -c -"
        );
        let v_out = self.runner.run_ssh(cfg, secret, &verify_cmd)?;
        if v_out.exit_code != 0 {
            return Err(TrainingError::ReleaseInvalid {
                code: "E_DIGEST_MISMATCH",
                detail: format!("Remote daemon SHA-256 verification failed: {}", v_out.stderr.trim()),
            });
        }
        let tok_cmd =
            "umask 077 && cat > \"$HOME/.config/dorobot-node/token.env\" && chmod 600 \"$HOME/.config/dorobot-node/token.env\"";
        let tok_stdin = format!("DOROBOT_TRAIN_TOKEN={token}\n");
        let t_out = self
            .runner
            .run_ssh_with_stdin(cfg, secret, tok_cmd, tok_stdin.as_bytes())?;
        if t_out.exit_code != 0 {
            return Err(TrainingError::Internal("Failed to write protected token.env".into()));
        }
        let start_cmd = match cfg.supervisor {
            DaemonSupervisorKind::SystemdUser => {
                let unit = render_systemd_unit(cfg)?;
                let escaped = unit.replace('\'', "'\\''");
                format!(
                    "{SYSTEMD_USER_ENV_PREFIX}mkdir -p \"$HOME/.config/systemd/user\" && printf '%s' '{escaped}' > \"$HOME/.config/systemd/user/dorobot-train-gateway.service\" && systemctl --user daemon-reload && systemctl --user enable dorobot-train-gateway.service && systemctl --user restart dorobot-train-gateway.service"
                )
            }
            DaemonSupervisorKind::ManagedPidFile => {
                let script = render_pidfile_script(cfg)?;
                let escaped = script.replace('\'', "'\\''");
                format!(
                    "printf '%s' '{escaped}' > \"{sh_root}/run_daemon.sh\" && chmod +x \"{sh_root}/run_daemon.sh\" && \"{sh_root}/run_daemon.sh\""
                )
            }
        };
        let s_out = self.runner.run_ssh(cfg, secret, &start_cmd)?;
        if s_out.exit_code != 0 {
            return Err(TrainingError::Internal(format!(
                "Daemon start failed ({}): {}",
                s_out.exit_code,
                s_out.stderr.trim()
            )));
        }
        Ok(format!(
            "Provisioned daemon v{DAEMON_VERSION} on {} ({:?})",
            cfg.node_id, cfg.supervisor
        ))
    }

    pub fn decommission_node(
        &self,
        cfg: &ComputeNodeConfig,
        secret: Option<&NodeRuntimeSecret>,
        active_job_id: Option<&str>,
        cancel_confirmed: bool,
        purge_work_history: bool,
    ) -> Result<(), TrainingError> {
        cfg.validate().map_err(TrainingError::InvalidConfig)?;
        validate_remote_deploy_root(&cfg.remote_root_dir).map_err(TrainingError::InvalidConfig)?;
        if let Some(jid) = active_job_id {
            if !cancel_confirmed {
                return Err(TrainingError::Busy(format!(
                    "Node {} has active job {jid}; confirm cancellation before removal",
                    cfg.node_id
                )));
            }
        }
        let sh_root = expand_remote_root_for_sh(&cfg.remote_root_dir);
        let stop_part = match cfg.supervisor {
            DaemonSupervisorKind::SystemdUser => {
                format!("{SYSTEMD_USER_ENV_PREFIX}systemctl --user disable --now dorobot-train-gateway.service || true; rm -f \"$HOME/.config/systemd/user/dorobot-train-gateway.service\"; systemctl --user daemon-reload || true")
            }
            DaemonSupervisorKind::ManagedPidFile => {
                "if [ -f \"$ROOT/daemon.pid\" ]; then kill \"$(cat \"$ROOT/daemon.pid\")\" || true; rm -f \"$ROOT/daemon.pid\"; fi; rm -f \"$ROOT/run_daemon.sh\"".to_string()
            }
        };
        let purge_part = if purge_work_history {
            "; rm -rf \"$ROOT/work\""
        } else {
            ""
        };
        let cmd = format!(
            "set -eu; ROOT=\"{sh_root}\"; \
            if [ -z \"$ROOT\" ] || [ \"$ROOT\" = \"/\" ] || [ \"$ROOT\" = \"$HOME\" ]; then echo \"refusing unsafe decommission root\" >&2; exit 2; fi; \
            if [ -L \"$ROOT\" ] || [ -L \"$ROOT/bin\" ] || [ -L \"$ROOT/worker\" ] || [ -L \"$ROOT/work\" ]; then echo \"refusing decommission on symlink path\" >&2; exit 2; fi; \
            REAL_ROOT=\"$(readlink -f \"$ROOT\" 2>/dev/null || echo \"$ROOT\")\"; \
            case \"$REAL_ROOT\" in /|\"$HOME\"|/tmp|/opt|/usr|/var|/etc|/home|/root) echo \"refusing system canonical decommission root: $REAL_ROOT\" >&2; exit 2;; esac; \
            if [ -f \"$ROOT/.dorobot-train-node\" ]; then \
              grep -Fqx 'managed_by=dorobot-studio' \"$ROOT/.dorobot-train-node\" && grep -Fqx 'node_id={node_id}' \"$ROOT/.dorobot-train-node\" || {{ echo \"refusing decommission: ownership marker mismatch for {node_id}\" >&2; exit 4; }}; \
            elif [ ! -f \"$ROOT/bin/dorobot-train-gateway\" ]; then \
              echo \"refusing decommission: dorobot deployment marker missing under $ROOT\" >&2; exit 3; \
            fi; \
            {stop_part}; rm -f \"$HOME/.config/dorobot-node/token.env\"; rm -rf \"$ROOT/bin\" \"$ROOT/worker\"{purge_part}; rm -f \"$ROOT/.dorobot-train-node\"",
            node_id = cfg.node_id
        );
        let out = self.runner.run_ssh(cfg, secret, &cmd)?;
        if out.exit_code != 0 {
            return Err(TrainingError::Internal(format!(
                "Decommission failed ({}): {}",
                out.exit_code,
                out.stderr.trim()
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCheckpointImport {
    pub model_dir: PathBuf,
    pub checkpoint_sha256: String,
    pub dataset_release_sha256: String,
    pub completed_steps: u64,
    pub final_loss_str: Option<String>,
}

/// Download checkpoint tar, extract safely into staging, re-hash locally with
/// `compute_checkpoint_sha256`, verify `act-contract.json`, and atomically finalize.
/// Any failure deletes staging and returns `422 E_DIGEST_MISMATCH` Fail-Closed.
pub fn download_and_verify_checkpoint(
    client: &mut dyn TrainingTransportClient,
    job_id: &str,
    expected_ckpt_sha: &str,
    expected_release_sha: &str,
    models_root: &Path,
    model_id: &str,
) -> Result<VerifiedCheckpointImport, TrainingError> {
    if !is_valid_sha256_hex(expected_ckpt_sha) || !is_valid_sha256_hex(expected_release_sha) {
        return Err(TrainingError::InvalidRequest(
            "expected checkpoint/release SHA-256 must be 64 lowercase hex chars".into(),
        ));
    }
    let clean_model_id: String = model_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if clean_model_id.is_empty() || clean_model_id == "." || clean_model_id == ".." {
        return Err(TrainingError::InvalidRequest("Invalid model_id".into()));
    }
    let (tar_bytes, header_sha) = client.download_checkpoint_tar(job_id)?;
    if header_sha != expected_ckpt_sha {
        return Err(TrainingError::ReleaseInvalid {
            code: "E_DIGEST_MISMATCH",
            detail: format!(
                "X-Checkpoint-Sha256 mismatch: header={header_sha} expected={expected_ckpt_sha}"
            ),
        });
    }
    fs::create_dir_all(models_root)
        .map_err(|e| TrainingError::Internal(format!("create models_root failed: {e}")))?;
    let staging = models_root.join(format!(".{clean_model_id}.{}.staging", Uuid::new_v4().simple()));
    fs::create_dir_all(&staging)
        .map_err(|e| TrainingError::Internal(format!("create staging dir failed: {e}")))?;

    let mut finalized = false;
    let res = (|| -> Result<VerifiedCheckpointImport, TrainingError> {
        safe_extract_tar(&tar_bytes, &staging, 512 * 1024 * 1024).map_err(|e| {
            TrainingError::ReleaseInvalid {
                code: "E_DIGEST_MISMATCH",
                detail: format!("Unsafe checkpoint tar: {e}"),
            }
        })?;
        let local_sha = compute_checkpoint_sha256(&staging).map_err(|e| {
            TrainingError::ReleaseInvalid {
                code: "E_DIGEST_MISMATCH",
                detail: format!("Local checkpoint hash check failed: {e}"),
            }
        })?;
        if local_sha != expected_ckpt_sha {
            return Err(TrainingError::ReleaseInvalid {
                code: "E_DIGEST_MISMATCH",
                detail: format!("Local checkpoint SHA mismatch: got={local_sha} expected={expected_ckpt_sha}"),
            });
        }
        let contract_raw = fs::read(staging.join("act-contract.json")).map_err(|e| {
            TrainingError::ReleaseInvalid {
                code: "E_DIGEST_MISMATCH",
                detail: format!("Missing act-contract.json: {e}"),
            }
        })?;
        let contract: serde_json::Value = serde_json::from_slice(&contract_raw).map_err(|e| {
            TrainingError::ReleaseInvalid {
                code: "E_DIGEST_MISMATCH",
                detail: format!("Invalid act-contract.json: {e}"),
            }
        })?;
        if contract.get("dataset_release_sha256").and_then(|v| v.as_str())
            != Some(expected_release_sha)
        {
            return Err(TrainingError::ReleaseInvalid {
                code: "E_DIGEST_MISMATCH",
                detail: "act-contract.json dataset_release_sha256 mismatch".into(),
            });
        }
        let completed_steps = contract
            .get("completed_steps")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let final_loss_str = contract
            .get("final_loss")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
            .map(|v| format!("{v:.6}"));

        let target = models_root.join(&clean_model_id);
        if target.exists() {
            return Err(TrainingError::Busy(format!(
                "Model directory already exists: {}",
                target.display()
            )));
        }
        fs::rename(&staging, &target)
            .map_err(|e| TrainingError::Internal(format!("finalize model dir failed: {e}")))?;
        finalized = true;
        Ok(VerifiedCheckpointImport {
            model_dir: target,
            checkpoint_sha256: local_sha,
            dataset_release_sha256: expected_release_sha.to_string(),
            completed_steps,
            final_loss_str,
        })
    })();
    if !finalized {
        let _ = fs::remove_dir_all(&staging);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct MockRunner {
        commands: Arc<Mutex<Vec<String>>>,
        stdin_payloads: Arc<Mutex<Vec<Vec<u8>>>>,
        uploads: Arc<Mutex<Vec<String>>>,
        probe_stdout: String,
    }

    impl SshCommandRunner for MockRunner {
        fn run_ssh(
            &self,
            _cfg: &ComputeNodeConfig,
            _secret: Option<&NodeRuntimeSecret>,
            remote_command: &str,
        ) -> Result<SshCommandOutput, TrainingError> {
            self.commands.lock().unwrap().push(remote_command.to_string());
            Ok(SshCommandOutput {
                exit_code: 0,
                stdout: self.probe_stdout.clone(),
                stderr: String::new(),
            })
        }

        fn run_ssh_with_stdin(
            &self,
            _cfg: &ComputeNodeConfig,
            _secret: Option<&NodeRuntimeSecret>,
            remote_command: &str,
            stdin_bytes: &[u8],
        ) -> Result<SshCommandOutput, TrainingError> {
            self.commands.lock().unwrap().push(remote_command.to_string());
            self.stdin_payloads.lock().unwrap().push(stdin_bytes.to_vec());
            Ok(SshCommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }

        fn upload_file(
            &self,
            _cfg: &ComputeNodeConfig,
            _secret: Option<&NodeRuntimeSecret>,
            _local_path: &Path,
            remote_path: &str,
        ) -> Result<(), TrainingError> {
            self.uploads.lock().unwrap().push(remote_path.to_string());
            Ok(())
        }
    }

    fn node(supervisor: DaemonSupervisorKind) -> ComputeNodeConfig {
        ComputeNodeConfig {
            node_id: "lab-5090".into(),
            display_name: "Lab 5090".into(),
            ssh_user: "trainer".into(),
            ssh_host: "192.168.1.50".into(),
            ssh_port: 22022,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor,
            daemon_version: DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: "2026-12-23T00:00:00Z".into(),
        }
    }

    #[test]
    fn p1_1_ssh_probe_provision_and_decommission_dual_supervisor() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_bin = tmp.path().join("dorobot-train-gateway");
        fs::write(&fake_bin, b"fake-elf").unwrap();
        let wb = tmp.path().join("wb");
        fs::create_dir_all(&wb).unwrap();
        fs::write(wb.join("train_worker.py"), b"# worker\n").unwrap();

        let runner = MockRunner {
            probe_stdout: "OS=Linux\nARCH=x86_64\nSYSCTL=yes\nPY=/usr/bin/python3\nDISK_KB=104857600\nGPU=0, NVIDIA GeForce RTX 5090, 1200, 32768, 3, 41\n".into(),
            ..Default::default()
        };
        let mgr = NodeProvisionManager::new(runner.clone());
        let cfg = node(DaemonSupervisorKind::SystemdUser);
        let probe = mgr.probe_remote_node(&cfg, None).unwrap();
        assert!(probe.cuda_available);
        assert_eq!(probe.gpus[0].gpu_name, "NVIDIA GeForce RTX 5090");
        assert_eq!(probe.recommended_supervisor, DaemonSupervisorKind::SystemdUser);

        // Provision systemd mode
        let msg = mgr.provision_daemon(&cfg, None, &fake_bin, &wb).unwrap();
        assert!(msg.contains("SystemdUser"));
        let cmds = runner.commands.lock().unwrap().join("\n");
        assert!(cmds.contains("sha256sum -c"));
        assert!(cmds.contains(".dorobot-train-node"));
        assert!(cmds.contains("managed_by=dorobot-studio"));
        assert!(cmds.contains("chmod 600"));
        assert!(cmds.contains("systemctl --user enable dorobot-train-gateway.service && systemctl --user restart dorobot-train-gateway.service"));

        // Provision container ManagedPidFile mode
        let runner_c = MockRunner::default();
        let mgr_c = NodeProvisionManager::new(runner_c.clone());
        let cfg_c = node(DaemonSupervisorKind::ManagedPidFile);
        mgr_c.provision_daemon(&cfg_c, None, &fake_bin, &wb).unwrap();
        let cmds_c = runner_c.commands.lock().unwrap().join("\n");
        assert!(cmds_c.contains("run_daemon.sh"));
        assert!(cmds_c.contains("daemon.pid"));

        // Decommission refuses when active job unconfirmed
        let err = mgr.decommission_node(&cfg, None, Some("job-1"), false, false).unwrap_err();
        assert_eq!(err.contract().0, 409);

        // Decommission succeeds when confirmed and preserves work/ by default
        mgr.decommission_node(&cfg, None, Some("job-1"), true, false).unwrap();
        let last_cmd = runner.commands.lock().unwrap().last().cloned().unwrap();
        assert!(!last_cmd.contains("rm -rf \"$ROOT/work\""));
        assert!(last_cmd.contains(".dorobot-train-node"));
        assert!(last_cmd.contains("managed_by=dorobot-studio"));
        assert!(last_cmd.contains("bin/dorobot-train-gateway"));
        assert!(last_cmd.contains("[ -L \"$ROOT\" ]"));
        assert!(last_cmd.contains("rm -f \"$HOME/.config/dorobot-node/token.env\""));

        // Explicit purge removes work dir
        mgr.decommission_node(&cfg, None, None, false, true).unwrap();
        let purge_cmd = runner.commands.lock().unwrap().last().cloned().unwrap();
        assert!(purge_cmd.contains("rm -rf \"$ROOT/work\""));
    }

    struct TamperedCkptClient {
        tar_bytes: Vec<u8>,
        header_sha: String,
    }

    impl TrainingTransportClient for TamperedCkptClient {
        fn submit(&mut self, _req: &super::super::training::TrainingJobRequest) -> Result<String, TrainingError> {
            unreachable!()
        }
        fn poll_status(&mut self, _job_id: &str) -> Result<super::super::training::TrainingJobPhase, TrainingError> {
            unreachable!()
        }
        fn cancel(&mut self, _job_id: &str) -> Result<(), TrainingError> {
            unreachable!()
        }
        fn download_checkpoint_tar(&mut self, _job_id: &str) -> Result<(Vec<u8>, String), TrainingError> {
            Ok((self.tar_bytes.clone(), self.header_sha.clone()))
        }
    }

    #[test]
    fn p1_1_checkpoint_import_verifies_digest_and_cleans_staging_on_tamper() {
        let tmp = tempfile::tempdir().unwrap();
        let ckpt = tmp.path().join("ckpt");
        fs::create_dir_all(&ckpt).unwrap();
        let rel_sha = "b".repeat(64);
        fs::write(ckpt.join("model.safetensors"), b"weights").unwrap();
        fs::write(ckpt.join("config.json"), b"{\"type\":\"act\"}").unwrap();
        fs::write(
            ckpt.join("act-contract.json"),
            serde_json::to_vec(&serde_json::json!({
                "dataset_release_sha256": rel_sha,
                "completed_steps": 12,
                "final_loss": 0.042
            }))
            .unwrap(),
        )
        .unwrap();
        let valid_sha = compute_checkpoint_sha256(&ckpt).unwrap();

        let mut tar_buf = Vec::new();
        {
            let mut b = tar::Builder::new(&mut tar_buf);
            for name in ["model.safetensors", "config.json", "act-contract.json"] {
                b.append_path_with_name(ckpt.join(name), name).unwrap();
            }
            b.finish().unwrap();
        }

        // Valid import succeeds
        let models_root = tmp.path().join("models");
        let mut ok_client = TamperedCkptClient {
            tar_bytes: tar_buf.clone(),
            header_sha: valid_sha.clone(),
        };
        let imported = download_and_verify_checkpoint(
            &mut ok_client,
            "j-1",
            &valid_sha,
            &rel_sha,
            &models_root,
            "act-model-v1",
        )
        .unwrap();
        assert_eq!(imported.checkpoint_sha256, valid_sha);
        assert_eq!(imported.completed_steps, 12);
        assert!(imported.model_dir.join("model.safetensors").is_file());

        // Tampered bytes (header lies matching expected) -> 422 E_DIGEST_MISMATCH & staging cleaned
        let mut bad_tar_buf = Vec::new();
        fs::write(ckpt.join("model.safetensors"), b"TAMPERED").unwrap();
        {
            let mut b = tar::Builder::new(&mut bad_tar_buf);
            for name in ["model.safetensors", "config.json", "act-contract.json"] {
                b.append_path_with_name(ckpt.join(name), name).unwrap();
            }
            b.finish().unwrap();
        }
        let mut bad_client = TamperedCkptClient {
            tar_bytes: bad_tar_buf,
            header_sha: valid_sha.clone(),
        };
        let err = download_and_verify_checkpoint(
            &mut bad_client,
            "j-2",
            &valid_sha,
            &rel_sha,
            &models_root,
            "act-model-bad",
        )
        .unwrap_err();
        assert_eq!(err.contract(), (422, "E_DIGEST_MISMATCH", false));
        assert!(!models_root.join("act-model-bad").exists());
        let leftovers: Vec<_> = fs::read_dir(&models_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".staging"))
            .collect();
        assert!(leftovers.is_empty(), "staging dir leaked: {leftovers:?}");
    }

    #[test]
    fn s5_tilde_expansion_systemd_worker_dir_python_and_env_prefix() {
        assert_eq!(expand_remote_root_for_sh("~"), "$HOME");
        assert_eq!(
            expand_remote_root_for_sh("~/.local/share/dorobot-node"),
            "$HOME/.local/share/dorobot-node"
        );
        assert_eq!(expand_remote_root_for_sh("/opt/dorobot"), "/opt/dorobot");

        assert_eq!(expand_remote_root_for_systemd("~"), "%h");
        assert_eq!(
            expand_remote_root_for_systemd("~/.local/share/dorobot-node"),
            "%h/.local/share/dorobot-node"
        );
        assert_eq!(expand_remote_root_for_systemd("/opt/dorobot"), "/opt/dorobot");

        assert_eq!(expand_remote_root_for_scp("~"), ".");
        assert_eq!(
            expand_remote_root_for_scp("~/.local/share/dorobot-node"),
            ".local/share/dorobot-node"
        );
        assert_eq!(expand_remote_root_for_scp("/opt/dorobot"), "/opt/dorobot");

        let mut cfg = node(DaemonSupervisorKind::SystemdUser);
        cfg.remote_python_override = Some("~/.venv-robotics/bin/python".into());
        let unit = render_systemd_unit(&cfg).unwrap();
        assert!(unit.contains("ExecStart=%h/.local/share/dorobot-node/bin/dorobot-train-gateway"), "{unit}");
        assert!(unit.contains("--worker-dir %h/.local/share/dorobot-node/worker"), "{unit}");
        assert!(unit.contains("--python %h/.venv-robotics/bin/python"), "{unit}");
        assert!(!unit.contains("~/"), "systemd unit must never contain raw ~/: {unit}");

        let pid_sh = render_pidfile_script(&cfg).unwrap();
        assert!(pid_sh.contains("$HOME/.local/share/dorobot-node/bin/dorobot-train-gateway"), "{pid_sh}");
        assert!(pid_sh.contains("--worker-dir \"$HOME/.local/share/dorobot-node/worker\""), "{pid_sh}");
        assert!(pid_sh.contains("--python \"$HOME/.venv-robotics/bin/python\""), "{pid_sh}");

        for bad in ["py with space", "py;rm", "-flag", "a/../b", "~user/py"] {
            let mut bad_cfg = cfg.clone();
            bad_cfg.remote_python_override = Some(bad.into());
            assert!(render_systemd_unit(&bad_cfg).is_err(), "expected reject for {bad:?}");
            assert!(render_pidfile_script(&bad_cfg).is_err(), "expected reject for {bad:?}");
        }

        let tmp = tempfile::tempdir().unwrap();
        let fake_bin = tmp.path().join("dorobot-train-gateway");
        fs::write(&fake_bin, b"elf").unwrap();
        let wb = tmp.path().join("wb");
        fs::create_dir_all(&wb).unwrap();
        fs::write(wb.join("train_worker.py"), b"# w\n").unwrap();
        fs::write(wb.join("machine_telemetry.py"), b"# t\n").unwrap();
        assert!(WORKER_ALLOWLIST_SCRIPTS.contains(&"machine_telemetry.py"));

        let runner = MockRunner::default();
        let mgr = NodeProvisionManager::new(runner.clone());
        mgr.probe_remote_node(&cfg, None).unwrap();
        mgr.provision_daemon(&cfg, None, &fake_bin, &wb).unwrap();
        mgr.decommission_node(&cfg, None, None, true, false).unwrap();

        let cmds = runner.commands.lock().unwrap().clone();
        assert!(cmds[0].contains("XDG_RUNTIME_DIR") && cmds[0].contains("DBUS_SESSION_BUS_ADDRESS"));
        assert!(cmds[0].contains("DOROBOT_PYTHON") && cmds[0].contains(".venv-robotics/bin/python"));
        let verify_cmd = cmds.iter().find(|c| c.contains("sha256sum -c")).unwrap();
        assert!(verify_cmd.contains("cd \"$HOME/.local/share/dorobot-node\""), "{verify_cmd}");
        assert!(verify_cmd.contains("chmod 755 'bin/dorobot-train-gateway.tmp."), "{verify_cmd}");
        assert!(verify_cmd.contains("mv -f 'bin/dorobot-train-gateway.tmp."), "{verify_cmd}");
        assert!(verify_cmd.contains("  bin/dorobot-train-gateway"), "{verify_cmd}");
        assert!(verify_cmd.contains("  worker/train_worker.py"), "{verify_cmd}");
        let start_cmd = cmds.iter().find(|c| c.contains("systemctl --user restart")).unwrap();
        assert!(start_cmd.contains("systemctl --user enable dorobot-train-gateway.service && systemctl --user restart dorobot-train-gateway.service"), "{start_cmd}");
        assert!(start_cmd.contains("XDG_RUNTIME_DIR") && start_cmd.contains("DBUS_SESSION_BUS_ADDRESS"));
        let decom_cmd = cmds.last().unwrap();
        assert!(decom_cmd.contains("ROOT=\"$HOME/.local/share/dorobot-node\""), "{decom_cmd}");
        assert!(decom_cmd.contains(".dorobot-train-node"), "{decom_cmd}");
        assert!(decom_cmd.contains("bin/dorobot-train-gateway"), "{decom_cmd}");
        assert!(decom_cmd.contains("XDG_RUNTIME_DIR") && decom_cmd.contains("DBUS_SESSION_BUS_ADDRESS"));

        let uploads = runner.uploads.lock().unwrap().clone();
        assert!(uploads.iter().any(|u| u.starts_with(".local/share/dorobot-node/bin/dorobot-train-gateway.tmp.")), "{uploads:?}");
        assert!(!uploads.contains(&".local/share/dorobot-node/bin/dorobot-train-gateway".to_string()), "must never scp directly over live binary: {uploads:?}");
        assert!(uploads.contains(&".local/share/dorobot-node/worker/train_worker.py".to_string()), "{uploads:?}");
        assert!(uploads.contains(&".local/share/dorobot-node/worker/machine_telemetry.py".to_string()), "{uploads:?}");
        assert!(uploads.iter().all(|u| !u.contains("~/")), "{uploads:?}");
        assert!(pid_sh.contains("OLD_PID="), "pidfile script must gracefully stop old pid: {pid_sh}");
    }

    #[test]
    fn red_green_issue145_token_env_written_via_stdin_and_charset_validated() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_bin = tmp.path().join("dorobot-train-gateway");
        fs::write(&fake_bin, b"elf").unwrap();
        let wb = tmp.path().join("wb");
        fs::create_dir_all(&wb).unwrap();
        fs::write(wb.join("train_worker.py"), b"# w\n").unwrap();

        let cfg = node(DaemonSupervisorKind::SystemdUser);
        let good_tok = "Abcdef0123456789-_~+/=0123456789abcdef";
        let secret = NodeRuntimeSecret {
            bearer_token: Some(good_tok.into()),
        };
        let runner = MockRunner::default();
        let mgr = NodeProvisionManager::new(runner.clone());
        mgr.provision_daemon(&cfg, Some(&secret), &fake_bin, &wb).unwrap();

        let cmds = runner.commands.lock().unwrap().clone();
        assert!(
            cmds.iter().all(|c| !c.contains(good_tok)),
            "bearer token must NEVER appear in ssh command argv: {cmds:?}"
        );
        let stdins = runner.stdin_payloads.lock().unwrap().clone();
        assert_eq!(stdins.len(), 1);
        assert_eq!(
            String::from_utf8(stdins[0].clone()).unwrap(),
            format!("DOROBOT_TRAIN_TOKEN={good_tok}\n")
        );

        for bad in [
            "too-short-token",
            "0123456789abcdef'0123456789abcdef",
            "0123456789abcdef\n0123456789abcdef",
            "0123456789abcdef\r\n0123456789abcdef",
            "0123456789abcdef;id;0123456789abcdef",
            "0123456789abcdef$(id)0123456789abcdef",
            "0123456789abcdef 0123456789abcdef",
        ] {
            let bad_secret = NodeRuntimeSecret {
                bearer_token: Some(bad.into()),
            };
            let bad_runner = MockRunner::default();
            let bad_mgr = NodeProvisionManager::new(bad_runner.clone());
            let err = bad_mgr
                .provision_daemon(&cfg, Some(&bad_secret), &fake_bin, &wb)
                .unwrap_err();
            assert!(matches!(err, TrainingError::InvalidConfig(_)), "expected InvalidConfig for {bad:?}, got {err:?}");
            assert!(bad_runner.commands.lock().unwrap().is_empty(), "invalid token must fail BEFORE any SSH command");
            assert!(bad_runner.uploads.lock().unwrap().is_empty(), "invalid token must fail BEFORE any SCP upload");
            assert!(bad_runner.stdin_payloads.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn red_green_issue150_decommission_rejects_broad_root_and_stdin_error_reaps_child() {
        let runner = MockRunner::default();
        let mgr = NodeProvisionManager::new(runner.clone());
        for bad_root in ["~", "/", "/home/trainer", "~/.local", "~/bin"] {
            let mut bad_cfg = node(DaemonSupervisorKind::SystemdUser);
            bad_cfg.remote_root_dir = bad_root.into();
            let err = mgr
                .decommission_node(&bad_cfg, None, None, true, true)
                .unwrap_err();
            assert!(
                matches!(err, TrainingError::InvalidConfig(_)),
                "expected InvalidConfig for {bad_root:?}, got {err:?}"
            );
        }
        assert!(
            runner.commands.lock().unwrap().is_empty(),
            "rejected deploy roots must never execute any remote SSH command"
        );

        #[cfg(windows)]
        let child = Command::new("cmd")
            .args(["/C", "exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let child = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Keep a PID check handle by waiting briefly before writing 256 KiB to trigger BrokenPipe.
        std::thread::sleep(std::time::Duration::from_millis(40));
        let payload = vec![b'x'; 256 * 1024];
        let err = finish_child_with_stdin(child, &payload).unwrap_err();
        assert!(
            matches!(err, TrainingError::Transport(ref m) if m.contains("SSH stdin write failed")),
            "expected Transport stdin write error, got {err:?}"
        );

        // Concurrent stdout draining prevents pipe deadlock when child emits >64 KiB stdout
        // before draining stdin.
        #[cfg(windows)]
        let noisy = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "[Console]::Out.Write('A' * 131072); [void][Console]::In.ReadToEnd()",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let noisy = Command::new("sh")
            .args(["-c", "head -c 131072 /dev/zero | tr '\\0' 'A'; cat >/dev/null"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let noisy_out = finish_child_with_stdin_timeout(
            noisy,
            &vec![b'B'; 128 * 1024],
            std::time::Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(noisy_out.exit_code, 0);
        assert!(noisy_out.stdout.len() >= 131_072);
    }

    #[test]
    fn red_green_pr152_marker_uses_literal_grep_and_deletes_after_rm_rf() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_bin = tmp.path().join("gw");
        fs::write(&fake_bin, b"fake-bin").unwrap();
        let wb = tmp.path().join("wb");
        fs::create_dir_all(&wb).unwrap();
        fs::write(wb.join("train_worker.py"), b"# w\n").unwrap();

        let mut cfg = node(DaemonSupervisorKind::ManagedPidFile);
        cfg.node_id = "gpu.alpha-01".into();
        let secret = NodeRuntimeSecret {
            bearer_token: Some("0123456789abcdef0123456789abcdef".into()),
        };
        let runner = MockRunner::default();
        let mgr = NodeProvisionManager::new(runner.clone());
        mgr.provision_daemon(&cfg, Some(&secret), &fake_bin, &wb).unwrap();
        let prov_cmds = runner.commands.lock().unwrap().clone();
        let mkdir_cmd = &prov_cmds[0];
        assert!(mkdir_cmd.contains("grep -Fqx 'managed_by=dorobot-studio'"), "{mkdir_cmd}");
        assert!(mkdir_cmd.contains("grep -Fqx 'node_id=gpu.alpha-01'"), "{mkdir_cmd}");
        assert!(!mkdir_cmd.contains("grep -qx"), "regex grep -qx must not be used: {mkdir_cmd}");

        let dec_runner = MockRunner::default();
        let dec_mgr = NodeProvisionManager::new(dec_runner.clone());
        dec_mgr.decommission_node(&cfg, Some(&secret), None, true, true).unwrap();
        let dec_cmds = dec_runner.commands.lock().unwrap().clone();
        let dec_cmd = &dec_cmds[0];
        assert!(dec_cmd.contains("grep -Fqx 'managed_by=dorobot-studio'"), "{dec_cmd}");
        assert!(dec_cmd.contains("grep -Fqx 'node_id=gpu.alpha-01'"), "{dec_cmd}");
        assert!(!dec_cmd.contains("grep -qx"), "regex grep -qx must not be used: {dec_cmd}");
        let rm_dirs_pos = dec_cmd.find("rm -rf \"$ROOT/bin\" \"$ROOT/worker\"").unwrap();
        let rm_work_pos = dec_cmd.find("rm -rf \"$ROOT/work\"").unwrap();
        let rm_marker_pos = dec_cmd.find("rm -f \"$ROOT/.dorobot-train-node\"").unwrap();
        assert!(
            rm_marker_pos > rm_dirs_pos && rm_marker_pos > rm_work_pos,
            "ownership marker must be deleted strictly after rm -rf succeeds: {dec_cmd}"
        );
    }
}
