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

pub fn xr_gesture_topic(device_id: &str) -> String {
    format!("dorobot/{device_id}/telemetry/xr_gesture")
}

/// A VR gesture forwarded verbatim from xr_teleop; only the name and target kind matter here.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct XrGestureEvent {
    pub gesture: String,
    #[serde(default)]
    pub target_type: String,
}

pub fn preview_topic(device_id: &str, camera: &str) -> String {
    format!("dorobot/{device_id}/telemetry/preview/{camera}")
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
        }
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
