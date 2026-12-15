//! Read-only adapter around the `dora` CLI binary.
//!
//! Studio deliberately does not link `dora-node-api` and does not speak the
//! coordinator protocol. It runs the CLI as a child process and shows the
//! result. Only read commands are implemented here: there is no `param set`,
//! `topic pub`, `node restart` or `dora start`.
//!
//! # Verified argument shapes
//!
//! The argument shapes below were checked against the locally installed
//! `dora-cli 1.0.0-rc1` (`dora <cmd> --help`) on 2026-11-26, then re-checked
//! against `dora-cli 1.1.0` with a real coordinator on 2026-11-30; the captured
//! list outputs live under `tests/fixtures/`. They are *not* guaranteed across
//! Dora forks, which is why the panel shows the resolved binary path and its
//! `--version` output instead of assuming a version.
//!
//! ```text
//! dora --version
//! dora list
//! dora topic list
//! dora node list
//! dora node info <NODE>
//! dora param list <NODE>
//! dora param get <NODE> <KEY>
//! dora topic echo <NODE>/<OUTPUT> --duration 3600
//! dora topic hz   <NODE>/<OUTPUT> --window <SECONDS> --duration <SECONDS>
//! ```
//!
//! Important deviations from the original task sketch, verified with `--help`:
//!
//! - `param list` and `param get` take the node **positionally**, not as
//!   `--node <node>`.
//! - `topic echo`/`topic hz` take data identifiers as `node_id/output_id`.
//! - `topic hz` has no TUI when stdout is a pipe and then **requires**
//!   `--duration`; without it the CLI exits with an argument error. The panel
//!   therefore passes a duration and explains that Hz shows final stats.
//! - `topic echo` also accepts `--duration`; the panel passes one hour as a
//!   safety net so a killed Studio cannot leave an unbounded subscription.
//! - `-d/--dataflow <UUID_OR_NAME>` is optional for all of these. The adapter
//!   omits it; a coordinator running more than one dataflow may need it, which
//!   is a documented limitation of this skeleton.
//!
//! Every command is passed as an argument array (`Command::args`); no command
//! is ever assembled into a shell string.
//!
//! # Streaming
//!
//! [`StreamSession`] starts the child in its own process group, reads
//! stdout/stderr line by line on background threads and pushes lines into a
//! ring bounded by both line count and bytes. Dropping the session asks the
//! whole group to exit with SIGTERM and escalates to SIGKILL after a short
//! grace (Linux children also get `PR_SET_PDEATHSIG`). The panel polls
//! [`StreamSession::stats`] and [`StreamSession::tail_clipped`] from the UI
//! thread, so a slow stream never blocks the frame.
//!
//! # One-shot commands
//!
//! [`CliWorker`] runs `--version`, `list`, `topic list`, `node list`,
//! `node info`, `param list` and `param get` serially on a background thread.
//! The panel submits commands and polls [`CliWorker::try_recv`]; no one-shot
//! command runs on the Makepad UI thread. Timeouts and successful exits both
//! clean up the child's process group, so a wrapper script's descendants
//! cannot keep the pipes open.

use std::{
    collections::VecDeque,
    env, fs, io,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Environment variable that overrides executable discovery.
pub const BIN_ENV: &str = "DOROBOT_DORA_BIN";
/// Timeout for one-shot commands (`--version`, `list`, `topic list`, …).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// Ring-buffer capacity for a streaming command.
pub const DEFAULT_RING_LINES: usize = 5_000;
/// Total bytes a stream ring may hold across all lines. A line-count-only cap
/// is not a memory bound: `topic echo` on a camera topic prints multi-MB Arrow
/// payloads, so 5 000 such lines would otherwise occupy tens of GB.
pub const DEFAULT_RING_BYTES: usize = 16 * 1024 * 1024;
/// Longest single streamed line kept in memory. The panel displays 600 chars;
/// the rest is discarded while reading, before it ever reaches the ring.
pub const MAX_STREAM_LINE_BYTES: usize = 8 * 1024;
/// Marker appended to a line that was cut at [`MAX_STREAM_LINE_BYTES`].
pub const STREAM_TRUNCATION_MARKER: &str = " … [line truncated]";
/// How long to wait for pipe readers after the child has been reaped. The
/// process-group kill closes inherited pipes; this is only a last-resort bound
/// against a descendant that escaped the group.
const READER_GRACE: Duration = Duration::from_secs(1);
/// `topic hz` sliding window, seconds.
pub const HZ_WINDOW_SECONDS: u32 = 10;
/// `topic hz` duration when stdout is not a TTY, seconds.
pub const HZ_DURATION_SECONDS: u32 = 60;
/// Safety net for `topic echo`: the command normally streams until Stop, but a
/// bounded duration prevents an orphan from subscribing forever if Studio is
/// killed without running its shutdown hook. One hour is long enough for a
/// debugging session and short enough to bound the damage.
pub const ECHO_DURATION_SECONDS: u32 = 3600;
/// Grace period between SIGTERM and SIGKILL when stopping a stream group.
const TERMINATE_GRACE: Duration = Duration::from_millis(150);

// ------------------------------------------------------------------ errors --

#[derive(Debug)]
pub enum CliError {
    /// The executable could not be resolved (env override or PATH).
    BinaryNotFound(String),
    /// The executable exists but `Command::spawn` failed.
    Spawn {
        program: PathBuf,
        args: Vec<String>,
        source: io::Error,
    },
}

impl std::fmt::Display for CliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BinaryNotFound(message) => formatter.write_str(message),
            Self::Spawn {
                program,
                args,
                source,
            } => write!(
                formatter,
                "cannot start {} {}: {source}",
                program.display(),
                args.join(" ")
            ),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } => Some(source),
            Self::BinaryNotFound(_) => None,
        }
    }
}

// -------------------------------------------------------------- executable --

/// Resolve the CLI from the process environment.
pub fn resolve_binary() -> Result<PathBuf, CliError> {
    resolve_binary_from(
        env::var_os(BIN_ENV).as_deref(),
        env::var_os("PATH").as_deref(),
    )
}

/// Resolve with explicit inputs so tests never mutate the process environment.
///
/// Priority: `DOROBOT_DORA_BIN` (must point at an executable file) → first
/// executable `dora` on `PATH`. A set-but-broken override is an error instead
/// of silently falling back, so a typo is visible in the panel.
pub fn resolve_binary_from(
    override_bin: Option<&std::ffi::OsStr>,
    path_var: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, CliError> {
    if let Some(value) = override_bin {
        if value.is_empty() {
            return Err(CliError::BinaryNotFound(format!(
                "{BIN_ENV} is set but empty; point it at the dora executable or unset it"
            )));
        }
        let path = PathBuf::from(value);
        if is_executable_file(&path) {
            return Ok(path);
        }
        return Err(CliError::BinaryNotFound(format!(
            "{BIN_ENV} points to {} but it is not an executable file",
            path.display()
        )));
    }

    let Some(path_var) = path_var else {
        return Err(CliError::BinaryNotFound(format!(
            "dora executable not found and PATH is unset; set {BIN_ENV} or add dora-cli to PATH"
        )));
    };
    let mut searched = Vec::new();
    for directory in env::split_paths(path_var) {
        // An empty PATH entry means "current directory" on Unix; skip it so a
        // repository file named `dora` cannot be executed implicitly.
        if directory.as_os_str().is_empty() {
            continue;
        }
        searched.push(directory.display().to_string());
        for name in executable_names() {
            let candidate = directory.join(name);
            if is_executable_file(&candidate) {
                return Ok(candidate);
            }
        }
    }
    Err(CliError::BinaryNotFound(format!(
        "dora executable not found; set {BIN_ENV} or add dora-cli to PATH (searched: {})",
        if searched.is_empty() {
            "<empty PATH>".to_owned()
        } else {
            searched.join(", ")
        }
    )))
}

#[cfg(windows)]
fn executable_names() -> &'static [&'static str] {
    &["dora.exe", "dora"]
}

#[cfg(not(windows))]
fn executable_names() -> &'static [&'static str] {
    &["dora"]
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

// ------------------------------------------------------------- one-shot API --

/// Result of one completed one-shot invocation.
#[derive(Clone, Debug)]
pub struct CliOutput {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// `None` when the process was killed by a signal or by the timeout.
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub elapsed: Duration,
}

impl CliOutput {
    pub fn success(&self) -> bool {
        !self.timed_out && self.status == Some(0)
    }

    /// Compact line for the panel's command log: exit code and duration.
    pub fn summary(&self) -> String {
        format!(
            "{} {}  →  {} · {} ms",
            program_label(&self.program),
            self.args.join(" "),
            match (self.timed_out, self.status) {
                (true, _) => "timed out".to_owned(),
                (false, Some(0)) => "exit 0".to_owned(),
                (false, Some(code)) => format!("exit {code}"),
                (false, None) => "no exit status".to_owned(),
            },
            self.elapsed.as_millis()
        )
    }

    /// First stderr line that carries a message. `dora`'s eyre report starts
    /// with a bare `[ERROR]` line, so returning the first non-empty line would
    /// show only the tag and hide `cannot connect to coordinator …`.
    pub fn first_error_line(&self) -> Option<&str> {
        self.stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !is_level_only_line(line))
            .or_else(|| {
                self.stderr
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
            })
    }

    /// stdout when the command succeeded, otherwise stderr (falling back to
    /// stdout). Used by the panel's read-only detail panes.
    pub fn body(&self) -> String {
        if self.success() {
            self.stdout.clone()
        } else if !self.stderr.trim().is_empty() {
            self.stderr.clone()
        } else {
            self.stdout.clone()
        }
    }
}

#[derive(Clone, Debug)]
pub struct DoraCli {
    program: PathBuf,
    timeout: Duration,
}

impl DoraCli {
    /// Resolve the executable and use [`DEFAULT_TIMEOUT`] for one-shot commands.
    pub fn discover() -> Result<Self, CliError> {
        Ok(Self::with_program(resolve_binary()?))
    }

    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn run(&self, args: &[&str]) -> Result<CliOutput, CliError> {
        self.run_with_timeout(args, self.timeout)
    }

    /// Run a one-shot command, killing it after `timeout`.
    ///
    /// The child gets its own process group. Killing the group, rather than
    /// only the direct child, closes pipes held by wrapper scripts and helper
    /// processes. Output is collected on detached reader threads into a shared
    /// buffer; after the child is reaped the caller waits at most
    /// [`READER_GRACE`] for EOF, so a descendant that escaped the group cannot
    /// block the UI thread forever.
    pub fn run_with_timeout(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<CliOutput, CliError> {
        let started = Instant::now();
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        command.process_group(0);
        arm_parent_death_signal(&mut command);
        let mut child = spawn_retrying_etxtbsy(&mut command).map_err(|source| CliError::Spawn {
            program: self.program.clone(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            source,
        })?;
        let pgid = child.id();
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let stdout_capture = Arc::new(Capture::new());
        let stderr_capture = Arc::new(Capture::new());
        spawn_capture(stdout, Arc::clone(&stdout_capture));
        spawn_capture(stderr, Arc::clone(&stderr_capture));

        let deadline = started + timeout;
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) => {}
                Err(error) => {
                    terminate_group(pgid, TERMINATE_GRACE);
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CliError::Spawn {
                        program: self.program.clone(),
                        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                        source: error,
                    });
                }
            }
            if Instant::now() >= deadline {
                timed_out = true;
                terminate_group(pgid, TERMINATE_GRACE);
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            thread::sleep(Duration::from_millis(5));
        };
        if !timed_out {
            // The command exited, but a wrapper may have left helpers holding
            // the pipes. Kill the group before waiting for EOF.
            terminate_group(pgid, TERMINATE_GRACE);
        }
        let readers_done = Instant::now() + READER_GRACE;
        wait_for_capture(&stdout_capture, readers_done);
        wait_for_capture(&stderr_capture, readers_done);
        Ok(CliOutput {
            program: self.program.clone(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            status: if timed_out { None } else { status },
            stdout: stdout_capture.take_string(),
            stderr: stderr_capture.take_string(),
            timed_out,
            elapsed: started.elapsed(),
        })
    }

    #[cfg(test)]
    pub fn version(&self) -> Result<CliOutput, CliError> {
        self.run(&["--version"])
    }

    #[cfg(test)]
    pub fn list(&self) -> Result<CliOutput, CliError> {
        self.run(&["list"])
    }

    #[cfg(test)]
    pub fn topic_list(&self) -> Result<CliOutput, CliError> {
        self.run(&["topic", "list"])
    }

    #[cfg(test)]
    pub fn node_list(&self) -> Result<CliOutput, CliError> {
        self.run(&["node", "list"])
    }

    #[cfg(test)]
    pub fn node_info(&self, node: &str) -> Result<CliOutput, CliError> {
        self.run(&["node", "info", node])
    }

    /// Verified argument order: node is positional (`dora param list <NODE>`).
    #[cfg(test)]
    pub fn param_list(&self, node: &str) -> Result<CliOutput, CliError> {
        self.run(&["param", "list", node])
    }

    /// Verified argument order: node then key (`dora param get <NODE> <KEY>`).
    #[cfg(test)]
    pub fn param_get(&self, node: &str, key: &str) -> Result<CliOutput, CliError> {
        self.run(&["param", "get", node, key])
    }

    /// `dora topic echo <topic> --duration 3600`.
    ///
    /// Echo normally streams until Stop, but the bounded duration is a safety
    /// net against an orphan if Studio dies without its shutdown hook.
    pub fn topic_echo_args(topic: &str) -> Vec<String> {
        vec![
            "topic".into(),
            "echo".into(),
            topic.into(),
            "--duration".into(),
            ECHO_DURATION_SECONDS.to_string(),
        ]
    }

    /// `dora topic hz <topic> --window 10 --duration 60`.
    ///
    /// `--duration` is required because Studio always gives the child a pipe,
    /// and the CLI refuses to start the TUI when stdout is not a terminal.
    pub fn topic_hz_args(topic: &str) -> Vec<String> {
        vec![
            "topic".into(),
            "hz".into(),
            topic.into(),
            "--window".into(),
            HZ_WINDOW_SECONDS.to_string(),
            "--duration".into(),
            HZ_DURATION_SECONDS.to_string(),
        ]
    }

    pub fn start_stream(
        &self,
        args: &[String],
        capacity: usize,
    ) -> Result<StreamSession, CliError> {
        StreamSession::start(self, args, capacity)
    }
}

fn program_label(program: &Path) -> String {
    program
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.display().to_string())
}

/// Shared output buffer written by a detached pipe reader.
struct Capture {
    bytes: Mutex<Vec<u8>>,
    done: AtomicBool,
}

impl Capture {
    fn new() -> Self {
        Self {
            bytes: Mutex::new(Vec::new()),
            done: AtomicBool::new(false),
        }
    }

    fn push(&self, chunk: &[u8]) {
        let mut bytes = self
            .bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        bytes.extend_from_slice(chunk);
    }

    fn take_string(&self) -> String {
        let bytes = self
            .bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn spawn_capture(mut reader: impl Read + Send + 'static, capture: Arc<Capture>) {
    thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => capture.push(&buffer[..read]),
            }
        }
        capture.done.store(true, Ordering::Release);
    });
}

fn wait_for_capture(capture: &Capture, deadline: Instant) {
    while !capture.done.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
}

/// Kill a child and every process in its group. The CLI may be a wrapper
/// script (`#!/bin/sh … dora "$@"`); killing only the shell leaves `dora`
/// holding the pipes, and the reader threads never see EOF.
#[cfg(test)]
pub(crate) fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        // The child was spawned with `process_group(0)`, so its pid is the
        // group id. `kill(-pgid)` reaches wrapper scripts and their children.
        let group = child.id() as i32;
        if group > 0 {
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `[ERROR]`, `[WARN]`, `ERROR:` or a bare uppercase level: a tag with no
/// message, which must not become the panel's error banner.
fn is_level_only_line(line: &str) -> bool {
    let trimmed = line
        .trim()
        .trim_matches(|c: char| matches!(c, '[' | ']' | ':' | '-' | ' '));
    matches!(
        trimmed.to_ascii_uppercase().as_str(),
        "TRACE" | "DEBUG" | "INFO" | "WARN" | "WARNING" | "ERROR" | "CRITICAL" | "FATAL"
    )
}

// ---------------------------------------------------------------- streaming --

/// Bounded line ring. The oldest line is dropped when either the line count or
/// the byte budget would overflow, so a camera-sized payload cannot exhaust
/// Studio's memory by staying under the line cap.
#[derive(Debug)]
struct RingBuffer {
    lines: VecDeque<String>,
    capacity: usize,
    max_bytes: usize,
    bytes: usize,
    dropped: u64,
    total: u64,
    revision: u64,
}

impl RingBuffer {
    fn new(capacity: usize, max_bytes: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            capacity: capacity.max(1),
            max_bytes: max_bytes.max(1),
            bytes: 0,
            dropped: 0,
            total: 0,
            revision: 0,
        }
    }

    fn push(&mut self, line: String) {
        self.total += 1;
        let mut line = line;
        // Defensive: the reader already caps lines, but a caller can push any
        // string. Truncate at a character boundary before charging it.
        if line.len() > self.max_bytes {
            line = truncate_bytes(&line, self.max_bytes);
            line.push_str(STREAM_TRUNCATION_MARKER);
        }
        while !self.lines.is_empty()
            && (self.lines.len() >= self.capacity || self.bytes + line.len() > self.max_bytes)
        {
            if let Some(old) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(old.len());
                self.dropped += 1;
            }
        }
        self.bytes += line.len();
        self.lines.push_back(line);
        self.revision += 1;
    }

    fn tail_clipped(&self, max: usize, max_chars: usize) -> Vec<String> {
        let skip = self.lines.len().saturating_sub(max);
        self.lines
            .iter()
            .skip(skip)
            .map(|line| clip_chars(line, max_chars))
            .collect()
    }
}

/// Cut a UTF-8 string at no more than `max` bytes without splitting a char.
fn truncate_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut shortened: String = text.chars().take(max_chars).collect();
        shortened.push('…');
        shortened
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamStats {
    pub len: usize,
    pub capacity: usize,
    /// Bytes currently held by the ring.
    pub bytes: usize,
    /// Lines pushed out by the ring (older than the window).
    pub dropped: u64,
    pub total: u64,
    /// Monotonic counter; the UI only re-reads the buffer when it changes.
    pub revision: u64,
}

/// Process groups of live stream children. `topic echo` has no duration, so a
/// normal Studio shutdown must kill it explicitly; `Drop` alone is skipped by
/// `process::exit` and process crashes.
static LIVE_STREAM_GROUPS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn register_stream_group(pgid: u32) {
    let mut groups = LIVE_STREAM_GROUPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !groups.contains(&pgid) {
        groups.push(pgid);
    }
}

fn unregister_stream_group(pgid: u32) {
    let mut groups = LIVE_STREAM_GROUPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    groups.retain(|group| *group != pgid);
}

/// Ask the whole group to exit, then force it after `grace`.
///
/// A clean SIGTERM gives the CLI a chance to close its coordinator/Zenoh
/// session; SIGKILL immediately would make every Echo/Hz toggle leave a
/// session for the peer to time out.
#[cfg(unix)]
fn terminate_group(pgid: u32, grace: Duration) {
    if pgid == 0 || pgid > i32::MAX as u32 {
        return;
    }
    let group = -(pgid as i32);
    unsafe {
        libc::kill(group, libc::SIGTERM);
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        let alive = unsafe { libc::kill(group, 0) } == 0;
        if !alive {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    unsafe {
        libc::kill(group, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn terminate_group(_pgid: u32, _grace: Duration) {}

/// On Linux, have the kernel signal the child when Studio dies. A detached
/// process group otherwise survives Ctrl-C/SIGTERM sent to the terminal.
#[cfg(target_os = "linux")]
fn arm_parent_death_signal(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn arm_parent_death_signal(_command: &mut Command) {}

/// Kill every live stream. The host calls this on `Event::Shutdown` /
/// main-window close, where panel destructors may never run.
pub fn shutdown_streams() {
    let groups = {
        let mut groups = LIVE_STREAM_GROUPS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *groups)
    };
    for pgid in groups {
        terminate_group(pgid, TERMINATE_GRACE);
    }
}

/// A running streaming command (`topic echo` / `topic hz`).
///
/// Dropping the session kills and reaps the child (and its process group), so
/// the panel's "Stop" and switching to another stream cannot leave orphan CLI
/// processes behind.
pub struct StreamSession {
    program: PathBuf,
    args: Vec<String>,
    child: Option<Child>,
    /// Kept after the direct child exits: a wrapper may have left helpers in
    /// the group holding the pipes.
    pgid: Option<u32>,
    ring: Arc<Mutex<RingBuffer>>,
    started: Instant,
    exit_code: Option<i32>,
}

impl StreamSession {
    fn start(cli: &DoraCli, args: &[String], capacity: usize) -> Result<Self, CliError> {
        let mut command = Command::new(&cli.program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        command.process_group(0);
        arm_parent_death_signal(&mut command);
        let mut child = spawn_retrying_etxtbsy(&mut command).map_err(|source| CliError::Spawn {
            program: cli.program.clone(),
            args: args.to_vec(),
            source,
        })?;
        let pgid = child.id();
        register_stream_group(pgid);
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let ring = Arc::new(Mutex::new(RingBuffer::new(capacity, DEFAULT_RING_BYTES)));
        spawn_line_reader(stdout, Arc::clone(&ring), "");
        spawn_line_reader(stderr, Arc::clone(&ring), "[stderr] ");
        Ok(Self {
            program: cli.program.clone(),
            args: args.to_vec(),
            child: Some(child),
            pgid: Some(pgid),
            ring,
            started: Instant::now(),
            exit_code: None,
        })
    }

    #[cfg(test)]
    pub fn args(&self) -> &[String] {
        &self.args
    }

    pub fn command_line(&self) -> String {
        format!("{} {}", self.program.display(), self.args.join(" "))
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn stats(&self) -> StreamStats {
        let ring = lock_ring(&self.ring);
        StreamStats {
            len: ring.lines.len(),
            capacity: ring.capacity,
            bytes: ring.bytes,
            dropped: ring.dropped,
            total: ring.total,
            revision: ring.revision,
        }
    }

    /// Newest `max` lines, oldest-first. Test-only; the panel uses
    /// [`StreamSession::tail_clipped`] so it never clones full payloads.
    #[cfg(test)]
    pub fn tail(&self, max: usize) -> Vec<String> {
        let ring = lock_ring(&self.ring);
        let skip = ring.lines.len().saturating_sub(max);
        ring.lines.iter().skip(skip).cloned().collect()
    }

    /// Newest lines clipped to `max_chars` while still holding the ring lock,
    /// so a 400-line refresh never clones multi-MB payloads into the UI layer.
    pub fn tail_clipped(&self, max: usize, max_chars: usize) -> Vec<String> {
        lock_ring(&self.ring).tail_clipped(max, max_chars)
    }

    /// Non-blocking liveness/exit check. Reaps the child when it has exited.
    pub fn is_running(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                self.exit_code = status.code();
                self.child = None;
                // The wrapper may have exited while helpers still hold the
                // pipes. Kill the remaining group now; waiting for `Drop`
                // would leave them alive if the panel is only polled.
                self.kill_remaining_group();
                false
            }
            Ok(None) => true,
            Err(_) => {
                self.kill_now();
                false
            }
        }
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    fn kill_remaining_group(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            terminate_group(pgid, TERMINATE_GRACE);
            unregister_stream_group(pgid);
        }
    }

    fn kill_now(&mut self) {
        self.kill_remaining_group();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for StreamSession {
    fn drop(&mut self) {
        // Kill the whole group: a wrapper script may be the direct child while
        // the real `dora topic echo` runs one level below it.
        self.kill_now();
    }
}

fn spawn_line_reader(
    reader: impl Read + Send + 'static,
    ring: Arc<Mutex<RingBuffer>>,
    prefix: &str,
) {
    // `prefix` is promoted to a String so the thread can own it.
    let prefix = prefix.to_owned();
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut line = Vec::new();
        let mut truncated = false;
        loop {
            let buffer = match reader.fill_buf() {
                Ok(buffer) => buffer,
                Err(_) => break,
            };
            if buffer.is_empty() {
                if !line.is_empty() || truncated {
                    push_stream_line(&ring, &prefix, &line, truncated);
                }
                break;
            }
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let take = newline.unwrap_or(buffer.len());
            let room = MAX_STREAM_LINE_BYTES.saturating_sub(line.len());
            if take > room {
                line.extend_from_slice(&buffer[..room]);
                truncated = true;
            } else {
                line.extend_from_slice(&buffer[..take]);
            }
            reader.consume(take + usize::from(newline.is_some()));
            if newline.is_some() {
                push_stream_line(&ring, &prefix, &line, truncated);
                line.clear();
                truncated = false;
            }
        }
    });
}

fn push_stream_line(ring: &Arc<Mutex<RingBuffer>>, prefix: &str, line: &[u8], truncated: bool) {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end_matches('\r');
    if text.is_empty() && !truncated {
        return;
    }
    let mut rendered = format!("{prefix}{text}");
    if truncated {
        rendered.push_str(STREAM_TRUNCATION_MARKER);
    }
    lock_ring(ring).push(rendered);
}

fn lock_ring(ring: &Arc<Mutex<RingBuffer>>) -> MutexGuard<'_, RingBuffer> {
    ring.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ----------------------------------------------------------- output parsing --

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdKind {
    Node,
    Topic,
    Param,
}

/// Extract identifiers from `topic list` / `node list` / `param list` output.
///
/// Dora's table layouts differ per subcommand, so each kind has its own parser:
///
/// - `topic list` is `Node<TAB>Name<TAB>Subscribers`; a topic id is
///   `node/name`, not the first column. JSON records with separate `node` and
///   `name` fields are joined the same way.
/// - `param list` prints `Parameters for node \`arm\`:` followed by
///   `key = value` rows. Only the key is an id; the heading is not.
/// - `node list` ids are a single token, so the generic table/JSON walk works.
///
/// Unknown shapes yield an empty list; callers show the raw output instead of
/// pretending there are entries.
pub fn parse_ids(stdout: &str, kind: IdKind) -> Vec<String> {
    match kind {
        IdKind::Topic => parse_topic_ids(stdout),
        IdKind::Param => parse_param_ids(stdout),
        IdKind::Node => parse_node_ids(stdout),
    }
}

fn json_documents(stdout: &str) -> Vec<serde_json::Value> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return vec![value];
    }
    // The CLI may also emit one JSON object per line.
    trimmed
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('{') || line.starts_with('['))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect()
}

fn parse_node_ids(stdout: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for value in json_documents(stdout) {
        collect_scalar_ids(&value, &mut ids);
    }
    if ids.is_empty() {
        let mut first_line = true;
        for line in stdout.lines() {
            let cleaned = clean_table_line(line);
            if cleaned.is_empty() {
                continue;
            }
            if first_line {
                first_line = false;
                // Only the header row is skipped. A node legitimately named
                // `status` or `error` must still appear.
                if is_node_header_line(&cleaned) {
                    continue;
                }
            }
            if let Some(id) = node_table_id(line) {
                push_unique(&mut ids, id);
            }
        }
    }
    ids
}

fn collect_scalar_ids(value: &serde_json::Value, ids: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(object) => {
            for key in ["id", "node", "node_id", "node_name", "name"] {
                if let Some(text) = object.get(key).and_then(serde_json::Value::as_str) {
                    if let Some(id) = normalize_id(text) {
                        push_unique(ids, id);
                    }
                }
            }
            for child in object.values() {
                collect_scalar_ids(child, ids);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_scalar_ids(item, ids);
            }
        }
        _ => {}
    }
}

fn node_table_id(line: &str) -> Option<String> {
    let cleaned = clean_table_line(line);
    if cleaned.is_empty() {
        return None;
    }
    let first = cleaned.split_whitespace().next()?;
    if is_prose_prefix(first) || first.starts_with('-') || first.starts_with('[') {
        return None;
    }
    normalize_id(first.trim_end_matches(':'))
}

fn parse_topic_ids(stdout: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for value in json_documents(stdout) {
        collect_topic_json(&value, &mut ids);
    }
    if ids.is_empty() {
        let mut first_line = true;
        for line in stdout.lines() {
            let cleaned = clean_table_line(line);
            if cleaned.is_empty() {
                continue;
            }
            if first_line {
                first_line = false;
                if is_topic_header_line(&cleaned) {
                    continue;
                }
            }
            if let Some(id) = topic_table_id(line) {
                push_unique(&mut ids, id);
            }
        }
    }
    ids
}

fn collect_topic_json(value: &serde_json::Value, ids: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(object) => {
            let node = ["node", "node_id", "node_name"]
                .iter()
                .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str));
            let name = ["name", "output", "output_id", "topic_name"]
                .iter()
                .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str));
            if let (Some(node), Some(name)) = (node, name) {
                if let Some(id) = topic_from_parts(node, name) {
                    push_unique(ids, id);
                }
            }
            // A ready-made `topic`, `id` or `output_id` may already contain
            // `node/name`; accept it only in that shape.
            for key in ["topic", "id", "output_id"] {
                if let Some(text) = object.get(key).and_then(serde_json::Value::as_str) {
                    if let Some(id) = normalize_topic(text) {
                        push_unique(ids, id);
                    }
                }
            }
            for (key, child) in object {
                // `subscribers` contains input mappings such as
                // `counter/message`; they refer to topics but are not outputs
                // of this dataflow and must not appear in the topic picker.
                if key == "subscribers" {
                    continue;
                }
                collect_topic_json(child, ids);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_topic_json(item, ids);
            }
        }
        // Only explicit node/name/topic fields are accepted. A bare string
        // such as a type name (`arrow/uint8`) or a path contains `/` but is
        // not a topic output.
        _ => {}
    }
}

fn topic_table_id(line: &str) -> Option<String> {
    let cleaned = clean_table_line(line);
    if cleaned.is_empty() {
        return None;
    }
    // dora-cli writes `Node\tName\tSubscribers` through `tabwriter`, which
    // renders the tabs as runs of two or more spaces. Split on either a real
    // tab or such a run; a subscriber list (`a/b, c/d`) keeps single spaces
    // inside one column.
    let fields = row_fields(&cleaned);
    let first = *fields.first()?;
    if is_prose_prefix(first) || first.starts_with('-') || first.starts_with('[') {
        return None;
    }
    if let Some(id) = normalize_topic(first) {
        return Some(id);
    }
    if fields.len() >= 2 {
        return topic_from_parts(fields[0], fields[1]);
    }
    None
}

/// Split a table row on tabs or on runs of two or more spaces (what
/// `tabwriter` emits). Falls back to one field when neither is present.
fn table_fields(line: &str) -> Vec<&str> {
    if line.contains('\t') {
        return line
            .split('\t')
            .map(str::trim)
            .filter(|field| !field.is_empty())
            .collect();
    }
    let mut fields = Vec::new();
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            break;
        }
        let bytes = trimmed.as_bytes();
        let mut separator = None;
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b' ' {
                let mut end = index;
                while end < bytes.len() && bytes[end] == b' ' {
                    end += 1;
                }
                if end - index >= 2 {
                    separator = Some((index, end));
                    break;
                }
                index = end;
            } else {
                index += 1;
            }
        }
        match separator {
            Some((start, end)) => {
                fields.push(trimmed[..start].trim());
                rest = &trimmed[end..];
            }
            None => {
                fields.push(trimmed.trim());
                break;
            }
        }
    }
    fields
        .into_iter()
        .filter(|field| !field.is_empty())
        .collect()
}

fn topic_from_parts(node: &str, name: &str) -> Option<String> {
    let node = node.trim().trim_end_matches(':');
    let name = name.trim().trim_end_matches(':');
    if node.is_empty() || name.is_empty() {
        return None;
    }
    normalize_topic(&format!("{node}/{name}"))
}

fn parse_param_ids(stdout: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for value in json_documents(stdout) {
        collect_param_json(&value, &mut ids);
    }
    if ids.is_empty() {
        for line in stdout.lines() {
            let line = line.trim();
            if line.is_empty() || line.to_ascii_lowercase().starts_with("parameters for") {
                continue;
            }
            if let Some((key, _value)) = line.split_once('=') {
                let key = key.trim().trim_end_matches(':');
                if is_param_key(key) {
                    push_unique(&mut ids, key.to_owned());
                }
            }
        }
    }
    ids
}

fn collect_param_json(value: &serde_json::Value, ids: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(key) = object.get("key").and_then(serde_json::Value::as_str) {
                if is_param_key(key) {
                    push_unique(ids, key.to_owned());
                }
                return;
            }
            for field in ["parameters", "params"] {
                if let Some(map) = object.get(field).and_then(serde_json::Value::as_object) {
                    for key in map.keys() {
                        if is_param_key(key) {
                            push_unique(ids, key.clone());
                        }
                    }
                    return;
                }
            }
            // `param list --format json` is a flat map. Values may themselves
            // be objects (`{"pose":{"x":1}}`); the inner keys are not params,
            // so add only this level's keys and never descend into values.
            if !object
                .keys()
                .any(|key| matches!(key.as_str(), "node" | "node_id" | "status" | "error"))
            {
                for key in object.keys() {
                    if is_param_key(key) {
                        push_unique(ids, key.clone());
                    }
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_param_json(item, ids);
            }
        }
        _ => {}
    }
}

fn clean_table_line(line: &str) -> String {
    line.trim_matches(|character: char| {
        character.is_whitespace() || "│|┌┐└┘├┤┬┴┼─".contains(character)
    })
    .to_owned()
}

fn normalize_id(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.len() > 256 || text.chars().any(char::is_whitespace) {
        return None;
    }
    Some(text.to_owned())
}

fn normalize_topic(text: &str) -> Option<String> {
    let id = normalize_id(text)?;
    id.contains('/').then_some(id)
}

fn is_param_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 256
        && !key.chars().any(char::is_whitespace)
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/'))
}

fn row_fields(cleaned: &str) -> Vec<&str> {
    let mut fields = table_fields(cleaned);
    if fields.len() == 1 {
        let words: Vec<&str> = cleaned.split_whitespace().collect();
        if words.len() > 1 {
            fields = words;
        }
    }
    fields
}

fn is_prose_prefix(token: &str) -> bool {
    matches!(token.to_ascii_uppercase().as_str(), "NO" | "NONE")
}

fn is_topic_header_line(line: &str) -> bool {
    let fields = row_fields(line);
    let first = fields
        .first()
        .map(|field| field.to_ascii_uppercase())
        .unwrap_or_default();
    if fields.len() < 2 {
        return matches!(first.as_str(), "TOPIC" | "TOPICS" | "NODE" | "NODES");
    }
    let second = fields[1].to_ascii_uppercase();
    matches!(first.as_str(), "NODE" | "NODES" | "TOPIC" | "TOPICS")
        && matches!(
            second.as_str(),
            "NAME" | "TYPE" | "OUTPUT" | "OUTPUTS" | "SUBSCRIBER" | "SUBSCRIBERS"
        )
}

fn is_node_header_line(line: &str) -> bool {
    let fields = row_fields(line);
    let first = fields
        .first()
        .map(|field| field.to_ascii_uppercase())
        .unwrap_or_default();
    if fields.len() < 2 {
        return matches!(first.as_str(), "NODE" | "NODES" | "ID" | "NAME");
    }
    let second = fields[1].to_ascii_uppercase();
    matches!(first.as_str(), "NODE" | "NODES" | "ID" | "NAME")
        && matches!(
            second.as_str(),
            "STATUS" | "PID" | "CPU" | "MEMORY" | "RESTARTS" | "DATAFLOW" | "UUID" | "STATE"
        )
}

fn push_unique(ids: &mut Vec<String>, id: String) {
    if !ids.contains(&id) {
        ids.push(id);
    }
}

// -------------------------------------------------------------- background --

/// One read-only CLI invocation, executed by [`CliWorker`] off the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    Version,
    List,
    TopicList,
    NodeList,
    NodeInfo(String),
    ParamList(String),
    ParamGet(String, String),
}

impl CliCommand {
    pub fn args(&self) -> Vec<String> {
        match self {
            Self::Version => vec!["--version".into()],
            Self::List => vec!["list".into()],
            Self::TopicList => vec!["topic".into(), "list".into()],
            Self::NodeList => vec!["node".into(), "list".into()],
            Self::NodeInfo(node) => vec!["node".into(), "info".into(), node.clone()],
            Self::ParamList(node) => vec!["param".into(), "list".into(), node.clone()],
            Self::ParamGet(node, key) => {
                vec!["param".into(), "get".into(), node.clone(), key.clone()]
            }
        }
    }

    pub fn label(&self) -> String {
        format!("dora {}", self.args().join(" "))
    }
}

pub struct CliResult {
    pub command: CliCommand,
    pub output: Result<CliOutput, CliError>,
}

/// Serial worker for one-shot CLI calls.
///
/// The Makepad UI thread must never wait on `dora list` (a hung coordinator can
/// take the full timeout, and the old synchronous calls stacked up to ~20 s on
/// first open). One worker per panel keeps commands ordered and bounded: the
/// panel submits and polls, and `sync` stays a few microseconds.
pub struct CliWorker {
    requests: Sender<CliCommand>,
    results: Receiver<CliResult>,
    in_flight: usize,
}

impl CliWorker {
    pub fn new(cli: DoraCli) -> Self {
        let (requests, request_rx) = mpsc::channel::<CliCommand>();
        let (result_tx, results) = mpsc::channel::<CliResult>();
        thread::spawn(move || {
            while let Ok(command) = request_rx.recv() {
                let args = command.args();
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                let output = cli.run(&refs);
                if result_tx.send(CliResult { command, output }).is_err() {
                    break;
                }
            }
        });
        Self {
            requests,
            results,
            in_flight: 0,
        }
    }

    /// Queue a command. Returns false when the worker thread has gone away.
    pub fn submit(&mut self, command: CliCommand) -> bool {
        if self.requests.send(command).is_ok() {
            self.in_flight += 1;
            true
        } else {
            false
        }
    }

    pub fn try_recv(&mut self) -> Option<CliResult> {
        match self.results.try_recv() {
            Ok(result) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                Some(result)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.in_flight = 0;
                None
            }
        }
    }

    pub fn pending(&self) -> usize {
        self.in_flight
    }
}

/// Retry `Command::spawn()` briefly on Linux `ETXTBSY` (errno 26) caused by
/// concurrent threads holding inherited write FDs across `fork`/`exec`.
fn spawn_retrying_etxtbsy(command: &mut Command) -> io::Result<Child> {
    let mut attempt = 0u32;
    loop {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(err) if err.raw_os_error() == Some(26) && attempt < 10 => {
                attempt += 1;
                thread::sleep(Duration::from_millis(2u64 << attempt.min(5)));
            }
            Err(err) => return Err(err),
        }
    }
}

// -------------------------------------------------------------------- tests --

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn fake_cli_named(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        let tmp_path = dir.join(format!(".{name}.tmp"));
        {
            let mut file = fs::File::create(&tmp_path).unwrap();
            file.write_all(format!("#!/bin/sh\n{body}\n").as_bytes()).unwrap();
            file.sync_all().unwrap();
            file.set_permissions(fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::rename(&tmp_path, &path).unwrap();
        path
    }

    fn fake_cli(dir: &Path, body: &str) -> PathBuf {
        fake_cli_named(dir, "fake-dora", body)
    }

    fn wait_until(mut condition: impl FnMut() -> bool, timeout: Duration, message: &str) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if condition() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {message}");
    }

    fn process_alive(pid: &str) -> bool {
        Command::new("kill")
            .args(["-0", pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    #[test]
    fn resolution_prefers_the_env_override_and_falls_back_to_path() {
        let temp = tempfile::tempdir().unwrap();
        let path_dir = temp.path().join("bin");
        fs::create_dir_all(&path_dir).unwrap();
        let from_env = fake_cli(&temp.path(), "exit 0");
        let from_path = fake_cli_named(&path_dir, "dora", "exit 0");
        let path_var = std::ffi::OsString::from(path_dir.as_os_str());

        assert_eq!(
            resolve_binary_from(Some(from_env.as_os_str()), Some(&path_var)).unwrap(),
            from_env
        );
        assert_eq!(
            resolve_binary_from(None, Some(&path_var)).unwrap(),
            from_path
        );

        let missing = temp.path().join("nope").into_os_string();
        let error = resolve_binary_from(Some(&missing), Some(&path_var)).unwrap_err();
        assert!(format!("{error}").contains(BIN_ENV), "{error}");
        let error = resolve_binary_from(None, Some(std::ffi::OsStr::new(""))).unwrap_err();
        assert!(format!("{error}").contains("not found"), "{error}");
    }

    #[test]
    fn one_shot_commands_use_the_verified_argument_shapes() {
        let temp = tempfile::tempdir().unwrap();
        // Echo every argument, one per line, so repeated invocations can be
        // checked against the exact argv the adapter builds.
        let binary = fake_cli(
            temp.path(),
            "for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done",
        );
        let cli = DoraCli::with_program(&binary);
        for (output, expected) in [
            (cli.version().unwrap(), vec!["--version"]),
            (cli.list().unwrap(), vec!["list"]),
            (cli.topic_list().unwrap(), vec!["topic", "list"]),
            (cli.node_list().unwrap(), vec!["node", "list"]),
            (cli.node_info("arm").unwrap(), vec!["node", "info", "arm"]),
            (cli.param_list("arm").unwrap(), vec!["param", "list", "arm"]),
            (
                cli.param_get("arm", "speed").unwrap(),
                vec!["param", "get", "arm", "speed"],
            ),
        ] {
            let actual: Vec<_> = output.stdout.lines().collect();
            assert_eq!(actual, expected, "argv mismatch for {}", output.summary());
        }
    }

    #[test]
    fn arguments_with_spaces_and_shell_characters_are_not_split() {
        let temp = tempfile::tempdir().unwrap();
        let binary = fake_cli(
            temp.path(),
            "for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done",
        );
        let cli = DoraCli::with_program(&binary);
        let output = cli
            .param_get("node with space", "key; echo injected")
            .unwrap();
        let actual: Vec<_> = output.stdout.lines().collect();
        assert_eq!(
            actual,
            ["param", "get", "node with space", "key; echo injected"]
        );
        assert!(!output.stdout.contains("\ninjected"));
    }

    #[test]
    fn one_shot_captures_status_and_stderr() {
        let temp = tempfile::tempdir().unwrap();
        let binary = fake_cli(
            temp.path(),
            "echo working; echo 'coordinator refused' >&2; exit 3",
        );
        let cli = DoraCli::with_program(&binary);
        let output = cli.list().unwrap();
        assert_eq!(output.status, Some(3));
        assert!(!output.success());
        assert_eq!(output.stdout.trim(), "working");
        assert_eq!(output.first_error_line(), Some("coordinator refused"));
    }

    #[test]
    fn one_shot_honours_the_timeout_and_kills_the_child() {
        let temp = tempfile::tempdir().unwrap();
        let pid_file = temp.path().join("pid");
        // `exec` makes the shell replace itself, so the pid written here is the
        // process the adapter must kill.
        let binary = fake_cli(
            temp.path(),
            &format!("echo $$ > '{}'; exec sleep 30", pid_file.display()),
        );
        let cli = DoraCli::with_program(&binary);
        let started = Instant::now();
        let output = cli
            .run_with_timeout(&["list"], Duration::from_secs(5))
            .unwrap();
        assert!(output.timed_out);
        assert_eq!(output.status, None);
        assert!(started.elapsed() < Duration::from_secs(7));
        let pid = fs::read_to_string(&pid_file).unwrap_or_else(|error| {
            panic!(
                "fake CLI did not write its pid: {error}; stderr={:?}",
                output.stderr
            )
        });
        wait_until(
            || !process_alive(pid.trim()),
            Duration::from_secs(3),
            "timed-out child to be killed",
        );
    }

    #[test]
    fn streaming_reads_lines_into_a_bounded_ring() {
        let temp = tempfile::tempdir().unwrap();
        let binary = fake_cli(
            temp.path(),
            "i=1\nwhile [ $i -le 20 ]; do echo \"line $i\"; i=$((i+1)); done\nexec sleep 30",
        );
        let cli = DoraCli::with_program(&binary);
        let session = cli
            .start_stream(&["topic".into(), "echo".into(), "arm/out".into()], 5)
            .unwrap();
        wait_until(
            || session.stats().total >= 20,
            Duration::from_secs(5),
            "20 streamed lines",
        );
        let stats = session.stats();
        assert_eq!(stats.capacity, 5);
        assert_eq!(stats.len, 5);
        assert_eq!(stats.total, 20);
        assert_eq!(stats.dropped, 15);
        assert_eq!(
            session.tail(5),
            ["line 16", "line 17", "line 18", "line 19", "line 20"]
        );
        assert_eq!(session.tail(2), ["line 19", "line 20"]);
    }

    #[test]
    fn dropping_a_stream_kills_the_child() {
        let temp = tempfile::tempdir().unwrap();
        let pid_file = temp.path().join("stream-pid");
        let binary = fake_cli(
            temp.path(),
            &format!("echo $$ > '{}'; exec sleep 30", pid_file.display()),
        );
        let cli = DoraCli::with_program(&binary);
        let session = cli
            .start_stream(&DoraCli::topic_echo_args("arm/out"), DEFAULT_RING_LINES)
            .unwrap();
        assert_eq!(
            session.args(),
            ["topic", "echo", "arm/out", "--duration", "3600"]
        );
        wait_until(
            || pid_file.exists(),
            Duration::from_secs(5),
            "stream child pid",
        );
        let pid = fs::read_to_string(&pid_file).unwrap();
        assert!(process_alive(pid.trim()));
        drop(session);
        wait_until(
            || !process_alive(pid.trim()),
            Duration::from_secs(3),
            "stream child to be killed on drop",
        );
    }

    #[test]
    fn hz_arguments_include_the_non_tty_duration() {
        assert_eq!(
            DoraCli::topic_hz_args("arm/out"),
            [
                "topic",
                "hz",
                "arm/out",
                "--window",
                "10",
                "--duration",
                "60"
            ]
        );
        assert_eq!(
            DoraCli::topic_echo_args("arm/out"),
            ["topic", "echo", "arm/out", "--duration", "3600"]
        );
    }

    #[test]
    fn parses_table_and_json_ids_without_duplicates() {
        let table = "\
TOPIC                 TYPE
arm/out               Float32
camera/image          Image
arm/out               Float32
";
        assert_eq!(parse_ids(table, IdKind::Topic), ["arm/out", "camera/image"]);
        assert!(parse_ids(table, IdKind::Node).contains(&"arm/out".to_owned()));
        assert_eq!(
            parse_ids("arm\ncamera\narm\n", IdKind::Node),
            ["arm", "camera"]
        );

        let json = r#"[{"id":"arm","status":"running"},{"node_id":"camera"}]"#;
        assert_eq!(parse_ids(json, IdKind::Node), ["arm", "camera"]);
        let json = r#"{"topics":[{"output_id":"arm/out"},{"id":"cam/image"}]}"#;
        assert_eq!(parse_ids(json, IdKind::Topic), ["arm/out", "cam/image"]);
        assert!(parse_ids("No topics found", IdKind::Topic).is_empty());
    }

    #[test]
    fn parses_real_topic_list_node_name_columns() {
        // dora-cli 1.0.x: `Node<TAB>Name<TAB>Subscribers`.
        let table = "NODE\tNAME\tSUBSCRIBERS\narm\tout\t2\ncamera\timage\t1\n";
        assert_eq!(parse_ids(table, IdKind::Topic), ["arm/out", "camera/image"]);

        // `tabwriter` renders the tabs as 2+ spaces, which is what a user
        // actually captures from `dora topic list`.
        let table =
            "Node      Name    Subscribers\narm       out     counter/message\ncamera    image\n";
        assert_eq!(parse_ids(table, IdKind::Topic), ["arm/out", "camera/image"]);

        // Data ids that look like header words are valid after the first row.
        let table = "Node    Name     Subscribers\narm     status   ui/status\nerror   error\n";
        assert_eq!(
            parse_ids(table, IdKind::Topic),
            ["arm/status", "error/error"]
        );
        assert_eq!(
            parse_ids(
                "NODE STATUS PID\nstatus Running 1\nerror Failed 2\n",
                IdKind::Node
            ),
            ["status", "error"]
        );

        // Single-space fallback: join only when the third column is the
        // subscriber count, so a `topic type` table is not mangled.
        let table = "Node Name Subscribers\narm out 2\n";
        assert_eq!(parse_ids(table, IdKind::Topic), ["arm/out"]);
        let table = "TOPIC TYPE\narm/out Float32\ncamera/image Image\n";
        assert_eq!(parse_ids(table, IdKind::Topic), ["arm/out", "camera/image"]);

        // JSON keeps node and name separate.
        let json = r#"[{"node":"arm","name":"out"},{"node_id":"camera","output_id":"image"}]"#;
        assert_eq!(parse_ids(json, IdKind::Topic), ["arm/out", "camera/image"]);
        // JSON-lines output (one object per line).
        let json =
            "{\"node\":\"arm\",\"name\":\"out\"}\n{\"node\":\"camera\",\"name\":\"image\"}\n";
        assert_eq!(parse_ids(json, IdKind::Topic), ["arm/out", "camera/image"]);
    }

    #[test]
    fn parses_param_list_without_the_heading() {
        let table = "Parameters for node `arm`:\n  speed = 1.5\n  mode = auto\n";
        assert_eq!(parse_ids(table, IdKind::Param), ["speed", "mode"]);

        // serde_json's default map sorts keys, so compare as a set here.
        let json = r#"{"parameters":{"speed":1.5,"mode":"auto"}}"#;
        let mut keys = parse_ids(json, IdKind::Param);
        keys.sort();
        assert_eq!(keys, ["mode", "speed"]);
        let json = r#"[{"key":"speed","value":1.5},{"key":"mode","value":"auto"}]"#;
        assert_eq!(parse_ids(json, IdKind::Param), ["speed", "mode"]);

        // Nested values are values, not extra params.
        let json = r#"{"pose":{"x":1,"y":2},"speed":1.5}"#;
        let mut keys = parse_ids(json, IdKind::Param);
        keys.sort();
        assert_eq!(keys, ["pose", "speed"]);
    }

    #[test]
    fn topic_json_does_not_treat_arbitrary_slash_strings_as_topics() {
        let json = r#"{"node":"arm","name":"out","type":"arrow/uint8","path":"/tmp/x"}"#;
        assert_eq!(parse_ids(json, IdKind::Topic), ["arm/out"]);
    }

    #[test]
    fn error_banner_skips_a_bare_level_tag() {
        let output = CliOutput {
            program: PathBuf::from("dora"),
            args: vec!["list".into()],
            status: Some(1),
            stdout: String::new(),
            stderr: "[ERROR]\ncannot connect to coordinator at 127.0.0.1:6013\n".to_owned(),
            timed_out: false,
            elapsed: Duration::from_millis(1),
        };
        assert_eq!(
            output.first_error_line(),
            Some("cannot connect to coordinator at 127.0.0.1:6013")
        );
    }

    #[test]
    fn stream_truncates_oversized_lines_before_storing_them() {
        let temp = tempfile::tempdir().unwrap();
        let binary = fake_cli(
            temp.path(),
            "head -c 20000 /dev/zero | tr '\\000' a; echo; exec sleep 30",
        );
        let cli = DoraCli::with_program(&binary);
        let session = cli
            .start_stream(
                &DoraCli::topic_echo_args("camera/image"),
                DEFAULT_RING_LINES,
            )
            .unwrap();
        wait_until(
            || session.stats().total >= 1,
            Duration::from_secs(5),
            "one oversized line",
        );
        let lines = session.tail(1);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains(STREAM_TRUNCATION_MARKER),
            "line was not marked truncated: {}",
            lines[0].len()
        );
        assert!(
            lines[0].len() <= MAX_STREAM_LINE_BYTES + STREAM_TRUNCATION_MARKER.len() + 8,
            "line kept {} bytes",
            lines[0].len()
        );
        let stats = session.stats();
        assert!(stats.bytes <= DEFAULT_RING_BYTES);
    }

    #[test]
    fn ring_enforces_the_byte_budget_not_only_the_line_count() {
        let mut ring = RingBuffer::new(5_000, 1_000);
        for _ in 0..100 {
            ring.push("x".repeat(400));
        }
        assert!(ring.bytes <= 1_000, "ring kept {} bytes", ring.bytes);
        assert_eq!(ring.lines.len(), 2);
        assert_eq!(ring.dropped, 98);
    }

    #[test]
    fn kill_tree_reaches_a_wrapper_scripts_grandchildren() {
        let temp = tempfile::tempdir().unwrap();
        let first_pid = temp.path().join("first-pid");
        let second_pid = temp.path().join("second-pid");
        // The direct child is a wrapper shell; the two `sleep` processes are
        // grandchildren that inherit the pipes. Killing only the wrapper would
        // leave them running and block the reader join.
        let binary = fake_cli(
            temp.path(),
            &format!(
                "sleep 30 & echo $! > \"{}\"; sleep 30 & echo $! > \"{}\"; wait",
                first_pid.display(),
                second_pid.display()
            ),
        );
        let mut command = Command::new(&binary);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        command.process_group(0);
        let mut child = spawn_retrying_etxtbsy(&mut command).unwrap();
        wait_until(
            || first_pid.exists() && second_pid.exists(),
            Duration::from_secs(5),
            "wrapper grandchildren",
        );
        let pids = [
            fs::read_to_string(&first_pid).unwrap(),
            fs::read_to_string(&second_pid).unwrap(),
        ];
        for pid in &pids {
            assert!(process_alive(pid.trim()), "grandchild {pid} is not running");
        }
        kill_tree(&mut child);
        for pid in &pids {
            wait_until(
                || !process_alive(pid.trim()),
                Duration::from_secs(3),
                "wrapper grandchild to be killed by kill_tree",
            );
        }
    }

    #[test]
    fn dropping_a_stream_kills_a_wrapper_scripts_grandchildren() {
        let temp = tempfile::tempdir().unwrap();
        let first_pid = temp.path().join("stream-first-pid");
        let second_pid = temp.path().join("stream-second-pid");
        let binary = fake_cli(
            temp.path(),
            &format!(
                "sleep 30 & echo $! > \"{}\"; sleep 30 & echo $! > \"{}\"; wait",
                first_pid.display(),
                second_pid.display()
            ),
        );
        let cli = DoraCli::with_program(&binary);
        let session = cli
            .start_stream(&DoraCli::topic_echo_args("arm/out"), DEFAULT_RING_LINES)
            .unwrap();
        wait_until(
            || first_pid.exists() && second_pid.exists(),
            Duration::from_secs(5),
            "wrapper grandchildren",
        );
        let first = fs::read_to_string(&first_pid).unwrap();
        let second = fs::read_to_string(&second_pid).unwrap();
        drop(session);
        for pid in [first.trim(), second.trim()] {
            wait_until(
                || !process_alive(pid),
                Duration::from_secs(3),
                "stream grandchild to be killed on drop",
            );
        }
    }

    #[test]
    fn a_stream_reaps_helpers_after_the_direct_child_exits() {
        let temp = tempfile::tempdir().unwrap();
        let helper_pid = temp.path().join("helper-pid");
        // The direct child (the wrapper shell) exits immediately; the helper
        // inherits stdout/stderr and would otherwise keep the reader threads
        // blocked forever. `is_running` must kill the remaining group.
        let binary = fake_cli(
            temp.path(),
            &format!("sleep 30 & echo $! > \"{}\"; exit 0", helper_pid.display()),
        );
        let cli = DoraCli::with_program(&binary);
        let mut session = cli
            .start_stream(&DoraCli::topic_echo_args("arm/out"), DEFAULT_RING_LINES)
            .unwrap();
        wait_until(
            || helper_pid.exists(),
            Duration::from_secs(5),
            "helper pid file",
        );
        let helper = fs::read_to_string(&helper_pid).unwrap();
        wait_until(
            || !session.is_running(),
            Duration::from_secs(5),
            "direct child to exit",
        );
        wait_until(
            || !process_alive(helper.trim()),
            Duration::from_secs(3),
            "helper to be killed after the direct child exits",
        );
    }

    fn fixture_path(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    fn fixture(name: &str) -> String {
        fs::read_to_string(fixture_path(name)).expect("fixture is readable")
    }

    #[test]
    fn one_shot_cleanup_kills_helpers_after_a_successful_exit() {
        let temp = tempfile::tempdir().unwrap();
        let helper_pid = temp.path().join("one-shot-helper-pid");
        // The wrapper exits 0 but leaves a helper holding stdout. Without a
        // group cleanup on the success path the helper survives and the
        // reader wait burns the full READER_GRACE.
        let binary = fake_cli(
            temp.path(),
            &format!("sleep 30 & echo $! > \"{}\"; exit 0", helper_pid.display()),
        );
        let cli = DoraCli::with_program(&binary);
        let output = cli.run(&["list"]).unwrap();
        assert!(output.success());
        let pid = fs::read_to_string(&helper_pid).unwrap();
        wait_until(
            || !process_alive(pid.trim()),
            Duration::from_secs(3),
            "one-shot helper to be killed",
        );
    }

    #[test]
    fn stream_ingests_captured_echo_and_hz_output() {
        let temp = tempfile::tempdir().unwrap();
        for (name, expected_lines) in [("topic-echo.txt", 5usize), ("topic-hz.txt", 3usize)] {
            let path = fixture_path(name);
            let binary = fake_cli(temp.path(), &format!("cat '{}'; exit 0", path.display()));
            let cli = DoraCli::with_program(&binary);
            let mut session = cli
                .start_stream(
                    &DoraCli::topic_echo_args("sender/message"),
                    DEFAULT_RING_LINES,
                )
                .unwrap();
            wait_until(
                || session.stats().total >= expected_lines as u64,
                Duration::from_secs(5),
                name,
            );
            let lines = session.tail(expected_lines);
            assert!(
                lines.iter().any(|line| line.contains("sender/message")),
                "{name} did not reach the stream ring: {lines:?}"
            );
            wait_until(
                || !session.is_running(),
                Duration::from_secs(5),
                "captured stream to exit",
            );
        }
    }

    #[test]
    fn parses_captured_dora_cli_output() {
        // Captured from dora-cli 1.1.0 against a real coordinator; see
        // tests/fixtures/PROVENANCE.md.
        assert_eq!(
            parse_ids(&fixture("topic-list.txt"), IdKind::Topic),
            ["sender/message"]
        );
        assert_eq!(
            parse_ids(&fixture("topic-list.jsonl"), IdKind::Topic),
            ["sender/message"],
            "subscriber mappings must not become topics"
        );
        assert_eq!(
            parse_ids(&fixture("node-list.txt"), IdKind::Node),
            ["counter", "sender"]
        );
        assert_eq!(
            parse_ids(&fixture("node-list.jsonl"), IdKind::Node),
            ["counter", "sender"]
        );
        assert_eq!(
            parse_ids(&fixture("param-list.txt"), IdKind::Param),
            ["mode", "speed"]
        );
        assert_eq!(
            parse_ids(&fixture("param-list.json"), IdKind::Param),
            ["mode", "speed"]
        );
    }

    #[test]
    fn background_worker_runs_commands_in_order() {
        let temp = tempfile::tempdir().unwrap();
        let binary = fake_cli(
            temp.path(),
            "for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done",
        );
        let mut worker = CliWorker::new(DoraCli::with_program(&binary));
        assert!(worker.submit(CliCommand::Version));
        assert!(worker.submit(CliCommand::TopicList));
        assert_eq!(worker.pending(), 2);

        let mut results = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while results.len() < 2 && Instant::now() < deadline {
            while let Some(result) = worker.try_recv() {
                results.push(result);
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].command, CliCommand::Version);
        assert_eq!(
            results[0]
                .output
                .as_ref()
                .unwrap()
                .stdout
                .lines()
                .collect::<Vec<_>>(),
            ["--version"]
        );
        assert_eq!(results[1].command, CliCommand::TopicList);
        assert_eq!(
            results[1]
                .output
                .as_ref()
                .unwrap()
                .stdout
                .lines()
                .collect::<Vec<_>>(),
            ["topic", "list"]
        );
        assert_eq!(worker.pending(), 0);
    }
}
