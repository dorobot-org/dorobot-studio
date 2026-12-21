//! One local Nexus job shared by setup, collection, replay and policy panels.
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NexusKind {
    Capture,
    Train,
    Rollout,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct NexusSettings {
    pub python: String,
    pub leader_port: String,
    pub calibration_dir: String,
    pub dataset: String,
    pub checkpoint: String,
    pub output_root: String,
    pub train_steps: String,
    pub rollout_steps: String,
    /// Optional unified sim backend endpoint (`host:control_port`, `http://host:control_port`,
    /// or `host:control_port,data_port`) speaking `SimControlV1` + `DSIM` (e.g., `dorobot-nexus`
    /// or `dora-isaac-sim-ucx`). When `None` or empty, falls back to local file-IPC `worker.py`.
    #[serde(default)]
    pub remote_endpoint: Option<String>,
}

impl Default for NexusSettings {
    fn default() -> Self {
        let env = |key| std::env::var(key).unwrap_or_default();
        let leader_port = env("DOROBOT_SO101_LEADER");
        // Never auto-enable remote sim endpoint when a physical leader port is configured.
        let remote_endpoint = if leader_port.trim().is_empty() {
            std::env::var("DOROBOT_SIM_ENDPOINT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        Self {
            python: std::env::var("DOROBOT_LEROBOT_PYTHON").unwrap_or_else(|_| "python3".into()),
            leader_port,
            calibration_dir: env("DOROBOT_SO101_CALIBRATION"),
            dataset: String::new(),
            checkpoint: String::new(),
            output_root: crate::runtime::user_data()
                .join("nexus")
                .display()
                .to_string(),
            train_steps: "1000".into(),
            rollout_steps: "200".into(),
            remote_endpoint,
        }
    }
}

#[derive(Clone, Debug)]
pub enum NexusIntent {
    Configure(NexusSettings),
    StartCapture,
    Reset,
    Pause,
    Resume,
    Step,
    Record,
    Finish,
    Save,
    Discard,
    Stop,
    Train,
    Run,
    UseOpenDataset,
    OpenSavedDataset,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct NexusSnapshot {
    pub version: u32,
    pub phase: String,
    pub message: String,
    #[serde(default)]
    pub ack: u64,
    #[serde(default)]
    pub frames: u64,
    #[serde(default)]
    pub steps: u64,
    #[serde(default)]
    pub total_steps: u64,
    pub loss: Option<f64>,
    pub dataset: Option<PathBuf>,
    pub checkpoint: Option<PathBuf>,
    pub video: Option<PathBuf>,
    pub task_success: Option<bool>,
    pub source_mode: Option<String>,
    pub positions: Option<[f32; 6]>,
    pub targets: Option<[f32; 6]>,
}

#[derive(Debug)]
pub struct NexusPreview {
    pub sequence: u64,
    pub width: u16,
    pub height: u16,
    pub rgb: Vec<u8>,
}

impl NexusPreview {
    fn header(bytes: &[u8], previous: Option<u64>) -> Option<(u64, u16, u16)> {
        let sequence = u64::from_be_bytes(bytes.get(..8)?.try_into().ok()?);
        let width = u16::from_be_bytes(bytes.get(8..10)?.try_into().ok()?);
        let height = u16::from_be_bytes(bytes.get(10..12)?.try_into().ok()?);
        if previous.is_some_and(|seq| sequence <= seq) || width == 0 || height == 0 {
            return None;
        }
        Some((sequence, width, height))
    }

    pub fn decode(bytes: &[u8], previous: Option<u64>) -> Option<Self> {
        let p = dorobot_sim_protocol::NexusPreview::decode(bytes, previous).ok()?;
        Some(Self {
            sequence: p.sequence,
            width: p.width,
            height: p.height,
            rgb: p.rgb,
        })
    }

    fn read(path: &Path, previous: Option<u64>) -> Option<Self> {
        // Open once so a concurrent rename cannot mix header and pixels.
        let mut file = File::open(path).ok()?;
        let mut header = [0; 12];
        file.read_exact(&mut header).ok()?;
        let (sequence, width, height) = Self::header(&header, previous)?;
        let rgb_len = usize::from(width)
            .checked_mul(usize::from(height))?
            .checked_mul(3)?;
        if rgb_len > dorobot_sim_protocol::MAX_BLOB_LEN {
            return None;
        }
        let expected_size = 12usize.checked_add(rgb_len)?;
        if file.metadata().ok()?.len() != expected_size as u64 {
            return None;
        }
        let mut rgb = vec![0; rgb_len];
        file.read_exact(&mut rgb).ok()?;
        Some(Self {
            sequence,
            width,
            height,
            rgb,
        })
    }
}

#[derive(Debug)]
pub struct NexusState {
    pub settings: NexusSettings,
    pub snapshot: NexusSnapshot,
    pub preview: Option<Arc<NexusPreview>>,
    pub kind: Option<NexusKind>,
    pub job_dir: Option<PathBuf>,
    pub busy: bool,
    pub command_pending: bool,
    pub recent_log: Vec<String>,
    pub loss_history: Vec<(u64, f64)>,
}
impl Default for NexusState {
    fn default() -> Self {
        Self {
            settings: NexusSettings::default(),
            snapshot: NexusSnapshot {
                version: 1,
                phase: "stopped".into(),
                ..Default::default()
            },
            preview: None,
            kind: None,
            job_dir: None,
            busy: false,
            command_pending: false,
            recent_log: Vec::new(),
            loss_history: Vec::new(),
        }
    }
}
impl NexusState {
    pub fn allows(&self, intent: &NexusIntent) -> bool {
        use NexusIntent::*;
        let phase = self.snapshot.phase.as_str();
        match intent {
            Configure(_) | StartCapture | Train | Run | UseOpenDataset => !self.busy,
            OpenSavedDataset => self.snapshot.dataset.is_some(),
            Stop => self.busy && phase != "stopping",
            _ if !self.busy || self.command_pending || self.kind != Some(NexusKind::Capture) => {
                false
            }
            Reset => matches!(phase, "reset_required" | "ready" | "paused" | "saved"),
            Record | Pause => phase == "ready",
            Step | Resume => phase == "paused",
            Finish => phase == "recording",
            Save | Discard => phase == "review",
        }
    }
}

#[derive(Default)]
struct Updates {
    snapshot: Option<NexusSnapshot>,
    preview: Option<Arc<NexusPreview>>,
    log: Option<Vec<String>>,
    loss: Vec<(u64, f64)>,
    done: bool,
}
struct Job {
    requests: mpsc::Sender<(u64, &'static str)>,
    thread: JoinHandle<()>,
    updates: Arc<Mutex<Updates>>,
}
#[derive(Default)]
pub(super) struct NexusRuntime {
    pub state: NexusState,
    job: Option<Job>,
    next_id: u64,
    pending: Option<u64>,
}

impl NexusRuntime {
    pub fn dispatch(&mut self, intent: NexusIntent) {
        use NexusIntent::*;
        if !self.state.allows(&intent) {
            return;
        }
        match intent {
            Configure(settings) => self.state.settings = settings,
            StartCapture => self.start(NexusKind::Capture),
            Train => self.start(NexusKind::Train),
            Run => self.start(NexusKind::Rollout),
            UseOpenDataset | OpenSavedDataset => {} // The FileBackend owns the library.
            other => {
                let action = match other {
                    Reset => "reset",
                    Pause => "pause",
                    Resume => "resume",
                    Step => "step",
                    Record => "record",
                    Finish => "finish",
                    Save => "save",
                    Discard => "discard",
                    Stop => "stop",
                    _ => unreachable!(),
                };
                self.next_id += 1;
                if let Some(job) = &self.job {
                    if job.requests.send((self.next_id, action)).is_ok() {
                        self.pending = Some(self.next_id);
                        self.state.command_pending = true;
                        if action == "stop" {
                            self.state.snapshot.phase = "stopping".into();
                        }
                    }
                }
            }
        }
    }

    fn start(&mut self, kind: NexusKind) {
        let settings = self.state.settings.clone();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let folder = PathBuf::from(&settings.output_root)
            .join(format!("job-{}-{stamp}", std::process::id()));
        let (sender, receiver) = mpsc::channel();
        let updates = Arc::new(Mutex::new(Updates::default()));
        let shared = updates.clone();
        self.state.snapshot = NexusSnapshot {
            version: 1,
            phase: "starting".into(),
            message: "Starting local worker".into(),
            dataset: self.state.snapshot.dataset.take(),
            checkpoint: self.state.snapshot.checkpoint.take(),
            ..Default::default()
        };
        self.state.kind = Some(kind);
        self.state.job_dir = Some(folder.clone());
        self.state.preview = None;
        self.state.busy = true;
        self.state.command_pending = false;
        self.state.recent_log.clear();
        if kind == NexusKind::Train {
            self.state.loss_history.clear();
        }
        self.next_id = 0;
        self.pending = None;
        // Remote SimControlV1/DSIM backend only applies to live Capture sessions so setting
        // DOROBOT_SIM_ENDPOINT never breaks local Train or Rollout jobs.
        let remote_ep = if kind == NexusKind::Capture {
            resolve_remote_endpoint(&settings)
        } else {
            None
        };
        let spawn = thread::Builder::new()
            .name("nexus-supervisor".into())
            .spawn(move || {
                let result = if let Some(ep) = remote_ep {
                    supervise_remote(&ep, receiver, &shared)
                } else {
                    launch(&settings, kind, &folder)
                        .and_then(|child| supervise(child, &folder, receiver, &shared))
                };
                let mut updates = shared.lock().unwrap();
                if let Err(error) = result {
                    let snapshot = updates.snapshot.get_or_insert_with(Default::default);
                    snapshot.version = 1;
                    snapshot.phase = "failed".into();
                    snapshot.message = error.to_string();
                    snapshot.task_success = None;
                }
                updates.done = true;
            });
        match spawn {
            Ok(thread) => {
                self.job = Some(Job {
                    requests: sender,
                    thread,
                    updates,
                })
            }
            Err(e) => {
                self.state.busy = false;
                self.state.snapshot.phase = "failed".into();
                self.state.snapshot.message = e.to_string();
            }
        }
    }

    pub fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let Ok(mut lock) = job.updates.try_lock() else {
            return;
        };
        let updates = std::mem::take(&mut *lock);
        drop(lock);
        if let Some(mut snapshot) = updates.snapshot {
            if let Some(path) = &snapshot.dataset {
                if self.state.snapshot.dataset.as_ref() != Some(path) {
                    self.state.settings.dataset = path.display().to_string();
                }
            } else {
                snapshot.dataset.clone_from(&self.state.snapshot.dataset);
            }
            if let Some(path) = &snapshot.checkpoint {
                if self.state.snapshot.checkpoint.as_ref() != Some(path) {
                    self.state.settings.checkpoint = path.display().to_string();
                }
            } else {
                snapshot
                    .checkpoint
                    .clone_from(&self.state.snapshot.checkpoint);
            }
            if self.pending.is_some_and(|id| snapshot.ack >= id) {
                self.pending = None;
                self.state.command_pending = false;
            }
            if self.state.snapshot.phase == "stopping"
                && !updates.done
                && !matches!(snapshot.phase.as_str(), "completed" | "stopped" | "failed")
            {
                snapshot.phase = "stopping".into();
            }
            self.state.snapshot = snapshot;
        }
        if let Some(preview) = updates.preview {
            self.state.preview = Some(preview);
        }
        if let Some(log) = updates.log {
            self.state.recent_log = log;
        }
        self.state.loss_history.extend(updates.loss);
        let excess = self.state.loss_history.len().saturating_sub(200);
        self.state.loss_history.drain(..excess);
        if updates.done {
            self.state.busy = false;
            self.state.command_pending = false;
            self.pending = None;
            let job = self.job.take().unwrap();
            let _ = job.thread.join();
        }
    }
}
impl Drop for NexusRuntime {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            let _ = job.requests.send((self.next_id + 1, "stop"));
            drop(job.requests);
            let _ = job.thread.join();
        }
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn launch(settings: &NexusSettings, kind: NexusKind, folder: &Path) -> io::Result<Child> {
    let root = crate::runtime::root();
    let worker = root.join("tools/nexus_workflow/worker.py");
    let model = root.join("data/so101/so101_new_calib.urdf");
    let scene = root.join("data/so101/cube-to-plate.json");
    let runtime = std::env::var_os("DOROBOT_SO101_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            crate::runtime::resources()
                .map(|p| p.join("runtime/bin/dorobot-so101-session"))
                .unwrap_or_else(|| root.join("runtime/target/release/dorobot-so101-session"))
        });
    let synthetic = std::env::var("DOROBOT_NEXUS_SYNTHETIC").as_deref() == Ok("1");
    let (name, steps) = match kind {
        NexusKind::Capture => ("capture", 1),
        NexusKind::Train => ("train", parse_steps(&settings.train_steps)?),
        NexusKind::Rollout => ("rollout", parse_steps(&settings.rollout_steps)?),
    };
    if !folder.is_absolute() {
        return Err(invalid("Choose an absolute output directory."));
    }
    if !worker.is_file() {
        return Err(invalid(format!(
            "Missing LeRobot worker at {}",
            worker.display()
        )));
    }
    if kind != NexusKind::Train {
        for (label, path) in [
            ("SO-101 runtime", &runtime),
            ("SO-101 model", &model),
            ("Cube-to-plate scene", &scene),
        ] {
            if !path.is_file() || !path.is_absolute() {
                return Err(invalid(format!("Missing {label} at {}", path.display())));
            }
        }
    }
    if kind == NexusKind::Capture && !synthetic {
        if !Path::new(&settings.leader_port).is_absolute()
            || !Path::new(&settings.leader_port).exists()
        {
            return Err(invalid("Choose the connected SO-101 leader serial device."));
        }
        let calibration = Path::new(&settings.calibration_dir);
        let calibration_file =
            calibration.extension().is_some_and(|ext| ext == "json") && calibration.is_file();
        if !calibration.is_absolute() || !(calibration_file || calibration.is_dir()) {
            return Err(invalid(
                "Choose the saved SO-101 leader calibration JSON or its folder.",
            ));
        }
    }
    if kind == NexusKind::Train && !absolute_dir(&settings.dataset) {
        return Err(invalid(
            "Select an existing local LeRobot v3 dataset or collection directory.",
        ));
    }
    if kind == NexusKind::Rollout && !absolute_dir(&settings.checkpoint) {
        return Err(invalid(
            "Select an existing local ACT checkpoint directory.",
        ));
    }
    fs::create_dir_all(
        folder
            .parent()
            .ok_or_else(|| invalid("Invalid output directory"))?,
    )?;
    fs::create_dir(folder)?;
    let config = folder.join("config.json");
    fs::write(
        &config,
        serde_json::to_vec_pretty(&json!({
            "version":1,"kind":name,"runtime":runtime,"model":model,"scene":scene,
            "leader_port":settings.leader_port,"calibration_dir":settings.calibration_dir,"steps":steps,
            "dataset":settings.dataset,"checkpoint":settings.checkpoint,"output_root":folder,"synthetic":synthetic,
        }))?,
    )?;
    let log = File::create(folder.join("worker.log"))?;
    let mut cmd = Command::new(&settings.python);
    cmd.arg("-u")
        .arg(worker)
        .arg(config)
        .env("DOROBOT_NEXUS_STUDIO_PID", std::process::id().to_string())
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    crate::runtime::configure(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map_err(|e| {
        invalid(format!(
            "Could not start LeRobot Python {}: {e}",
            settings.python
        ))
    })
}
fn absolute_dir(path: &str) -> bool {
    Path::new(path).is_absolute() && Path::new(path).is_dir()
}
fn parse_steps(value: &str) -> io::Result<u64> {
    value
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("Steps must be a positive integer."))
}

/// Keep all descendants in the worker's process group, including on errors
/// reading the control channel or if Python exits before its child.
struct WorkerGroup(Child);
impl Drop for WorkerGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            extern "C" {
                fn kill(pid: i32, signal: i32) -> i32;
            }
            kill(-(self.0.id() as i32), 9);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn finish_status(snapshot: &mut NexusSnapshot, exit: ExitStatus, cancelled: bool) {
    if snapshot.phase == "failed" || (snapshot.phase == "completed" && exit.success()) {
        return;
    }
    if cancelled {
        snapshot.phase = "stopped".into();
        snapshot.message = "Local job stopped.".into();
        snapshot.task_success = None;
    } else if !exit.success() || !matches!(snapshot.phase.as_str(), "completed" | "stopped") {
        snapshot.phase = "failed".into();
        snapshot.message =
            format!("Worker exited ({exit}) before a valid completion. See worker.log.");
        snapshot.task_success = None;
    }
}

fn log_tail(path: &Path) -> Option<Vec<String>> {
    let mut f = File::open(path).ok()?;
    let start = f.metadata().ok()?.len().saturating_sub(8192);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    f.take(8192).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<_> = text
        .lines()
        .rev()
        .take(15)
        .map(|s| s.chars().take(512).collect())
        .collect();
    lines.reverse();
    Some(lines)
}

fn read_status(path: &Path) -> Option<NexusSnapshot> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > 64 * 1024 {
        return None;
    }
    let mut s: NexusSnapshot = serde_json::from_reader(file.take(64 * 1024)).ok()?;
    if s.version != 1
        || !matches!(
            s.phase.as_str(),
            "starting"
                | "reset_required"
                | "resetting"
                | "ready"
                | "paused"
                | "recording"
                | "review"
                | "saving"
                | "saved"
                | "training"
                | "running"
                | "stopping"
                | "stopped"
                | "completed"
                | "failed"
        )
    {
        return None;
    }
    s.dataset = s
        .dataset
        .filter(|p| p.is_absolute() && p.join("meta/info.json").is_file());
    s.checkpoint = s.checkpoint.filter(|p| {
        p.is_absolute() && p.join("config.json").is_file() && p.join("model.safetensors").is_file()
    });
    s.video = s.video.filter(|p| p.is_absolute() && p.is_file());
    Some(s)
}

fn supervise(
    child: Child,
    folder: &Path,
    commands: mpsc::Receiver<(u64, &'static str)>,
    shared: &Mutex<Updates>,
) -> io::Result<()> {
    let mut group = WorkerGroup(child);
    let mut status = NexusSnapshot {
        version: 1,
        phase: "starting".into(),
        message: "Starting local worker".into(),
        ..Default::default()
    };
    let status_path = folder.join("status.json");
    let preview_path = folder.join("preview.rgb");
    let mut sequence = None;
    let mut stop = None;
    let mut previous_loss = None;
    let mut last_log = None;
    loop {
        for (id, action) in commands.try_iter() {
            let tmp = folder.join("command.tmp");
            fs::write(
                &tmp,
                serde_json::to_vec(&json!({"version":1,"id":id,"action":action}))?,
            )?;
            fs::rename(tmp, folder.join("command.json"))?;
            if action == "stop" && stop.is_none() {
                stop = Some(Instant::now());
            }
        }
        let exit = group.0.try_wait()?;
        if let Some(mut next) = read_status(&status_path) {
            if next.dataset.is_none() {
                next.dataset = status.dataset.take();
            }
            // A checkpoint is selectable only after the trainer validates it
            // and the worker process exits successfully.
            if next.phase != "completed" || !exit.is_some_and(|code| code.success()) {
                next.checkpoint = None;
            }
            if next.checkpoint.is_none() {
                next.checkpoint = status.checkpoint.take();
            }
            status = next;
        }
        let expired = stop.is_some_and(|t| t.elapsed() >= Duration::from_secs(5));
        if let Some(exit) = exit {
            finish_status(&mut status, exit, stop.is_some());
        } else if expired {
            status.phase = "stopped".into();
            status.message = "Stopped the unresponsive worker and its subprocesses.".into();
            status.task_success = None;
        }
        let preview = NexusPreview::read(&preview_path, sequence).map(Arc::new);
        if let Some(p) = &preview {
            sequence = Some(p.sequence);
        }
        let log = if exit.is_some()
            || last_log.is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(400))
        {
            last_log = Some(Instant::now());
            let mut lines = log_tail(&folder.join("worker.log")).unwrap_or_default();
            if let Some(training) = log_tail(&folder.join("training.log")) {
                lines.extend(training);
                lines.drain(..lines.len().saturating_sub(15));
            }
            Some(lines)
        } else {
            None
        };
        let mut update = shared.lock().unwrap();
        update.snapshot = Some(status.clone());
        if let Some(preview) = preview {
            update.preview = Some(preview);
        }
        if let Some(log) = log {
            update.log = Some(log);
        }
        if let Some(loss) = status.loss {
            if previous_loss != Some((status.steps, loss)) {
                previous_loss = Some((status.steps, loss));
                if update.loss.len() == 200 {
                    update.loss.remove(0);
                }
                update.loss.push((status.steps, loss));
            }
        }
        drop(update);
        if exit.is_some() || expired {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(35));
    }
}
fn parse_remote_endpoint(endpoint: &str) -> io::Result<(String, u16, u16)> {
    let raw = endpoint.trim();
    if raw.starts_with("https://") {
        return Err(invalid(format!(
            "HTTPS remote sim endpoints are not supported (plaintext HTTP only): {endpoint}"
        )));
    }
    let trimmed = raw
        .strip_prefix("http://")
        .unwrap_or(raw)
        .trim_end_matches('/');
    let (host_ctrl, data_port) = match trimmed.split_once(',') {
        Some((hc, dp)) => (
            hc.trim(),
            dp.trim()
                .parse::<u16>()
                .map_err(|_| invalid(format!("Invalid DSIM data port in endpoint: {endpoint}")))?,
        ),
        None => (trimmed, 0),
    };
    let (host, ctrl_str) = host_ctrl
        .rsplit_once(':')
        .ok_or_else(|| invalid(format!("Endpoint must be host:control_port[,data_port]: {endpoint}")))?;
    let control_port = ctrl_str
        .parse::<u16>()
        .map_err(|_| invalid(format!("Invalid control port in endpoint: {endpoint}")))?;
    if host.is_empty() || control_port == 0 {
        return Err(invalid(format!("Invalid remote sim endpoint: {endpoint}")));
    }
    Ok((host.to_string(), control_port, data_port))
}

/// Resolve the remote sim endpoint strictly from `settings.remote_endpoint`.
///
/// Explicitly clearing `settings.remote_endpoint` (`None` or `Some("")`) opts out of remote
/// simulation even if `DOROBOT_SIM_ENDPOINT` is exported in the process environment, preventing
/// physical capture sessions from being silently rerouted to a simulator.
fn resolve_remote_endpoint(settings: &NexusSettings) -> Option<String> {
    settings
        .remote_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn best_effort_halt_remote(client: &mut dorobot_sim_protocol::StudioSimClient) {
    let action = if client.descriptor().capabilities.estop {
        dorobot_sim_protocol::ControlAction::Estop
    } else {
        dorobot_sim_protocol::ControlAction::Stop
    };
    let _ = client.send_control(action);
}

fn map_remote_action(action: &str) -> Option<dorobot_sim_protocol::ControlAction> {
    use dorobot_sim_protocol::ControlAction;
    match action {
        "reset" => Some(ControlAction::Reset),
        "pause" => Some(ControlAction::Pause),
        "resume" => Some(ControlAction::Resume),
        "step" => Some(ControlAction::Step(1)),
        "record" => Some(ControlAction::Record),
        "finish" => Some(ControlAction::Finish),
        "save" => Some(ControlAction::Save),
        "discard" => Some(ControlAction::Discard),
        "estop" => Some(ControlAction::Estop),
        "rearm" => Some(ControlAction::Rearm),
        "stop" => Some(ControlAction::Stop),
        _ => None,
    }
}

fn apply_control_snapshot(
    target: &mut NexusSnapshot,
    ctrl: &dorobot_sim_protocol::ControlSnapshot,
    backend_id: &str,
    ui_ack: u64,
) {
    target.version = ctrl.version;
    target.phase = ctrl.phase.clone();
    target.message = ctrl.message.clone();
    // Keep Studio's per-session UI command ack monotonic & isolated from server ack counters.
    target.ack = ui_ack;
    target.frames = ctrl.recorded_frames;
    target.steps = ctrl.sim_tick;
    target.task_success = ctrl.task_success;
    target.source_mode = Some(backend_id.to_string());
}

fn supervise_remote(
    endpoint: &str,
    commands: mpsc::Receiver<(u64, &'static str)>,
    shared: &Mutex<Updates>,
) -> io::Result<()> {
    let (host, control_port, data_port) = parse_remote_endpoint(endpoint)?;
    let mut client = dorobot_sim_protocol::StudioSimClient::connect(
        host,
        data_port,
        control_port,
        Duration::from_secs(3),
    )
    .map_err(|e| io::Error::new(io::ErrorKind::ConnectionRefused, e.to_string()))?;

    let backend_id = client.descriptor().backend_id.clone();
    let robot_id = client.descriptor().robot_id.clone();
    let mut ui_ack: u64 = 0;
    let mut status = NexusSnapshot {
        version: 1,
        phase: "starting".into(),
        message: format!("Connected to {backend_id} ({robot_id})"),
        source_mode: Some(backend_id.clone()),
        ..Default::default()
    };

    if let Ok(ctrl) = client.get_status() {
        apply_control_snapshot(&mut status, &ctrl, &backend_id, ui_ack);
    }
    let mut logs = vec![format!(
        "[sim-protocol] connected backend={backend_id} robot={robot_id} joints={} data_port={}",
        client.descriptor().joint_names.len(),
        client.data_port()
    )];
    {
        let mut update = shared.lock().unwrap();
        update.snapshot = Some(status.clone());
        update.log = Some(logs.clone());
    }

    let mut preview_seq: u64 = 0;
    let mut last_status_poll = Instant::now();

    loop {
        let mut should_stop = false;
        loop {
            match commands.try_recv() {
                Ok((id, action_str)) => {
                    if let Some(action) = map_remote_action(action_str) {
                        let is_estop = matches!(action, dorobot_sim_protocol::ControlAction::Estop);
                        let is_stop = matches!(action, dorobot_sim_protocol::ControlAction::Stop);
                        match client.send_control(action) {
                            Ok(resp) => {
                                ui_ack = ui_ack.max(id);
                                apply_control_snapshot(&mut status, &resp.snapshot, &backend_id, ui_ack);
                                if is_stop && resp.ok {
                                    should_stop = true;
                                }
                                if !resp.ok {
                                    if let Some(reason) = &resp.reason {
                                        status.message = format!("{}: {reason}", resp.code);
                                    }
                                    logs.push(format!("[sim-protocol] {action_str} rejected: {}", status.message));
                                }
                            }
                            Err(dorobot_sim_protocol::ClientError::Control(
                                ref ce @ (dorobot_sim_protocol::SimControlError::UnsupportedCapability { .. }
                                | dorobot_sim_protocol::SimControlError::CommandRejected { .. }),
                            )) if !is_estop => {
                                // Soft capability/policy rejection for non-safety actions: acknowledge UI
                                // command and keep the live session running (including rejected Stop).
                                ui_ack = ui_ack.max(id);
                                status.ack = ui_ack;
                                status.message = ce.to_string();
                                logs.push(format!("[sim-protocol] {ce}"));
                            }
                            Err(err) => {
                                // Fail closed: best-effort halt the remote backend before disconnecting.
                                best_effort_halt_remote(&mut client);
                                return Err(io::Error::new(io::ErrorKind::BrokenPipe, err.to_string()));
                            }
                        }
                    } else {
                        // Never leave command_pending stuck on an unmapped UI action.
                        ui_ack = ui_ack.max(id);
                        status.ack = ui_ack;
                        status.message = format!("Action '{action_str}' is not supported by remote backend");
                        logs.push(format!("[sim-protocol] unmapped action '{action_str}'"));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // Studio runtime dropped/restarted without explicit Stop: send best-effort Stop and exit cleanly.
                    let _ = client.send_control(dorobot_sim_protocol::ControlAction::Stop);
                    return Ok(());
                }
            }
        }

        // Drain available DSIM frames with a short 20ms poll window (non-blocking when paused;
        // partial frames are read to completion using the full socket timeout).
        let mut latest_preview: Option<Arc<NexusPreview>> = None;
        for _ in 0..8 {
            match client.try_read_next_frame(Duration::from_millis(20)) {
                Ok(Some(frame)) => {
                    if frame.tag == dorobot_sim_protocol::TAG_JOINT_STATE {
                        if let Some(js) = client.latest_joint_state() {
                            if js.position.len() >= 6 {
                                let mut arr = [0.0f32; 6];
                                arr.copy_from_slice(&js.position[..6]);
                                status.positions = Some(arr);
                            }
                        }
                    } else if frame.tag == dorobot_sim_protocol::TAG_IMAGE {
                        if let Some((meta, blob)) = client.latest_image() {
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
                                preview_seq += 1;
                                latest_preview = Some(Arc::new(NexusPreview {
                                    sequence: preview_seq,
                                    width: meta.width as u16,
                                    height: meta.height as u16,
                                    rgb: blob.to_vec(),
                                }));
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    // Fail-closed disconnect latch: best-effort halt backend, then mark snapshot failed.
                    best_effort_halt_remote(&mut client);
                    return Err(io::Error::new(io::ErrorKind::ConnectionReset, err.to_string()));
                }
            }
        }

        if last_status_poll.elapsed() >= Duration::from_millis(250) {
            last_status_poll = Instant::now();
            match client.get_status() {
                Ok(ctrl) => apply_control_snapshot(&mut status, &ctrl, &backend_id, ui_ack),
                Err(err) => {
                    best_effort_halt_remote(&mut client);
                    return Err(io::Error::new(io::ErrorKind::ConnectionReset, err.to_string()));
                }
            }
        }

        if logs.len() > 15 {
            let excess = logs.len() - 15;
            logs.drain(..excess);
        }

        {
            let mut update = shared.lock().unwrap();
            update.snapshot = Some(status.clone());
            if let Some(p) = latest_preview {
                update.preview = Some(p);
            }
            update.log = Some(logs.clone());
        }

        if should_stop || matches!(status.phase.as_str(), "stopped" | "completed") {
            return Ok(());
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    #[test]
    fn unsuccessful_exit_overrides_claimed_completion() {
        let mut snapshot = NexusSnapshot {
            phase: "completed".into(),
            task_success: Some(true),
            ..Default::default()
        };
        finish_status(&mut snapshot, ExitStatus::from_raw(7 << 8), false);
        assert_eq!(snapshot.phase, "failed");
        assert_eq!(snapshot.task_success, None);
    }

    #[test]
    fn nexus_preview_supports_dynamic_resolutions() {
        let mut packet = Vec::with_capacity(12 + 320 * 240 * 3);
        packet.extend_from_slice(&7u64.to_be_bytes());
        packet.extend_from_slice(&320u16.to_be_bytes());
        packet.extend_from_slice(&240u16.to_be_bytes());
        packet.resize(12 + 320 * 240 * 3, 0x5A);
        let decoded = NexusPreview::decode(&packet, Some(6)).expect("dynamic 320x240 decode");
        assert_eq!((decoded.sequence, decoded.width, decoded.height), (7, 320, 240));
        assert_eq!(decoded.rgb.len(), 320 * 240 * 3);
        assert!(NexusPreview::decode(&packet, Some(7)).is_none());
    }

    #[test]
    fn parse_remote_endpoint_accepts_all_forms() {
        assert_eq!(
            parse_remote_endpoint("127.0.0.1:18401").unwrap(),
            ("127.0.0.1".into(), 18401, 0)
        );
        assert_eq!(
            parse_remote_endpoint("http://127.0.0.1:18401/").unwrap(),
            ("127.0.0.1".into(), 18401, 0)
        );
        assert_eq!(
            parse_remote_endpoint("127.0.0.1:18401,18400").unwrap(),
            ("127.0.0.1".into(), 18401, 18400)
        );
        assert!(parse_remote_endpoint("https://127.0.0.1:18401").is_err());
        assert!(parse_remote_endpoint("invalid_no_port").is_err());
    }

    #[test]
    fn resolve_remote_endpoint_respects_explicit_opt_out() {
        let mut settings = NexusSettings {
            remote_endpoint: None,
            ..Default::default()
        };
        assert_eq!(resolve_remote_endpoint(&settings), None);
        settings.remote_endpoint = Some("   ".into());
        assert_eq!(resolve_remote_endpoint(&settings), None);
        settings.remote_endpoint = Some(" 127.0.0.1:18401 ".into());
        assert_eq!(
            resolve_remote_endpoint(&settings).as_deref(),
            Some("127.0.0.1:18401")
        );
    }

    #[test]
    fn supervise_remote_does_not_exit_on_rejected_stop_and_halts_on_fault() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        let estop_seen = Arc::new(AtomicBool::new(false));
        let estop_flag = estop_seen.clone();
        let http_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let http_port = http_listener.local_addr().unwrap().port();
        let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let data_port = data_listener.local_addr().unwrap().port();

        let (fault_tx, fault_rx) = mpsc::channel::<()>();
        let data_thread = thread::spawn(move || {
            let (conn, _) = data_listener.accept().unwrap();
            let _ = fault_rx.recv_timeout(Duration::from_secs(3));
            // Drop socket abruptly to trigger DSIM fault while supervisor is running.
            drop(conn);
        });

        let http_thread = thread::spawn(move || {
            let mut count = 0usize;
            while let Ok((mut stream, _)) = http_listener.accept() {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /capabilities ") {
                    format!(
                        r#"{{"protocol_version":1,"backend_id":"mock-nexus","robot_id":"so101","joint_names":["j0"],"cameras":[],"transports":["tcp-framed"],"capabilities":{{"reset":true,"pause_step":true,"record_episode":true,"export_lerobot_v3":true,"remote_host":true,"estop":true}},"data_port":{data_port}}}"#
                    )
                } else if (req.starts_with("POST /control ") || req.starts_with("POST /command ")) && req.contains(r#""action":"stop""#) {
                    // Reject Stop once -> supervisor must NOT exit!
                    r#"{"ok":false,"code":"E_BUSY","reason":"recording active","snapshot":{"version":1,"phase":"recording","message":"busy","ack":1,"control_epoch":1,"reset_id":0,"sim_tick":5,"paused":false,"estop_latched":false,"recorded_frames":3,"saved_episodes":0,"task_success":null}}"#.to_string()
                } else if (req.starts_with("POST /control ") || req.starts_with("POST /command ")) && req.contains(r#""action":"estop""#) {
                    estop_flag.store(true, Ordering::SeqCst);
                    r#"{"ok":true,"code":"OK","reason":null,"snapshot":{"version":1,"phase":"stopped","message":"estopped","ack":2,"control_epoch":1,"reset_id":0,"sim_tick":5,"paused":true,"estop_latched":true,"recorded_frames":3,"saved_episodes":0,"task_success":null}}"#.to_string()
                } else {
                    r#"{"version":1,"phase":"recording","message":"ok","ack":1,"control_epoch":1,"reset_id":0,"sim_tick":5,"paused":false,"estop_latched":false,"recorded_frames":3,"saved_episodes":0,"task_success":null}"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                count += 1;
                if estop_flag.load(Ordering::SeqCst) || count > 20 {
                    break;
                }
            }
        });

        let (tx, rx) = mpsc::channel();
        let updates = Arc::new(Mutex::new(Updates::default()));
        let updates_bg = updates.clone();
        let ep = format!("127.0.0.1:{http_port},{data_port}");
        let sup = thread::spawn(move || supervise_remote(&ep, rx, &updates_bg));

        // Send Stop which backend rejects -> supervisor MUST stay alive and report rejection
        tx.send((1, "stop")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_rejection = false;
        while Instant::now() < deadline {
            if let Some(snap) = updates.lock().unwrap().snapshot.as_ref() {
                if snap.ack == 1 && snap.message.contains("recording active") {
                    saw_rejection = true;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_rejection, "expected rejected stop message in snapshot");
        assert!(
            !sup.is_finished(),
            "supervisor must NOT exit when remote Stop is rejected"
        );

        // Now drop DSIM socket -> supervisor must send best-effort Estop and fail closed!
        let _ = fault_tx.send(());
        let res = sup.join().unwrap();
        assert!(res.is_err(), "DSIM disconnect must fail closed");
        assert!(
            estop_seen.load(Ordering::SeqCst),
            "supervisor must send best-effort Estop to backend on fatal DSIM fault"
        );
        let _ = data_thread.join();
        let _ = http_thread.join();
    }

    #[test]
    fn remote_control_snapshot_isolates_ui_ack_from_server_counter() {
        let mut snap = NexusSnapshot::default();
        let ctrl = dorobot_sim_protocol::ControlSnapshot {
            version: 1,
            phase: "ready".into(),
            message: "ok".into(),
            ack: 99,
            control_epoch: 1,
            reset_id: 1,
            sim_tick: 12,
            paused: false,
            estop_latched: false,
            recorded_frames: 5,
            saved_episodes: 0,
            task_success: None,
        };
        apply_control_snapshot(&mut snap, &ctrl, "dora-nexus", 2);
        assert_eq!(snap.ack, 2);
        assert_eq!(snap.phase, "ready");
        assert_eq!(snap.frames, 5);
        assert_eq!(
            map_remote_action("rearm"),
            Some(dorobot_sim_protocol::ControlAction::Rearm)
        );
    }
}
