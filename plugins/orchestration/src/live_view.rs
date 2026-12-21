//! The capture page's Rerun live view: cameras, joints, recorder metrics and
//! the gate phase on a `capture_utc` timeline, in a viewer opened with Dviz's
//! launcher. It runs on its own thread with its own subscriptions on a clone
//! of the telemetry session, so thumbnails and recording never wait for it.

// Without Rerun only the status reaches the page; the helpers feed the logger.
#![cfg_attr(not(feature = "rerun"), allow(dead_code))]

use dorobot_studio_core::arp_backend::JointGroup;
use std::{
    collections::VecDeque,
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
    time::{Duration, Instant},
};

#[cfg(feature = "rerun")]
use crate::connection::valid_key_id;
#[cfg(feature = "rerun")]
use dorobot_plugin_dviz::{connect_viewer, ViewerOptions};
#[cfg(feature = "rerun")]
use dorobot_studio_core::{
    guided_session::{
        action_joint_topic, joint_state_topic, preview_capture_utc_ns, preview_topic,
        recorder_status_topic, JointTelemetry, RecorderState, RecorderStatus,
    },
    robot_state::{parse_robot_state, robot_state_topic, GatePhase, RobotStateMsg},
};
#[cfg(feature = "rerun")]
use std::{
    panic::{self, AssertUnwindSafe},
    sync::mpsc::{self, RecvTimeoutError, SyncSender},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};
#[cfg(feature = "rerun")]
use zenoh::{pubsub::Subscriber, sample::Sample, Wait};

/// How long a latency sample counts towards the p95.
pub const LATENCY_WINDOW: Duration = Duration::from_secs(10);
/// The Rerun timeline every entity is logged on.
#[cfg(feature = "rerun")]
const TIMELINE: &str = "capture_utc";
#[cfg(not(feature = "rerun"))]
const NO_RERUN: &str = "This build does not include Rerun";

/// What the live view shows and where it reads it from.
#[derive(Clone, Debug)]
pub struct LiveViewConfig {
    pub device_id: String,
    /// The gate's robot ID, for `gate/phase`; empty when there is no gate.
    pub robot_id: String,
    /// The robot's joints, for samples that do not name theirs.
    pub joint_names: Vec<String>,
    pub control_groups: Vec<JointGroup>,
    /// The cameras shown; previews from other cameras are left out.
    pub cameras: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JointKind {
    /// `telemetry/joint_state`: where the joint is.
    State,
    /// `telemetry/action_joint`: where it was told to go.
    Action,
}

/// The joint's declared control group; otherwise its name up to the first
/// `_`, or `all` when there is none.
pub fn joint_group_of(joint: &str, groups: &[JointGroup]) -> String {
    if let Some(group) = groups
        .iter()
        .find(|group| group.joints.iter().any(|name| name == joint))
    {
        return group.name.clone();
    }
    match joint.split_once('_') {
        Some((prefix, _)) if !prefix.is_empty() => prefix.to_string(),
        _ => "all".to_string(),
    }
}

pub fn joint_entity(group: &str, joint: &str, kind: JointKind) -> String {
    let kind = match kind {
        JointKind::State => "state",
        JointKind::Action => "action",
    };
    format!("joints/{group}/{joint}/{kind}")
}

/// Capture-to-Rerun latency samples (ms) of the last `LATENCY_WINDOW`.
#[derive(Debug, Default)]
pub struct LatencyWindow {
    samples: VecDeque<(Instant, f64)>,
}

impl LatencyWindow {
    /// Adds a sample and drops those pushed `LATENCY_WINDOW` or more before `now`.
    pub fn push(&mut self, ms: f64, now: Instant) {
        self.expire(now);
        self.samples.push_back((now, ms));
    }

    /// Drops the samples pushed `LATENCY_WINDOW` or more before `now`, so a
    /// stall empties the window instead of freezing its p95.
    pub fn expire(&mut self, now: Instant) {
        // An early `now` has nothing old enough to drop.
        let Some(cutoff) = now.checked_sub(LATENCY_WINDOW) else {
            return;
        };
        while self.samples.front().is_some_and(|(at, _)| *at <= cutoff) {
            self.samples.pop_front();
        }
    }

    /// The nearest-rank 95th percentile; `None` without samples.
    pub fn p95(&self) -> Option<f64> {
        let mut values: Vec<f64> = self.samples.iter().map(|(_, ms)| *ms).collect();
        values.sort_by(f64::total_cmp);
        let rank = (values.len() * 95).div_ceil(100);
        values.get(rank.checked_sub(1)?).copied()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LiveViewStatus {
    Starting,
    Running {
        viewer: String,
        latency_p95_ms: Option<f64>,
    },
    Failed(String),
}

/// The capture page's status line, worded as Dviz's 3D window line.
impl LiveViewStatus {
    pub fn localized(&self, language: dorobot_studio_core::i18n::Language) -> String {
        use dorobot_studio_core::i18n::Language;
        if language == Language::English {
            return self.to_string();
        }
        match self {
            LiveViewStatus::Starting => "实时视图 · 正在启动 Rerun…".into(),
            LiveViewStatus::Running {
                viewer,
                latency_p95_ms: Some(ms),
            } => format!("实时视图 · {viewer} · P95 延迟 {ms:.0} ms"),
            LiveViewStatus::Running {
                viewer,
                latency_p95_ms: None,
            } => format!("实时视图 · {viewer} · 等待遥测数据"),
            LiveViewStatus::Failed(error) => format!("实时视图：{error}"),
        }
    }
}

impl fmt::Display for LiveViewStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiveViewStatus::Starting => write!(f, "Live view · starting Rerun…"),
            LiveViewStatus::Running {
                viewer,
                latency_p95_ms: Some(ms),
            } => write!(f, "Live view · {viewer} · latency p95 {ms:.0} ms"),
            LiveViewStatus::Running {
                viewer,
                latency_p95_ms: None,
            } => write!(f, "Live view · {viewer} · waiting for telemetry"),
            LiveViewStatus::Failed(error) => write!(f, "Live view: {error}"),
        }
    }
}

/// Writes the capture telemetry into a Rerun recording (spec 7.6's entity
/// table). Every entity is on the `capture_utc` timeline: at the message's
/// capture time where it carries one, else at the time Studio received it.
#[cfg(feature = "rerun")]
pub struct LiveViewLogger {
    rec: rerun::RecordingStream,
    joint_names: Vec<String>,
    control_groups: Vec<JointGroup>,
    cameras: Vec<String>,
    latency: LatencyWindow,
    /// The phase last written to `gate/phase`.
    phase: Option<GatePhase>,
    /// The episode last marked as started on `recorder/episode`.
    recording: Option<String>,
}

#[cfg(feature = "rerun")]
impl LiveViewLogger {
    pub fn new(rec: rerun::RecordingStream, config: &LiveViewConfig) -> Self {
        Self {
            rec,
            joint_names: config.joint_names.clone(),
            control_groups: config.control_groups.clone(),
            cameras: config.cameras.clone(),
            latency: LatencyWindow::default(),
            phase: None,
            recording: None,
        }
    }

    /// `cameras/<camera>`, at the capture time stamped in the JPEG, with
    /// its latency; a camera the config does not list is left out.
    pub fn log_camera(
        &mut self,
        camera: &str,
        jpeg: &[u8],
        recv_utc_ns: u64,
    ) -> Result<(), String> {
        if !self.cameras.iter().any(|name| name == camera) {
            return Ok(());
        }
        let capture_utc_ns = preview_capture_utc_ns(jpeg);
        self.at(capture_utc_ns.unwrap_or(recv_utc_ns));
        let image = rerun::EncodedImage::new(jpeg.to_vec())
            .with_media_type(rerun::components::MediaType::jpeg());
        self.log(&format!("cameras/{camera}"), &image)?;
        match capture_utc_ns {
            Some(capture_utc_ns) => self.log_latency(
                &format!("latency/cameras/{camera}_ms"),
                capture_utc_ns,
                recv_utc_ns,
            ),
            None => Ok(()),
        }
    }

    /// One scalar per joint under its group, with the sample's latency.
    /// Positions are named by the sample, or by the config when the sample
    /// names none and the counts match; anything else is refused.
    pub fn log_joints(
        &mut self,
        kind: JointKind,
        msg: &JointTelemetry,
        recv_utc_ns: u64,
    ) -> Result<(), String> {
        let names = if msg.joint_names.is_empty() {
            &self.joint_names
        } else {
            &msg.joint_names
        };
        if names.len() != msg.positions.len() {
            return Err(format!(
                "{} joint positions for {} joint names",
                msg.positions.len(),
                names.len()
            ));
        }
        self.at(msg.capture_utc_ns);
        for (joint, position) in names.iter().zip(&msg.positions) {
            let group = joint_group_of(joint, &self.control_groups);
            self.log(
                &joint_entity(&group, joint, kind),
                &rerun::Scalars::single(*position),
            )?;
        }
        let latency = match kind {
            JointKind::State => "latency/joint_state_ms",
            JointKind::Action => "latency/action_joint_ms",
        };
        self.log_latency(latency, msg.capture_utc_ns, recv_utc_ns)
    }

    /// The recorder's sync metrics, and `episode start/end <uuid>` on
    /// `recorder/episode` as it enters and leaves `RECORDING`.
    pub fn log_recorder(
        &mut self,
        status: &RecorderStatus,
        recv_utc_ns: u64,
    ) -> Result<(), String> {
        self.at(recv_utc_ns);
        self.log(
            "recorder/max_skew_ms",
            &rerun::Scalars::single(status.max_skew_ms),
        )?;
        self.log(
            "recorder/dropped_frames",
            &rerun::Scalars::single(status.dropped_frames as f64),
        )?;
        let recording =
            (status.state == RecorderState::Recording).then_some(status.episode_uuid.as_str());
        if self.recording.as_deref() != recording {
            if let Some(ended) = self.recording.take() {
                self.log(
                    "recorder/episode",
                    &rerun::TextLog::new(format!("episode end {ended}")),
                )?;
            }
            if let Some(started) = recording {
                self.log(
                    "recorder/episode",
                    &rerun::TextLog::new(format!("episode start {started}")),
                )?;
                self.recording = Some(started.to_string());
            }
        }
        Ok(())
    }

    /// `gate/phase` when the gate's teleop phase changes.
    pub fn log_gate(&mut self, state: &RobotStateMsg, recv_utc_ns: u64) -> Result<(), String> {
        if self.phase == Some(state.phase) {
            return Ok(());
        }
        let phase = match state.phase {
            GatePhase::None => "NONE",
            GatePhase::Approach => "APPROACH",
            GatePhase::Follow => "FOLLOW",
        };
        self.at(recv_utc_ns);
        self.log("gate/phase", &rerun::TextLog::new(phase))?;
        self.phase = Some(state.phase);
        Ok(())
    }

    /// Capture to Rerun over the last `LATENCY_WINDOW`; the viewer's own
    /// rendering is not included.
    pub fn latency_p95_ms(&self) -> Option<f64> {
        self.latency.p95()
    }

    /// Forgets latency samples older than `LATENCY_WINDOW` at `now`; called
    /// before each status refresh, so telemetry that stops reads as none.
    pub fn expire_latency(&mut self, now: Instant) {
        self.latency.expire(now);
    }

    /// Sets the `capture_utc` time for what this thread logs next.
    fn at(&self, utc_ns: u64) {
        self.rec
            .set_timestamp_nanos_since_epoch(TIMELINE, i64::try_from(utc_ns).unwrap_or(i64::MAX));
    }

    fn log_latency(
        &mut self,
        entity: &str,
        capture_utc_ns: u64,
        recv_utc_ns: u64,
    ) -> Result<(), String> {
        // In integers: as f64, nanoseconds since 1970 are only exact to 256 ns.
        let ms = (i128::from(recv_utc_ns) - i128::from(capture_utc_ns)) as f64 / 1e6;
        self.latency.push(ms, Instant::now());
        self.log(entity, &rerun::Scalars::single(ms))
    }

    fn log<AS: ?Sized + rerun::AsComponents>(
        &self,
        entity: &str,
        archetype: &AS,
    ) -> Result<(), String> {
        self.rec
            .log(entity, archetype)
            .map_err(|error| format!("Could not log {entity}: {error}"))
    }
}

/// A running live view. Dropping it, as `stop` does, ends its thread.
pub struct LiveView {
    status: Arc<Mutex<LiveViewStatus>>,
    stop: Arc<AtomicBool>,
}

impl LiveView {
    /// Opens the Rerun viewer and streams the device's telemetry into it,
    /// on a thread of its own; returns at once, `Starting`.
    pub fn start(session: zenoh::Session, config: LiveViewConfig) -> LiveView {
        #[cfg(feature = "rerun")]
        {
            Self::start_with(session, config, ViewerOptions::default())
        }
        #[cfg(not(feature = "rerun"))]
        {
            let _ = (session, config);
            Self::with_status(LiveViewStatus::Failed(NO_RERUN.into()))
        }
    }

    /// `start` with another viewer executable or port; for tests.
    #[cfg(feature = "rerun")]
    pub(crate) fn start_with(
        session: zenoh::Session,
        config: LiveViewConfig,
        options: ViewerOptions,
    ) -> LiveView {
        let view = Self::with_status(LiveViewStatus::Starting);
        let status = Arc::clone(&view.status);
        let stop = Arc::clone(&view.stop);
        let spawned = thread::Builder::new()
            .name("orchestration-live-view".into())
            .spawn(move || {
                let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                    run(session, &config, &options, &status, &stop)
                }));
                let error = match outcome {
                    Ok(Ok(())) => return,
                    Ok(Err(error)) => error,
                    Err(_) => "The live view stopped unexpectedly".into(),
                };
                set_status(&status, LiveViewStatus::Failed(error));
            });
        if let Err(error) = spawned {
            set_status(
                &view.status,
                LiveViewStatus::Failed(format!("Could not start the live view ({error})")),
            );
        }
        view
    }

    fn with_status(status: LiveViewStatus) -> LiveView {
        LiveView {
            status: Arc::new(Mutex::new(status)),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn status(&self) -> LiveViewStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Ends the live view without waiting for its thread, which stops
    /// within `POLL` (or once a viewer launch under way ends).
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for LiveView {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn set_status(status: &Mutex<LiveViewStatus>, value: LiveViewStatus) {
    *status.lock().unwrap_or_else(PoisonError::into_inner) = value;
}

#[cfg(feature = "rerun")]
const APP_ID: &str = "dorobot-live-view";
/// How often the thread checks for `stop` while no telemetry arrives.
#[cfg(feature = "rerun")]
const POLL: Duration = Duration::from_millis(100);
/// How often the status line's latency is refreshed.
#[cfg(feature = "rerun")]
const STATUS_EVERY: Duration = Duration::from_millis(500);
/// Messages waiting for the logger; more are dropped, never queued without bound.
#[cfg(feature = "rerun")]
const QUEUE: usize = 128;
#[cfg(feature = "rerun")]
const PREVIEW_MAX_BYTES: usize = 256 * 1024;
#[cfg(feature = "rerun")]
const MESSAGE_MAX_BYTES: usize = 64 * 1024;

/// A telemetry message as it arrived, parsed on the live view thread.
#[cfg(feature = "rerun")]
enum Incoming {
    Camera(String, Vec<u8>),
    Joints(JointKind, Vec<u8>),
    Recorder(Vec<u8>),
    Gate(Vec<u8>),
}

/// The live view thread: opens the viewer, then logs until `stop`.
#[cfg(feature = "rerun")]
fn run(
    session: zenoh::Session,
    config: &LiveViewConfig,
    options: &ViewerOptions,
    status: &Mutex<LiveViewStatus>,
    stop: &AtomicBool,
) -> Result<(), String> {
    if !valid_key_id(&config.device_id) {
        return Err("The live view needs a valid device ID".into());
    }
    let (rec, version) = connect_viewer(APP_ID, options)?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let (send, incoming) = mpsc::sync_channel(QUEUE);
    let subscriptions = subscribe(&session, config, &send)?;
    drop(send);
    let mut logger = LiveViewLogger::new(rec, config);
    let viewer = format!("Rerun {version}");
    set_status(
        status,
        LiveViewStatus::Running {
            viewer: viewer.clone(),
            latency_p95_ms: None,
        },
    );
    let mut reported = Instant::now();
    while !stop.load(Ordering::Acquire) {
        match incoming.recv_timeout(POLL) {
            // A malformed message is skipped, as the telemetry link does.
            Ok(message) => {
                let _ = log_incoming(&mut logger, message, utc_now_ns());
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if reported.elapsed() >= STATUS_EVERY {
            reported = Instant::now();
            logger.expire_latency(reported);
            set_status(
                status,
                LiveViewStatus::Running {
                    viewer: viewer.clone(),
                    latency_p95_ms: logger.latency_p95_ms(),
                },
            );
        }
    }
    // The session goes before the stream: dropping a stream flushes it to
    // the viewer, which may take a while.
    drop(subscriptions);
    drop(session);
    drop(logger);
    Ok(())
}

/// Subscriptions of the live view's own, which hand each message to the
/// live view thread without waiting.
#[cfg(feature = "rerun")]
fn subscribe(
    session: &zenoh::Session,
    config: &LiveViewConfig,
    send: &SyncSender<Incoming>,
) -> Result<Vec<Subscriber<()>>, String> {
    let declare = |key: String, read: fn(&Sample) -> Option<Incoming>| {
        let send = send.clone();
        session
            .declare_subscriber(key)
            .callback(move |sample| {
                if let Some(message) = read(&sample) {
                    let _ = send.try_send(message);
                }
            })
            .wait()
            .map_err(|_| "Could not subscribe to the live view telemetry".to_string())
    };
    let device = &config.device_id;
    let mut subscriptions = vec![
        declare(preview_topic(device, "*"), |sample| {
            let camera = sample.key_expr().as_str().rsplit('/').next()?;
            Some(Incoming::Camera(
                camera.into(),
                payload(sample, PREVIEW_MAX_BYTES)?,
            ))
        })?,
        declare(joint_state_topic(device), |sample| {
            Some(Incoming::Joints(
                JointKind::State,
                payload(sample, MESSAGE_MAX_BYTES)?,
            ))
        })?,
        declare(action_joint_topic(device), |sample| {
            Some(Incoming::Joints(
                JointKind::Action,
                payload(sample, MESSAGE_MAX_BYTES)?,
            ))
        })?,
        declare(recorder_status_topic(device), |sample| {
            Some(Incoming::Recorder(payload(sample, MESSAGE_MAX_BYTES)?))
        })?,
    ];
    if valid_key_id(&config.robot_id) {
        subscriptions.push(declare(robot_state_topic(&config.robot_id), |sample| {
            Some(Incoming::Gate(payload(sample, MESSAGE_MAX_BYTES)?))
        })?);
    }
    Ok(subscriptions)
}

#[cfg(feature = "rerun")]
fn payload(sample: &Sample, max_bytes: usize) -> Option<Vec<u8>> {
    (sample.payload().len() <= max_bytes).then(|| sample.payload().to_bytes().into_owned())
}

#[cfg(feature = "rerun")]
fn log_incoming(
    logger: &mut LiveViewLogger,
    message: Incoming,
    recv_utc_ns: u64,
) -> Result<(), String> {
    let malformed = |error: serde_json::Error| error.to_string();
    match message {
        Incoming::Camera(camera, jpeg) => logger.log_camera(&camera, &jpeg, recv_utc_ns),
        Incoming::Joints(kind, json) => {
            let sample: JointTelemetry = serde_json::from_slice(&json).map_err(malformed)?;
            logger.log_joints(kind, &sample, recv_utc_ns)
        }
        Incoming::Recorder(json) => {
            let status: RecorderStatus = serde_json::from_slice(&json).map_err(malformed)?;
            logger.log_recorder(&status, recv_utc_ns)
        }
        Incoming::Gate(json) => {
            let state = parse_robot_state(&json).ok_or("Not a robot.state message")?;
            logger.log_gate(&state, recv_utc_ns)
        }
    }
}

/// Now, in nanoseconds since 1970 (UTC), as the recorder stamps captures.
#[cfg(feature = "rerun")]
fn utc_now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::RecorderLink;
    use dorobot_studio_core::guided_session::preview_topic;
    use std::{thread, time::Duration};
    use zenoh::Wait;

    const DEVICE: &str = "g1-lab-01";
    /// 2025-12-14T10:00:00Z, a realistic capture time.
    const T0: u64 = 1_765_706_400_000_000_000;
    const MS: u64 = 1_000_000;

    /// A 320x240 preview JPEG header, stamped as the recorder does when
    /// `capture_utc_ns` is given.
    fn preview_jpeg(capture_utc_ns: Option<u64>) -> Vec<u8> {
        let mut jpeg = vec![0xff, 0xd8];
        if let Some(stamp) = capture_utc_ns {
            let body = format!("dorobot:capture_utc_ns={stamp}");
            jpeg.extend_from_slice(&[0xff, 0xfe]);
            jpeg.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
            jpeg.extend_from_slice(body.as_bytes());
        }
        jpeg.extend_from_slice(&[
            0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0xf0, 0x01, 0x40, 0x03, 0x01, 0x22, 0x00, 0x02,
            0x11, 0x01, 0x03, 0x11, 0x01, 0xff, 0xd9,
        ]);
        jpeg
    }

    fn arm(side: &str) -> Vec<String> {
        [
            "shoulder_pitch",
            "shoulder_roll",
            "shoulder_yaw",
            "elbow",
            "wrist_roll",
            "wrist_pitch",
            "wrist_yaw",
        ]
        .iter()
        .map(|joint| format!("{side}_{joint}"))
        .collect()
    }

    /// 25 joints: two declared arm groups, then waist and hand joints that
    /// fall back to their name prefix.
    fn config() -> LiveViewConfig {
        let (left, right) = (arm("left"), arm("right"));
        let mut joint_names = [left.clone(), right.clone()].concat();
        joint_names.extend(["waist_yaw", "waist_roll", "waist_pitch"].map(String::from));
        for side in ["left", "right"] {
            for finger in ["thumb", "index", "middle", "ring"] {
                joint_names.push(format!("{side}_hand_{finger}"));
            }
        }
        assert_eq!(joint_names.len(), 25);
        LiveViewConfig {
            device_id: DEVICE.into(),
            robot_id: "g1-shelf-sim".into(),
            joint_names,
            control_groups: vec![
                JointGroup {
                    name: "left_arm".into(),
                    joints: left,
                },
                JointGroup {
                    name: "right_arm".into(),
                    joints: right,
                },
            ],
            cameras: ["head_rgb", "left_wrist_rgb", "right_wrist_rgb"]
                .map(String::from)
                .to_vec(),
        }
    }

    #[test]
    fn joint_groups_follow_declared_control_groups_then_prefix() {
        let groups = vec![JointGroup {
            name: "left_arm".into(),
            joints: vec!["left_shoulder_pitch".into()],
        }];
        assert_eq!(joint_group_of("left_shoulder_pitch", &groups), "left_arm");
        assert_eq!(joint_group_of("right_elbow", &groups), "right");
        assert_eq!(joint_group_of("gripper", &[]), "all");
        assert_eq!(joint_group_of("_odd", &[]), "all");
        assert_eq!(
            joint_entity("left_arm", "left_shoulder_pitch", JointKind::Action),
            "joints/left_arm/left_shoulder_pitch/action"
        );
        assert_eq!(
            joint_entity("all", "gripper", JointKind::State),
            "joints/all/gripper/state"
        );
    }

    #[test]
    fn latency_p95_over_the_last_ten_seconds() {
        let t0 = Instant::now();
        let mut window = LatencyWindow::default();
        assert_eq!(window.p95(), None);
        for i in 1..=100 {
            window.push(i as f64, t0 + Duration::from_millis(10 * i));
        }
        // Nearest rank: the 95th of 100 sorted samples.
        assert_eq!(window.p95(), Some(95.0));
        // At 10.5 s the samples pushed up to 0.5 s have left the window:
        // 51..=100 and 500 remain, and the 49th of those 51 is 99.
        window.push(500.0, t0 + Duration::from_millis(10_500));
        assert_eq!(window.p95(), Some(99.0));
        window.push(3.0, t0 + Duration::from_secs(30));
        assert_eq!(window.p95(), Some(3.0));
        // A capture clock ahead of Studio's gives negative samples; they count.
        window.push(-2.0, t0 + Duration::from_secs(30));
        assert_eq!(window.p95(), Some(3.0));
    }

    /// Telemetry that stops leaves no p95 behind: once the last sample is
    /// 10 s old the window is empty, so the status line falls back to
    /// "waiting for telemetry".
    #[test]
    fn latency_window_empties_when_samples_stop() {
        let t0 = Instant::now();
        let mut window = LatencyWindow::default();
        window.push(42.0, t0);
        window.expire(t0 + Duration::from_secs(9));
        assert_eq!(window.p95(), Some(42.0));
        window.expire(t0 + Duration::from_secs(11));
        assert_eq!(window.p95(), None);
    }

    #[test]
    fn live_view_status_line_names_the_viewer_and_latency() {
        assert_eq!(
            LiveViewStatus::Running {
                viewer: "Rerun 0.28.2".into(),
                latency_p95_ms: Some(41.6),
            }
            .to_string(),
            "Live view · Rerun 0.28.2 · latency p95 42 ms"
        );
        assert_eq!(
            LiveViewStatus::Running {
                viewer: "Rerun 0.28.2".into(),
                latency_p95_ms: None,
            }
            .to_string(),
            "Live view · Rerun 0.28.2 · waiting for telemetry"
        );
        assert_eq!(
            LiveViewStatus::Starting.to_string(),
            "Live view · starting Rerun…"
        );
        assert_eq!(
            LiveViewStatus::Failed("no viewer".into()).to_string(),
            "Live view: no viewer"
        );
    }

    fn zenoh_session() -> zenoh::Session {
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        zenoh::open(config).wait().unwrap()
    }

    /// Review Focus 5: no viewer (or no Rerun at all) is an error on the
    /// status line, and the telemetry link on the same session still gets
    /// the preview frames that thumbnails and recording use.
    #[test]
    fn live_view_without_viewer_reports_error_and_keeps_capture() {
        let session = zenoh_session();
        let link = RecorderLink::from_session(session.clone(), DEVICE.into()).unwrap();

        #[cfg(not(feature = "rerun"))]
        let view = {
            let view = LiveView::start(session.clone(), config());
            assert_eq!(
                view.status(),
                LiveViewStatus::Failed("This build does not include Rerun".into())
            );
            view
        };
        #[cfg(feature = "rerun")]
        let view = {
            let view = LiveView::start_with(
                session.clone(),
                config(),
                ViewerOptions {
                    executable: "/nonexistent/rerun".into(),
                    ..ViewerOptions::default()
                },
            );
            let deadline = Instant::now() + Duration::from_secs(2);
            let error = loop {
                match view.status() {
                    LiveViewStatus::Failed(error) => break error,
                    other => {
                        assert!(Instant::now() < deadline, "still {other:?} after 2 s");
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            };
            assert!(error.to_lowercase().contains("rerun"), "{error}");
            view
        };

        session
            .put(preview_topic(DEVICE, "head_rgb"), preview_jpeg(Some(T0)))
            .wait()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let frame = loop {
            if let Some(frame) = link.previews().next() {
                break frame;
            }
            assert!(Instant::now() < deadline, "the preview frame never arrived");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(frame.camera, "head_rgb");
        assert!(matches!(view.status(), LiveViewStatus::Failed(_)));
        view.stop();
    }

    #[cfg(feature = "rerun")]
    mod logger {
        use super::*;
        use dorobot_studio_core::{
            guided_session::RecorderState,
            robot_state::{GatePhase, GateState},
        };
        use rerun::{log::Chunk, sink::MemorySinkStorage, RecordingStream};
        use std::collections::BTreeSet;

        fn memory_logger(
            config: &LiveViewConfig,
        ) -> (LiveViewLogger, RecordingStream, MemorySinkStorage) {
            let (rec, storage) = rerun::RecordingStreamBuilder::new("t").memory().unwrap();
            (LiveViewLogger::new(rec.clone(), config), rec, storage)
        }

        fn chunks(rec: &RecordingStream, storage: &MemorySinkStorage) -> Vec<Chunk> {
            rec.flush_blocking().unwrap();
            storage
                .take()
                .into_iter()
                .filter_map(|msg| match msg {
                    rerun::log::LogMsg::ArrowMsg(_, arrow) => Chunk::from_arrow_msg(&arrow).ok(),
                    _ => None,
                })
                .collect()
        }

        fn entity(chunk: &Chunk) -> String {
            chunk
                .entity_path()
                .to_string()
                .trim_start_matches('/')
                .to_string()
        }

        fn entities(chunks: &[Chunk]) -> BTreeSet<String> {
            chunks.iter().map(entity).collect()
        }

        /// The `capture_utc` times of every row logged to `path`.
        fn capture_times(chunks: &[Chunk], path: &str) -> Vec<i64> {
            let mut times: Vec<i64> = chunks
                .iter()
                .filter(|chunk| entity(chunk) == path)
                .flat_map(|chunk| {
                    chunk
                        .timelines()
                        .iter()
                        .find(|(name, _)| name.as_str() == "capture_utc")
                        .map(|(_, column)| column.times_raw().to_vec())
                        .unwrap_or_default()
                })
                .collect();
            times.sort_unstable();
            times
        }

        /// The text lines logged to `path`, ordered by `capture_utc` time.
        fn texts(chunks: &[Chunk], path: &str) -> Vec<String> {
            let mut rows: Vec<(i64, String)> = Vec::new();
            for chunk in chunks.iter().filter(|chunk| entity(chunk) == path) {
                let times = chunk
                    .timelines()
                    .iter()
                    .find(|(name, _)| name.as_str() == "capture_utc")
                    .map(|(_, column)| column.times_raw().to_vec())
                    .unwrap_or_default();
                let lines =
                    chunk.iter_slices::<String>(rerun::TextLog::descriptor_text().component);
                for (time, line) in times.into_iter().zip(lines) {
                    rows.extend(line.iter().map(|text| (time, text.as_str().to_string())));
                }
            }
            rows.sort();
            rows.into_iter().map(|(_, text)| text).collect()
        }

        fn joints(capture_utc_ns: u64, named: bool) -> JointTelemetry {
            let names = config().joint_names;
            JointTelemetry {
                capture_utc_ns,
                positions: (0..names.len()).map(|i| i as f64 / 10.0).collect(),
                joint_names: if named { names } else { Vec::new() },
            }
        }

        fn status(state: RecorderState, episode_uuid: &str) -> RecorderStatus {
            RecorderStatus {
                state,
                episode_uuid: episode_uuid.into(),
                frame_count: 30,
                current_step_index: 0,
                max_skew_ms: 4.5,
                dropped_frames: 2,
                record_id: None,
                dataset_id: None,
                error: None,
                repeat: false,
            }
        }

        fn gate(phase: GatePhase) -> RobotStateMsg {
            RobotStateMsg::new(GateState::Teleop, phase, Some("RUNNING".into()))
        }

        #[test]
        fn logs_the_spec_entities() {
            let config = config();
            let (mut logger, rec, storage) = memory_logger(&config);
            let ns = |at: u64| (T0 + at) as i64;

            // Two stamped cameras and one without a stamp, which goes on the
            // receive time; a camera the task does not use is left out.
            logger
                .log_camera("head_rgb", &preview_jpeg(Some(T0)), T0 + 40 * MS)
                .unwrap();
            logger
                .log_camera("left_wrist_rgb", &preview_jpeg(Some(T0 + MS)), T0 + 30 * MS)
                .unwrap();
            logger
                .log_camera("right_wrist_rgb", &preview_jpeg(None), T0 + 35 * MS)
                .unwrap();
            logger
                .log_camera("depth", &preview_jpeg(Some(T0)), T0 + 35 * MS)
                .unwrap();
            // State names its joints; action does not, so the robot's names
            // (same count) are used.
            logger
                .log_joints(JointKind::State, &joints(T0 + 2 * MS, true), T0 + 20 * MS)
                .unwrap();
            logger
                .log_joints(JointKind::Action, &joints(T0 + 3 * MS, false), T0 + 13 * MS)
                .unwrap();
            logger
                .log_recorder(&status(RecorderState::Recording, "ep-1"), T0 + 50 * MS)
                .unwrap();
            logger
                .log_gate(&gate(GatePhase::Approach), T0 + 60 * MS)
                .unwrap();
            logger
                .log_gate(&gate(GatePhase::Approach), T0 + 70 * MS)
                .unwrap();
            logger
                .log_gate(&gate(GatePhase::Follow), T0 + 80 * MS)
                .unwrap();

            // Positions that cannot be named are refused, not guessed.
            let mut short = joints(T0, false);
            short.positions.pop();
            assert!(logger
                .log_joints(JointKind::State, &short, T0 + 90 * MS)
                .is_err());
            let mut mismatched = joints(T0, true);
            mismatched.joint_names.pop();
            assert!(logger
                .log_joints(JointKind::State, &mismatched, T0 + 90 * MS)
                .is_err());

            let chunks = chunks(&rec, &storage);
            let logged = entities(&chunks);
            let mut expected: BTreeSet<String> = [
                "cameras/head_rgb",
                "cameras/left_wrist_rgb",
                "cameras/right_wrist_rgb",
                "joints/left_arm/left_shoulder_pitch/state",
                "joints/left_arm/left_shoulder_pitch/action",
                "joints/right_arm/right_wrist_yaw/state",
                "joints/waist/waist_yaw/action",
                "joints/left/left_hand_thumb/state",
                "recorder/max_skew_ms",
                "recorder/dropped_frames",
                "gate/phase",
                "recorder/episode",
                "latency/joint_state_ms",
                "latency/action_joint_ms",
                "latency/cameras/head_rgb_ms",
                "latency/cameras/left_wrist_rgb_ms",
            ]
            .map(String::from)
            .into();
            for joint in &config.joint_names {
                let group = joint_group_of(joint, &config.control_groups);
                expected.insert(joint_entity(&group, joint, JointKind::State));
                expected.insert(joint_entity(&group, joint, JointKind::Action));
            }
            let missing: Vec<_> = expected.difference(&logged).collect();
            assert!(missing.is_empty(), "missing {missing:?} in {logged:?}");
            for absent in ["cameras/depth", "latency/cameras/right_wrist_rgb_ms"] {
                assert!(!logged.contains(absent), "{absent} was logged");
            }

            // The capture_utc timeline: capture times where messages carry
            // them, the receive time otherwise.
            assert_eq!(capture_times(&chunks, "cameras/head_rgb"), [ns(0)]);
            assert_eq!(
                capture_times(&chunks, "cameras/right_wrist_rgb"),
                [ns(35 * MS)]
            );
            assert_eq!(
                capture_times(&chunks, "joints/left_arm/left_shoulder_pitch/state"),
                [ns(2 * MS)]
            );
            assert_eq!(
                capture_times(&chunks, "joints/left_arm/left_shoulder_pitch/action"),
                [ns(3 * MS)]
            );
            assert_eq!(
                capture_times(&chunks, "recorder/max_skew_ms"),
                [ns(50 * MS)]
            );
            assert_eq!(texts(&chunks, "gate/phase"), ["APPROACH", "FOLLOW"]);
            assert_eq!(texts(&chunks, "recorder/episode"), ["episode start ep-1"]);
            // Capture to Rerun: 40, 29, 18 and 10 ms.
            assert_eq!(logger.latency_p95_ms(), Some(40.0));
            // Once telemetry has been quiet for the window, no p95 is left.
            logger.expire_latency(Instant::now() + Duration::from_secs(11));
            assert_eq!(logger.latency_p95_ms(), None);
        }

        #[test]
        fn episode_markers_on_recording_transitions() {
            let (mut logger, rec, storage) = memory_logger(&config());
            for (at, (state, uuid)) in [
                (RecorderState::Idle, ""),
                (RecorderState::Recording, "e1"),
                (RecorderState::Recording, "e1"),
                (RecorderState::ReviewReady, "e1"),
                (RecorderState::Uploaded, "e1"),
                (RecorderState::Recording, "e2"),
                // A new episode without a status in between ends the old one.
                (RecorderState::Recording, "e3"),
                (RecorderState::Error, "e3"),
                (RecorderState::Idle, ""),
            ]
            .into_iter()
            .enumerate()
            {
                logger
                    .log_recorder(&status(state, uuid), T0 + at as u64 * MS)
                    .unwrap();
            }
            assert_eq!(
                texts(&chunks(&rec, &storage), "recorder/episode"),
                [
                    "episode start e1",
                    "episode end e1",
                    "episode start e2",
                    "episode end e2",
                    "episode start e3",
                    "episode end e3",
                ]
            );
        }
    }
}
