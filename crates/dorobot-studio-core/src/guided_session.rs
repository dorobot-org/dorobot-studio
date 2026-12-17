//! Recorder wire messages and the local guided collection session.

use crate::collection_task_client::AtomicStep;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::Arc};

pub fn recorder_command_topic(device_id: &str) -> String {
    format!("dorobot/{device_id}/recorder/cmd")
}

pub fn recorder_status_topic(device_id: &str) -> String {
    format!("dorobot/{device_id}/recorder/status")
}

pub fn tracking_status_topic(device_id: &str) -> String {
    format!("dorobot/{device_id}/telemetry/tracking_status")
}

pub fn joint_state_topic(device_id: &str) -> String {
    format!("dorobot/{device_id}/telemetry/joint_state")
}

pub fn action_joint_topic(device_id: &str) -> String {
    format!("dorobot/{device_id}/telemetry/action_joint")
}

/// One throttled sample of `telemetry/joint_state` or `telemetry/action_joint`.
/// The recorder sends empty `joint_names` when it cannot name every position.
#[derive(Clone, Debug, Deserialize)]
pub struct JointTelemetry {
    pub capture_utc_ns: u64,
    pub joint_names: Vec<String>,
    pub positions: Vec<f64>,
}

pub fn xr_gesture_topic(device_id: &str) -> String {
    format!("dorobot/{device_id}/telemetry/xr_gesture")
}

/// A VR gesture forwarded verbatim from xr_teleop.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct XrGestureEvent {
    pub gesture: String,
    #[serde(default)]
    pub target_type: String,
    /// The recorder state xr_teleop saw when the button went down; none from older profiles.
    #[serde(default)]
    pub context: Option<GestureContext>,
    /// When xr_teleop fired the gesture, on the laptop's `CLOCK_MONOTONIC` (see [`monotonic_ns`]).
    #[serde(default)]
    pub fired_ns: Option<u64>,
    /// `button`, `hand` or `key`.
    #[serde(default)]
    pub origin: Option<String>,
}

/// The recorder status a recorder gesture was pressed against.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct GestureContext {
    #[serde(default)]
    pub recorder_state: Option<String>,
    #[serde(default)]
    pub episode_uuid: Option<String>,
}

/// `CLOCK_MONOTONIC` in nanoseconds: the clock xr_teleop stamps `fired_ns` with on the same
/// laptop (Python's `time.monotonic_ns()` on Linux). `None` where it cannot be read.
pub fn monotonic_ns() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `now` is a valid timespec for clock_gettime to fill.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
            return None;
        }
        u64::try_from(now.tv_sec)
            .ok()?
            .checked_mul(1_000_000_000)?
            .checked_add(u64::try_from(now.tv_nsec).ok()?)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

pub fn preview_topic(device_id: &str, camera: &str) -> String {
    format!("dorobot/{device_id}/telemetry/preview/{camera}")
}

/// The capture time the recorder stamps into a preview JPEG: a COM segment
/// `dorobot:capture_utc_ns=<decimal>` among the header segments. `None` when
/// there is none or it is malformed.
pub fn preview_capture_utc_ns(jpeg: &[u8]) -> Option<u64> {
    const STAMP: &[u8] = b"dorobot:capture_utc_ns=";
    let mut rest = jpeg.strip_prefix(&[0xff, 0xd8])?;
    while let Some(next) = rest.strip_prefix(&[0xff]) {
        let (&marker, after_marker) = next.split_first()?;
        if marker == 0xff {
            rest = next; // a fill byte
            continue;
        }
        // The header segments end at the frame or scan header, or at EOI.
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf | 0xd9 | 0xda) {
            return None;
        }
        let length = usize::from(u16::from_be_bytes(after_marker.get(..2)?.try_into().ok()?));
        let segment = after_marker.get(2..length)?;
        if marker == 0xfe {
            if let Some(digits) = segment.strip_prefix(STAMP) {
                if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
                    return None;
                }
                return std::str::from_utf8(digits).ok()?.parse().ok();
            }
        }
        rest = after_marker.get(length..)?;
    }
    None
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum RecorderCmd {
    StartEpisode {
        task_id: String,
        dataset_id: String,
        episode_uuid: String,
        atomic_steps: Vec<AtomicStep>,
        abnormal: bool,
    },
    MarkStep {
        episode_uuid: String,
        step_index: u32,
        ts_ns: u64,
    },
    StopEpisode {
        episode_uuid: String,
    },
    DiscardEpisode {
        episode_uuid: String,
    },
    UploadEpisode {
        episode_uuid: String,
        dataset_id: String,
        cloud_url: String,
    },
    CalibrateXr {
        source_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecorderState {
    Idle,
    Recording,
    ReviewReady,
    Uploading,
    Uploaded,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecorderStatus {
    pub state: RecorderState,
    pub episode_uuid: String,
    pub frame_count: u64,
    pub current_step_index: i32,
    pub max_skew_ms: f64,
    pub dropped_frames: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The recorder says its last status again: it is still there, nothing happened.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeat: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TrackingState {
    Ok,
    Degraded,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SafetyState {
    Active,
    Clamped,
    FrozenLost,
    FrozenTimeout,
    Estopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackingStatus {
    pub source_id: String,
    pub tracking_state: TrackingState,
    pub calibrated: bool,
    pub calibration_id: String,
    pub safety_state: SafetyState,
    pub ts_ns: u64,
}

#[derive(Debug)]
pub struct PreviewFrame {
    pub camera: String,
    pub jpeg: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct PreviewRingBuffer {
    frames: VecDeque<Arc<PreviewFrame>>,
    bytes: usize,
    max_frames: usize,
    max_bytes: usize,
}

impl Default for PreviewRingBuffer {
    fn default() -> Self {
        Self::new(1800, 60 * 1024 * 1024)
    }
}

impl PreviewRingBuffer {
    pub fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            bytes: 0,
            max_frames,
            max_bytes,
        }
    }

    pub fn push(&mut self, frame: PreviewFrame) {
        let bytes = frame.jpeg.len();
        if self.max_frames == 0 || bytes == 0 || bytes > self.max_bytes {
            return;
        }
        while self.frames.len() >= self.max_frames || self.bytes > self.max_bytes - bytes {
            if let Some(oldest) = self.frames.pop_front() {
                self.bytes -= oldest.jpeg.len();
            }
        }
        self.bytes += bytes;
        self.frames.push_back(Arc::new(frame));
    }

    pub fn get(&self, index: usize) -> Option<&PreviewFrame> {
        self.frames.get(index).map(Arc::as_ref)
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.bytes = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuidedState {
    Idle,
    Recording,
    Stopping,
    ReviewReady,
    Uploading,
    Uploaded,
    Error,
}

#[derive(Debug, thiserror::Error)]
pub enum GuidedError {
    #[error("Cannot {action} while the episode is {state:?}")]
    InvalidState {
        action: &'static str,
        state: GuidedState,
    },
    #[error("All steps are marked")]
    NoStep,
    #[error("An episode ID is required")]
    MissingEpisodeId,
}

#[derive(Clone)]
pub struct GuidedCollectionSession {
    task_id: String,
    dataset_id: String,
    steps: Vec<AtomicStep>,
    state: GuidedState,
    episode_uuid: String,
    next_step: usize,
    preview: PreviewRingBuffer,
}

impl GuidedCollectionSession {
    pub fn new(
        task_id: impl Into<String>,
        dataset_id: impl Into<String>,
        steps: Vec<AtomicStep>,
    ) -> Self {
        Self {
            task_id: task_id.into(),
            dataset_id: dataset_id.into(),
            steps,
            state: GuidedState::Idle,
            episode_uuid: String::new(),
            next_step: 0,
            preview: PreviewRingBuffer::default(),
        }
    }

    pub fn state(&self) -> GuidedState {
        self.state
    }

    pub fn episode_uuid(&self) -> &str {
        &self.episode_uuid
    }

    pub fn next_step(&self) -> Option<&AtomicStep> {
        self.steps.get(self.next_step)
    }

    pub fn active_step(&self) -> Option<&AtomicStep> {
        self.next_step
            .checked_sub(1)
            .and_then(|index| self.steps.get(index))
    }

    pub fn marked_steps(&self) -> usize {
        self.next_step.saturating_sub(1)
    }

    pub fn preview(&self) -> &PreviewRingBuffer {
        &self.preview
    }

    pub fn push_preview(&mut self, frame: PreviewFrame) {
        if matches!(self.state, GuidedState::Recording | GuidedState::Stopping) {
            self.preview.push(frame);
        }
    }

    pub fn start(
        &mut self,
        episode_uuid: &str,
        abnormal: bool,
    ) -> Result<RecorderCmd, GuidedError> {
        self.require(
            "start recording",
            &[GuidedState::Idle, GuidedState::Uploaded],
        )?;
        if episode_uuid.is_empty() {
            return Err(GuidedError::MissingEpisodeId);
        }
        self.preview.clear();
        // The recorder starts the episode in the first atomic step.
        self.next_step = usize::from(!self.steps.is_empty());
        self.episode_uuid = episode_uuid.into();
        self.state = GuidedState::Recording;
        Ok(RecorderCmd::StartEpisode {
            task_id: self.task_id.clone(),
            dataset_id: self.dataset_id.clone(),
            episode_uuid: episode_uuid.into(),
            atomic_steps: self.steps.clone(),
            abnormal,
        })
    }

    pub fn mark_step(&mut self, ts_ns: u64) -> Result<RecorderCmd, GuidedError> {
        self.require("mark a step", &[GuidedState::Recording])?;
        let step_index = self.next_step().ok_or(GuidedError::NoStep)?.step_index;
        self.next_step += 1;
        Ok(RecorderCmd::MarkStep {
            episode_uuid: self.episode_uuid.clone(),
            step_index,
            ts_ns,
        })
    }

    pub fn stop(&mut self) -> Result<RecorderCmd, GuidedError> {
        self.require("stop recording", &[GuidedState::Recording])?;
        self.state = GuidedState::Stopping;
        Ok(RecorderCmd::StopEpisode {
            episode_uuid: self.episode_uuid.clone(),
        })
    }

    pub fn discard(&mut self) -> Result<RecorderCmd, GuidedError> {
        self.require(
            "discard the episode",
            &[GuidedState::ReviewReady, GuidedState::Error],
        )?;
        self.state = GuidedState::Idle;
        self.next_step = 0;
        self.preview.clear();
        Ok(RecorderCmd::DiscardEpisode {
            episode_uuid: std::mem::take(&mut self.episode_uuid),
        })
    }

    pub fn upload(&mut self, cloud_url: &str) -> Result<RecorderCmd, GuidedError> {
        self.require("upload the episode", &[GuidedState::ReviewReady])?;
        self.state = GuidedState::Uploading;
        Ok(RecorderCmd::UploadEpisode {
            episode_uuid: self.episode_uuid.clone(),
            dataset_id: self.dataset_id.clone(),
            cloud_url: cloud_url.into(),
        })
    }

    pub fn abandon_upload_wait(&mut self) {
        if self.state == GuidedState::Uploading {
            self.state = GuidedState::ReviewReady;
        }
    }

    pub fn apply_status(&mut self, status: &RecorderStatus) -> bool {
        if self.episode_uuid.is_empty() || self.episode_uuid != status.episode_uuid {
            return false;
        }
        use GuidedState as Local;
        use RecorderState as Remote;
        self.state = match (self.state, status.state) {
            (Local::Recording, Remote::Recording) | (Local::Stopping, Remote::Recording) => {
                self.state
            }
            (Local::Recording | Local::Stopping | Local::ReviewReady, Remote::ReviewReady) => {
                Local::ReviewReady
            }
            (Local::ReviewReady | Local::Uploading, Remote::Uploading) => Local::Uploading,
            (Local::ReviewReady | Local::Uploading | Local::Uploaded, Remote::Uploaded) => {
                Local::Uploaded
            }
            (Local::Uploading, Remote::Error) => Local::ReviewReady,
            (
                Local::Recording | Local::Stopping | Local::ReviewReady | Local::Error,
                Remote::Error,
            ) => Local::Error,
            _ => return false,
        };
        true
    }

    fn require(&self, action: &'static str, states: &[GuidedState]) -> Result<(), GuidedError> {
        if states.contains(&self.state) {
            Ok(())
        } else {
            Err(GuidedError::InvalidState {
                action,
                state: self.state,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn step() -> AtomicStep {
        AtomicStep {
            step_index: 0,
            label: "pick".into(),
            display: "Pick up".into(),
            expected_sec: 4.0,
        }
    }

    fn status(state: RecorderState, id: &str) -> RecorderStatus {
        RecorderStatus {
            state,
            episode_uuid: id.into(),
            frame_count: 60,
            current_step_index: 0,
            max_skew_ms: 12.0,
            dropped_frames: 1,
            record_id: None,
            dataset_id: None,
            error: None,
            repeat: false,
        }
    }

    /// A JPEG header with an optional COM segment carrying `comment`.
    fn jpeg_with_comment(comment: Option<&[u8]>) -> Vec<u8> {
        let mut jpeg = vec![0xff, 0xd8];
        if let Some(comment) = comment {
            jpeg.extend_from_slice(&[0xff, 0xfe]);
            jpeg.extend_from_slice(&(comment.len() as u16 + 2).to_be_bytes());
            jpeg.extend_from_slice(comment);
        }
        // SOF0 for 320x240, then EOI.
        jpeg.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0xf0, 0x01, 0x40, 0x01]);
        jpeg.extend_from_slice(&[0x01, 0x11, 0x00, 0xff, 0xd9]);
        jpeg
    }

    #[test]
    fn preview_stamp_is_read_from_the_jpeg_comment() {
        let stamped = jpeg_with_comment(Some(b"dorobot:capture_utc_ns=42"));
        assert_eq!(preview_capture_utc_ns(&stamped), Some(42));
        let big = jpeg_with_comment(Some(b"dorobot:capture_utc_ns=1765706400123456789"));
        assert_eq!(
            preview_capture_utc_ns(&big),
            Some(1_765_706_400_123_456_789)
        );
        // Another comment first, then the stamp.
        let mut later = vec![0xff, 0xd8, 0xff, 0xfe, 0x00, 0x05, b'h', b'i', b'!'];
        later.extend_from_slice(&stamped[2..]);
        assert_eq!(preview_capture_utc_ns(&later), Some(42));

        for (name, bad) in [
            ("no stamp", jpeg_with_comment(None)),
            ("other comment", jpeg_with_comment(Some(b"made by hand"))),
            (
                "non-digit",
                jpeg_with_comment(Some(b"dorobot:capture_utc_ns=12x45")),
            ),
            (
                "no digits",
                jpeg_with_comment(Some(b"dorobot:capture_utc_ns=")),
            ),
            (
                "sign",
                jpeg_with_comment(Some(b"dorobot:capture_utc_ns=+42")),
            ),
            (
                "overflow",
                jpeg_with_comment(Some(b"dorobot:capture_utc_ns=99999999999999999999")),
            ),
            ("truncated", stamped[..stamped.len() - 20].to_vec()),
            ("length past the end", {
                let mut long = stamped.clone();
                long[5] = 0xf0;
                long
            }),
            ("short length", {
                let mut short = stamped.clone();
                short[5] = 0x01;
                short
            }),
            ("not a JPEG", b"dorobot:capture_utc_ns=42".to_vec()),
            ("empty", Vec::new()),
        ] {
            assert_eq!(preview_capture_utc_ns(&bad), None, "{name}");
        }
        // Every prefix of a stamped frame is safe to read.
        for end in 0..stamped.len() {
            let _ = preview_capture_utc_ns(&stamped[..end]);
        }
    }

    #[test]
    fn joint_telemetry_reads_the_recorder_json() {
        assert_eq!(
            action_joint_topic("g1"),
            "dorobot/g1/telemetry/action_joint"
        );
        let sample: JointTelemetry = serde_json::from_value(json!({
            "source_id": "g1", "capture_utc_ns": 7, "capture_monotonic_ns": 3,
            "joint_names": ["left_elbow"], "positions": [0.5]
        }))
        .unwrap();
        assert_eq!(sample.capture_utc_ns, 7);
        assert_eq!(sample.joint_names, ["left_elbow"]);
        assert_eq!(sample.positions, [0.5]);
    }

    #[test]
    fn xr_gesture_events_ignore_unknown_fields() {
        assert_eq!(xr_gesture_topic("g1"), "dorobot/g1/telemetry/xr_gesture");
        let event: XrGestureEvent = serde_json::from_value(json!({
            "gesture": "RECORD_TOGGLE", "target_type": "recorder", "target_payload": {},
            "source_id": "mock", "confidence": 0.9, "capture_monotonic_ns": 5
        }))
        .unwrap();
        assert_eq!(event.gesture, "RECORD_TOGGLE");
        assert_eq!(event.target_type, "recorder");
        let bare: XrGestureEvent =
            serde_json::from_value(json!({"gesture": "SKIP_EPISODE"})).unwrap();
        assert_eq!(bare.target_type, "");
        assert_eq!(
            (bare.context, bare.fired_ns, bare.origin),
            (None, None, None)
        );
    }

    #[test]
    fn xr_gesture_events_carry_the_pressed_recorder_context() {
        let event: XrGestureEvent = serde_json::from_value(json!({
            "gesture": "DISCARD_EPISODE", "target_type": "recorder", "origin": "button",
            "context": {"recorder_state": "REVIEW_READY", "episode_uuid": "e-1"},
            "pressed_ns": 1_000, "fired_ns": 2_000_000_000u64, "capture_monotonic_ns": 5
        }))
        .unwrap();
        assert_eq!(
            event.context,
            Some(GestureContext {
                recorder_state: Some("REVIEW_READY".into()),
                episode_uuid: Some("e-1".into()),
            })
        );
        assert_eq!(event.fired_ns, Some(2_000_000_000));
        assert_eq!(event.origin.as_deref(), Some("button"));
        let null: XrGestureEvent =
            serde_json::from_value(json!({"gesture": "RECORD_TOGGLE", "context": null})).unwrap();
        assert_eq!(null.context, None);
    }

    #[test]
    fn monotonic_ns_reads_the_steady_clock() {
        let first = monotonic_ns().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let second = monotonic_ns().unwrap();
        assert!(second >= first + 5_000_000, "{first} {second}");
    }

    #[test]
    fn recorder_messages_match_frozen_json() {
        for payload in [
            json!({"cmd":"start_episode","task_id":"ctask_1","dataset_id":"ctask_1","episode_uuid":"e","atomic_steps":[step()],"abnormal":false}),
            json!({"cmd":"mark_step","episode_uuid":"e","step_index":0,"ts_ns":100}),
            json!({"cmd":"stop_episode","episode_uuid":"e"}),
            json!({"cmd":"discard_episode","episode_uuid":"e"}),
            json!({"cmd":"upload_episode","episode_uuid":"e","dataset_id":"ctask_1","cloud_url":"http://cloud:8080"}),
            json!({"cmd":"calibrate_xr","source_id":"mock"}),
        ] {
            let command: RecorderCmd = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(serde_json::to_value(command).unwrap(), payload);
        }
        let payload = json!({"state":"UPLOADED","episode_uuid":"e","frame_count":60,"current_step_index":0,"max_skew_ms":12.0,"dropped_frames":1,"record_id":"r","dataset_id":"ctask_1"});
        let status: RecorderStatus = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(serde_json::to_value(&status).unwrap(), payload);
        assert_eq!(
            serde_json::to_value(status.state).unwrap(),
            Value::String("UPLOADED".into())
        );
    }

    #[test]
    fn upload_requires_stop_and_matching_review_ack() {
        let next = AtomicStep {
            step_index: 1,
            ..step()
        };
        let mut session = GuidedCollectionSession::new("ctask_1", "ctask_1", vec![step(), next]);
        assert!(session.mark_step(4).is_err());
        assert!(session.upload("http://cloud:8080").is_err());
        session.start("ep-1", false).unwrap();
        assert!(session.upload("http://cloud:8080").is_err());
        assert!(matches!(
            session.mark_step(4).unwrap(),
            RecorderCmd::MarkStep {
                step_index: 1,
                ts_ns: 4,
                ..
            }
        ));
        assert!(session.mark_step(5).is_err());
        session.stop().unwrap();
        assert!(session.upload("http://cloud:8080").is_err());
        assert!(!session.apply_status(&status(RecorderState::ReviewReady, "other")));
        assert!(session.apply_status(&status(RecorderState::ReviewReady, "ep-1")));
        assert!(session.upload("http://cloud:8080").is_ok());
        assert!(session.discard().is_err());
        assert!(session.apply_status(&status(RecorderState::Error, "ep-1")));
        assert!(session.upload("http://cloud:8080").is_ok());
    }

    #[test]
    fn review_follows_late_upload_status_without_a_local_upload_request() {
        for first_status in [RecorderState::Uploading, RecorderState::Uploaded] {
            let mut session = GuidedCollectionSession::new("t", "d", vec![step()]);
            session.start("episode", false).unwrap();
            session.stop().unwrap();
            assert!(session.apply_status(&status(RecorderState::ReviewReady, "episode")));
            assert!(!session.apply_status(&status(first_status, "different")));
            assert!(session.apply_status(&status(first_status, "episode")));
            if first_status == RecorderState::Uploading {
                assert_eq!(session.state(), GuidedState::Uploading);
                assert!(session.apply_status(&status(RecorderState::Uploaded, "episode")));
            }
            assert_eq!(session.state(), GuidedState::Uploaded);
        }
    }

    #[test]
    fn discard_clears_preview_and_allows_retry() {
        let mut session = GuidedCollectionSession::new("t", "d", vec![step()]);
        session.start("first", false).unwrap();
        session.push_preview(PreviewFrame {
            camera: "head_rgb".into(),
            jpeg: vec![1],
        });
        session.stop().unwrap();
        session.apply_status(&status(RecorderState::ReviewReady, "first"));
        assert!(matches!(
            session.discard().unwrap(),
            RecorderCmd::DiscardEpisode { .. }
        ));
        assert_eq!(session.state(), GuidedState::Idle);
        assert!(session.preview().is_empty());
        assert!(!session.apply_status(&status(RecorderState::ReviewReady, "first")));
        assert!(session.start("retry", false).is_ok());
    }

    #[test]
    fn preview_evicts_at_both_caps_and_ignores_oversized_frames() {
        let mut ring = PreviewRingBuffer::new(2, 5);
        for size in [1, 2, 2, 4, 6] {
            ring.push(PreviewFrame {
                camera: "head_rgb".into(),
                jpeg: vec![0; size],
            });
            assert!(ring.len() <= 2);
            assert!(ring.bytes() <= 5);
            if size == 2 {
                assert_eq!(ring.get(1).unwrap().jpeg.len(), 2);
            }
        }
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.get(0).unwrap().jpeg.len(), 4);
    }
}
