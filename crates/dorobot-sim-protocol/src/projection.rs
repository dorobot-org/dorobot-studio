// SPDX-License-Identifier: Apache-2.0
//! DoRobot Studio zero-rewrite UI projection adapters:
//! - [`PoseFrame`]: matches `crates/dorobot-studio-core/src/api/telemetry/wire.rs`
//!   (`dorobot/telemetry/v1/robots/{robot_id}/sessions/{session_id}/joint_state`, <= 32 KiB)
//! - [`NexusPreview`]: matches `crates/dorobot-studio-core/src/api/nexus.rs`
//!   (`>QHH` 12-byte big-endian header + contiguous RGB bytes, lifted to dynamic `width x height`)

use std::collections::HashSet;
use std::fmt;

use crate::dsim::{WireImageMeta, WireJointState};

/// Canonical Zenoh topic prefix matching `dorobot-studio-core/src/api/telemetry/wire.rs`.
pub const TELEMETRY_PREFIX: &str = "dorobot/telemetry/v1/robots";

/// Maximum serialized `PoseFrame` payload size (32 KiB).
pub const MAX_TELEMETRY_PAYLOAD: usize = 32 * 1024;

/// Packed `>QHH` big-endian preview header size (8B sequence + 2B width + 2B height).
pub const NEXUS_PREVIEW_HEADER_SIZE: usize = 12;

/// Legacy hardcoded 640x480 packet size from `dorobot-studio-core/src/api/nexus.rs`.
pub const LEGACY_NEXUS_PREVIEW_SIZE: usize = NEXUS_PREVIEW_HEADER_SIZE + 640 * 480 * 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionError {
    InvalidIdentifier(&'static str),
    InvalidUuid,
    InvalidJoints(String),
    PayloadTooLarge { len: usize, max: usize },
    InvalidPreviewHeader,
    NonMonotonicSequence { previous: u64, got: u64 },
    InvalidDimensions { width: u32, height: u32 },
    UnsupportedEncoding(String),
    RgbLengthMismatch { expected: usize, got: usize },
}

impl fmt::Display for ProjectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier(field) => write!(f, "invalid Studio identifier for '{field}'"),
            Self::InvalidUuid => write!(f, "invalid lowercase UUID for 'session_id'"),
            Self::InvalidJoints(msg) => write!(f, "invalid joint array: {msg}"),
            Self::PayloadTooLarge { len, max } => {
                write!(f, "telemetry JSON payload {len} bytes exceeds {max} bytes")
            }
            Self::InvalidPreviewHeader => write!(f, "NexusPreview header shorter than 12 bytes"),
            Self::NonMonotonicSequence { previous, got } => {
                write!(f, "NexusPreview sequence {got} <= previous {previous}")
            }
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid NexusPreview dimensions {width}x{height}")
            }
            Self::UnsupportedEncoding(enc) => {
                write!(f, "NexusPreview requires rgb8 encoding, got '{enc}'")
            }
            Self::RgbLengthMismatch { expected, got } => {
                write!(f, "RGB buffer length {got} != expected {expected}")
            }
        }
    }
}

impl std::error::Error for ProjectionError {}

/// Joint units matching `crates/dorobot-studio-core/src/api/telemetry/wire.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JointUnit {
    Rad,
    Deg,
    M,
    PercentOpen,
}

impl JointUnit {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Rad => "rad",
            Self::Deg => "deg",
            Self::M => "m",
            Self::PercentOpen => "percent_open",
        }
    }
}

/// Single named joint value in [`PoseFrame`].
#[derive(Debug, Clone, PartialEq)]
pub struct JointValue {
    pub name: String,
    pub position: f64,
    pub unit: JointUnit,
}

/// DoRobot Studio `dorobot/telemetry/v1` `PoseFrame` projection.
#[derive(Debug, Clone, PartialEq)]
pub struct PoseFrame {
    pub version: u32,
    pub robot_id: String,
    pub session_id: String,
    pub model_id: String,
    pub sequence: u64,
    pub capture_monotonic_ns: u64,
    pub capture_utc_ns: Option<u64>,
    pub joints: Vec<JointValue>,
}

impl PoseFrame {
    /// Project a decoded `isaac.JointState` into a validated Studio [`PoseFrame`].
    pub fn from_joint_state(
        js: &WireJointState,
        robot_id: impl Into<String>,
        session_id: impl Into<String>,
        model_id: impl Into<String>,
        sequence: u64,
        capture_monotonic_ns: u64,
    ) -> Result<Self, ProjectionError> {
        let robot_id = robot_id.into();
        let session_id = session_id.into();
        let model_id = model_id.into();

        if !valid_identifier(&robot_id) {
            return Err(ProjectionError::InvalidIdentifier("robot_id"));
        }
        if !valid_uuid(&session_id) {
            return Err(ProjectionError::InvalidUuid);
        }
        if !valid_identifier(&model_id) {
            return Err(ProjectionError::InvalidIdentifier("model_id"));
        }
        if !(1..=128).contains(&js.position.len()) {
            return Err(ProjectionError::InvalidJoints(format!(
                "joint count {} outside 1..=128",
                js.position.len()
            )));
        }
        if js.names.len() != js.position.len() {
            return Err(ProjectionError::InvalidJoints(format!(
                "names count {} != positions count {}",
                js.names.len(),
                js.position.len()
            )));
        }

        let mut seen = HashSet::with_capacity(js.names.len());
        let mut joints = Vec::with_capacity(js.names.len());
        for (name, &pos) in js.names.iter().zip(js.position.iter()) {
            let pos64 = pos as f64;
            if name.is_empty() || name.len() > 128 || !pos64.is_finite() || !seen.insert(name.as_str()) {
                return Err(ProjectionError::InvalidJoints(format!(
                    "invalid or duplicate joint '{name}' ({pos})"
                )));
            }
            joints.push(JointValue {
                name: name.clone(),
                position: pos64,
                unit: JointUnit::Rad,
            });
        }

        Ok(Self {
            version: 1,
            robot_id,
            session_id,
            model_id,
            sequence,
            capture_monotonic_ns,
            capture_utc_ns: None,
            joints,
        })
    }

    /// Exact Zenoh telemetry topic matching `crates/dorobot-studio-core/src/api/telemetry/wire.rs`.
    pub fn topic(&self) -> String {
        format!(
            "{TELEMETRY_PREFIX}/{}/sessions/{}/joint_state",
            self.robot_id, self.session_id
        )
    }

    /// Serialize to compact UTF-8 JSON bytes enforcing Studio's 32 KiB limit.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, ProjectionError> {
        let mut out = String::with_capacity(256 + self.joints.len() * 48);
        out.push_str("{\"version\":");
        out.push_str(&self.version.to_string());
        out.push_str(",\"robot_id\":\"");
        push_escaped_json_str(&mut out, &self.robot_id);
        out.push_str("\",\"session_id\":\"");
        push_escaped_json_str(&mut out, &self.session_id);
        out.push_str("\",\"model_id\":\"");
        push_escaped_json_str(&mut out, &self.model_id);
        out.push_str("\",\"sequence\":");
        out.push_str(&self.sequence.to_string());
        out.push_str(",\"capture_monotonic_ns\":");
        out.push_str(&self.capture_monotonic_ns.to_string());
        out.push_str(",\"capture_utc_ns\":");
        match self.capture_utc_ns {
            Some(ts) => out.push_str(&ts.to_string()),
            None => out.push_str("null"),
        }
        out.push_str(",\"joints\":[");
        for (i, j) in self.joints.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":\"");
            push_escaped_json_str(&mut out, &j.name);
            out.push_str("\",\"position\":");
            out.push_str(&j.position.to_string());
            out.push_str(",\"unit\":\"");
            out.push_str(j.unit.wire_name());
            out.push_str("\"}");
        }
        out.push_str("]}");

        let bytes = out.into_bytes();
        if bytes.len() > MAX_TELEMETRY_PAYLOAD {
            return Err(ProjectionError::PayloadTooLarge {
                len: bytes.len(),
                max: MAX_TELEMETRY_PAYLOAD,
            });
        }
        Ok(bytes)
    }
}

/// DoRobot Studio `NexusPreview` (`>QHH` + contiguous RGB bytes) packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NexusPreview {
    pub sequence: u64,
    pub width: u16,
    pub height: u16,
    pub rgb: Vec<u8>,
}

impl NexusPreview {
    pub fn new(
        sequence: u64,
        width: u16,
        height: u16,
        rgb: Vec<u8>,
    ) -> Result<Self, ProjectionError> {
        if width == 0 || height == 0 {
            return Err(ProjectionError::InvalidDimensions {
                width: width as u32,
                height: height as u32,
            });
        }
        let expected = (width as usize) * (height as usize) * 3;
        if rgb.len() != expected {
            return Err(ProjectionError::RgbLengthMismatch {
                expected,
                got: rgb.len(),
            });
        }
        Ok(Self {
            sequence,
            width,
            height,
            rgb,
        })
    }

    /// Encode to `>QHH` big-endian header + contiguous RGB bytes.
    pub fn encode(&self) -> Result<Vec<u8>, ProjectionError> {
        if self.width == 0 || self.height == 0 {
            return Err(ProjectionError::InvalidDimensions {
                width: self.width as u32,
                height: self.height as u32,
            });
        }
        let expected = (self.width as usize) * (self.height as usize) * 3;
        if self.rgb.len() != expected {
            return Err(ProjectionError::RgbLengthMismatch {
                expected,
                got: self.rgb.len(),
            });
        }
        let mut out = Vec::with_capacity(NEXUS_PREVIEW_HEADER_SIZE + expected);
        out.extend_from_slice(&self.sequence.to_be_bytes());
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&self.rgb);
        Ok(out)
    }

    /// Decode a dynamic-resolution `>QHH` + RGB packet, rejecting stale/non-monotonic sequences.
    pub fn decode(bytes: &[u8], previous: Option<u64>) -> Result<Self, ProjectionError> {
        if bytes.len() < NEXUS_PREVIEW_HEADER_SIZE {
            return Err(ProjectionError::InvalidPreviewHeader);
        }
        let sequence = u64::from_be_bytes(bytes[0..8].try_into().unwrap());
        let width = u16::from_be_bytes(bytes[8..10].try_into().unwrap());
        let height = u16::from_be_bytes(bytes[10..12].try_into().unwrap());
        if let Some(prev) = previous {
            if sequence <= prev {
                return Err(ProjectionError::NonMonotonicSequence {
                    previous: prev,
                    got: sequence,
                });
            }
        }
        if width == 0 || height == 0 {
            return Err(ProjectionError::InvalidDimensions {
                width: width as u32,
                height: height as u32,
            });
        }
        let expected = (width as usize) * (height as usize) * 3;
        let payload = &bytes[NEXUS_PREVIEW_HEADER_SIZE..];
        if payload.len() != expected {
            return Err(ProjectionError::RgbLengthMismatch {
                expected,
                got: payload.len(),
            });
        }
        Ok(Self {
            sequence,
            width,
            height,
            rgb: payload.to_vec(),
        })
    }

    /// Strict legacy 640x480 decoder matching current `crates/dorobot-studio-core/src/api/nexus.rs`.
    pub fn decode_legacy_640x480(
        bytes: &[u8],
        previous: Option<u64>,
    ) -> Result<Self, ProjectionError> {
        let parsed = Self::decode(bytes, previous)?;
        if (parsed.width, parsed.height) != (640, 480) {
            return Err(ProjectionError::InvalidDimensions {
                width: parsed.width as u32,
                height: parsed.height as u32,
            });
        }
        Ok(parsed)
    }
}

/// Project an `isaac.Image` metadata + raw RGB blob into Studio's `>QHH` + RGB packet.
pub fn project_image_to_nexus_preview(
    meta: &WireImageMeta,
    rgb: &[u8],
    sequence: u64,
) -> Result<Vec<u8>, ProjectionError> {
    if meta.encoding != "rgb8" {
        return Err(ProjectionError::UnsupportedEncoding(meta.encoding.clone()));
    }
    let width = u16::try_from(meta.width).map_err(|_| ProjectionError::InvalidDimensions {
        width: meta.width,
        height: meta.height,
    })?;
    let height = u16::try_from(meta.height).map_err(|_| ProjectionError::InvalidDimensions {
        width: meta.width,
        height: meta.height,
    })?;
    let preview = NexusPreview::new(sequence, width, height, rgb.to_vec())?;
    preview.encode()
}

fn valid_identifier(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, b)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
}

fn push_escaped_json_str(out: &mut String, s: &str) {
    use std::fmt::Write as _;
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pose_frame_projection_matches_studio_telemetry_wire_contract() {
        let js = WireJointState {
            timestamp_ns: 1_000_000,
            frame_id: "so101".into(),
            names: vec![
                "shoulder_pan".into(),
                "shoulder_lift".into(),
                "elbow_flex".into(),
                "wrist_flex".into(),
                "wrist_roll".into(),
                "gripper".into(),
            ],
            position: vec![0.1, -0.2, 0.3, 0.0, 0.5, 0.8],
            velocity: vec![0.0; 6],
            effort: vec![],
        };
        let session = "550e8400-e29b-41d4-a716-446655440000";
        let pose = PoseFrame::from_joint_state(&js, "so101", session, "so101_v1", 7, 1_000_000)
            .expect("valid PoseFrame");
        assert_eq!(
            pose.topic(),
            "dorobot/telemetry/v1/robots/so101/sessions/550e8400-e29b-41d4-a716-446655440000/joint_state"
        );
        let json = String::from_utf8(pose.to_json_bytes().unwrap()).unwrap();
        assert!(json.contains("\"version\":1"));
        assert!(json.contains("\"robot_id\":\"so101\""));
        assert!(json.contains("\"unit\":\"rad\""));
        assert!(json.contains("\"name\":\"gripper\""));
    }

    #[test]
    fn pose_frame_rejects_bad_uuid_and_non_finite_joints() {
        let mut js = WireJointState {
            timestamp_ns: 1,
            frame_id: "so101".into(),
            names: vec!["j0".into()],
            position: vec![f32::NAN],
            velocity: vec![0.0],
            effort: vec![],
        };
        assert!(matches!(
            PoseFrame::from_joint_state(&js, "so101", "not-a-uuid", "m1", 1, 1),
            Err(ProjectionError::InvalidUuid)
        ));
        assert!(matches!(
            PoseFrame::from_joint_state(
                &js,
                "so101",
                "550e8400-e29b-41d4-a716-446655440000",
                "m1",
                1,
                1
            ),
            Err(ProjectionError::InvalidJoints(_))
        ));
        js.position = vec![0.5];
        js.names = vec!["j0".into(), "j0".into()];
        js.position.push(0.5);
        assert!(matches!(
            PoseFrame::from_joint_state(
                &js,
                "so101",
                "550e8400-e29b-41d4-a716-446655440000",
                "m1",
                1,
                1
            ),
            Err(ProjectionError::InvalidJoints(_))
        ));
    }

    #[test]
    fn nexus_preview_qhh_encode_decode_and_monotonicity() {
        let meta = WireImageMeta {
            timestamp_ns: 42_000_000,
            frame_id: "camera_front".into(),
            width: 320,
            height: 240,
            encoding_id: 1,
            encoding: "rgb8".into(),
        };
        let mut rgb = vec![0u8; 320 * 240 * 3];
        rgb[0] = 0x12;
        rgb[1] = 0x34;
        rgb[2] = 0xAA;

        let packet = project_image_to_nexus_preview(&meta, &rgb, 9).expect("encode preview");
        assert_eq!(packet.len(), 12 + 320 * 240 * 3);
        assert_eq!(u64::from_be_bytes(packet[0..8].try_into().unwrap()), 9);
        assert_eq!(u16::from_be_bytes(packet[8..10].try_into().unwrap()), 320);
        assert_eq!(u16::from_be_bytes(packet[10..12].try_into().unwrap()), 240);

        let decoded = NexusPreview::decode(&packet, Some(8)).expect("decode preview");
        assert_eq!(decoded.sequence, 9);
        assert_eq!(decoded.width, 320);
        assert_eq!(decoded.height, 240);
        assert_eq!(&decoded.rgb[0..3], &[0x12, 0x34, 0xAA]);

        // Stale sequence rejected
        assert!(matches!(
            NexusPreview::decode(&packet, Some(9)),
            Err(ProjectionError::NonMonotonicSequence {
                previous: 9,
                got: 9
            })
        ));
        // Legacy strict 640x480 check rejects 320x240
        assert!(matches!(
            NexusPreview::decode_legacy_640x480(&packet, None),
            Err(ProjectionError::InvalidDimensions {
                width: 320,
                height: 240
            })
        ));
    }
}
