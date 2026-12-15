//! Read-only preview telemetry on `dviz-mapping/v1/<robot>/{updates,snapshot}`.
//! One snapshot query returns every page from a single committed sequence.

use crate::{binary_formats, parse_message, parse_points_xyz_f32, serialize_message, MvizMessage};
use serde::{Deserialize, Serialize};

pub const PAGE_POINTS: usize = 8_192;
pub const MAX_MAP_POINTS: usize = 250_000;
pub const MAX_SCAN_POINTS: usize = 5_000;
pub const MAX_PATH_POINTS: usize = 4_096;
pub const MAX_PAGES: usize = MAX_MAP_POINTS.div_ceil(PAGE_POINTS);
const MAX_HEADER_BYTES: usize = 4_096;
pub const MAX_PACKET_BYTES: usize =
    MAX_HEADER_BYTES + 1 + 12 * (PAGE_POINTS + MAX_SCAN_POINTS + MAX_PATH_POINTS);
const MAX_COORDINATE: f32 = 10_000_000.0;
const TYPE: &str = "mapping-preview-v1";

pub fn updates_key(robot_id: &str) -> Option<String> {
    valid_robot_id(robot_id).then(|| format!("dviz-mapping/v1/{robot_id}/updates"))
}

pub fn snapshot_key(robot_id: &str) -> Option<String> {
    valid_robot_id(robot_id).then(|| format!("dviz-mapping/v1/{robot_id}/snapshot"))
}

fn valid_robot_id(id: &str) -> bool {
    valid_label(id)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub fn valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 128 && !label.chars().any(char::is_control)
}

pub fn valid_point(point: &[f32; 3]) -> bool {
    point
        .iter()
        .all(|v| v.is_finite() && v.abs() <= MAX_COORDINATE)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapIdentity {
    pub robot_id: String,
    pub run_id: String,
    pub frame: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapMetadata {
    pub profile: String,
    pub cloud_hz: f32,
    pub odom_hz: f32,
    pub point_budget: usize,
    pub voxel_size: f32,
    /// Milliseconds since the publisher last observed a valid cloud or pose.
    pub source_age_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MapPose {
    pub position: [f32; 3],
    /// Quaternion in XYZW order, expressed in the mapping frame.
    pub orientation: [f32; 4],
}

impl MapPose {
    pub fn is_valid(&self) -> bool {
        let norm_squared = self.orientation.iter().map(|v| v * v).sum::<f32>();
        valid_point(&self.position) && (0.98..=1.02).contains(&norm_squared)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MapKind {
    /// Append map points and replace any supplied layers. Request a snapshot when
    /// `snapshot_required` is set, for example after the map voxel size changes.
    Update { snapshot_required: bool },
    /// Each query returns one page for every index from `0` to `pages - 1`.
    /// Scan and trajectory are included in page 0, while pose is on every page.
    Page {
        index: usize,
        pages: usize,
        points: usize,
    },
}

/// The common payload format is `xyz_f32`. Map points, scan points and path
/// points are concatenated in that order. `None` leaves a layer unchanged in an
/// update, while an empty vector explicitly clears the layer.
#[derive(Debug, Clone, PartialEq)]
pub struct MapPacket {
    pub identity: MapIdentity,
    pub metadata: MapMetadata,
    pub sequence: u64,
    pub kind: MapKind,
    /// Current pose, or `None` before receiving odometry.
    pub pose: Option<MapPose>,
    pub map: Vec<[f32; 3]>,
    pub scan: Option<Vec<[f32; 3]>>,
    pub path: Option<Vec<[f32; 3]>>,
}

#[derive(Serialize, Deserialize)]
struct WireHeader {
    identity: MapIdentity,
    metadata: MapMetadata,
    sequence: u64,
    #[serde(flatten)]
    kind: MapKind,
    pose: Option<MapPose>,
    map_points: usize,
    scan_points: Option<usize>,
    path_points: Option<usize>,
}

impl MapPacket {
    pub fn encode(&self) -> Vec<u8> {
        let total = self.map.len()
            + self.scan.as_ref().map_or(0, Vec::len)
            + self.path.as_ref().map_or(0, Vec::len);
        let mut binary = Vec::with_capacity(total * 12);
        for point in self
            .map
            .iter()
            .chain(self.scan.as_deref().unwrap_or_default())
            .chain(self.path.as_deref().unwrap_or_default())
        {
            for axis in point {
                binary.extend_from_slice(&axis.to_le_bytes());
            }
        }
        let data = WireHeader {
            identity: self.identity.clone(),
            metadata: self.metadata.clone(),
            sequence: self.sequence,
            kind: self.kind,
            pose: self.pose,
            map_points: self.map.len(),
            scan_points: self.scan.as_ref().map(Vec::len),
            path_points: self.path.as_ref().map(Vec::len),
        };
        let header = MvizMessage {
            msg_type: TYPE.to_owned(),
            timestamp: None,
            data: serde_json::to_value(data).unwrap_or_default(),
            format: Some(binary_formats::POINTS_XYZ_F32.to_owned()),
            count: Some(total as u32),
        };
        serialize_message(&header, (!binary.is_empty()).then_some(binary.as_slice()))
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_PACKET_BYTES {
            return None;
        }
        let header_len = bytes
            .iter()
            .position(|b| *b == b'\n')
            .unwrap_or(bytes.len());
        if header_len > MAX_HEADER_BYTES {
            return None;
        }
        let (header, binary) = parse_message(bytes)?;
        if header.msg_type != TYPE
            || header.format.as_deref() != Some(binary_formats::POINTS_XYZ_F32)
        {
            return None;
        }
        let wire: WireHeader = serde_json::from_value(header.data).ok()?;
        if !wire.is_valid() {
            return None;
        }
        let map_end = wire.map_points;
        let scan_end = map_end + wire.scan_points.unwrap_or_default();
        let total = scan_end + wire.path_points.unwrap_or_default();
        let binary = binary.unwrap_or_default();
        if header.count != Some(total as u32) || binary.len() != total * 12 {
            return None;
        }
        let mut points = parse_points_xyz_f32(binary, total as u32)?;
        if !points.iter().all(valid_point) {
            return None;
        }
        let path = wire.path_points.map(|_| points.split_off(scan_end));
        let scan = wire.scan_points.map(|_| points.split_off(map_end));
        Some(Self {
            identity: wire.identity,
            metadata: wire.metadata,
            sequence: wire.sequence,
            kind: wire.kind,
            pose: wire.pose,
            map: points,
            scan,
            path,
        })
    }
}

impl WireHeader {
    fn is_valid(&self) -> bool {
        let meta = &self.metadata;
        if !valid_robot_id(&self.identity.robot_id)
            || !valid_label(&self.identity.run_id)
            || !valid_label(&self.identity.frame)
            || !valid_label(&meta.profile)
            || ![meta.cloud_hz, meta.odom_hz]
                .iter()
                .all(|v| v.is_finite() && *v >= 0.0)
            || !meta.voxel_size.is_finite()
            || meta.voxel_size <= 0.0
            || !(1..=MAX_MAP_POINTS).contains(&meta.point_budget)
            || self.map_points > PAGE_POINTS.min(meta.point_budget)
            || self.scan_points.unwrap_or_default() > MAX_SCAN_POINTS
            || self.path_points.unwrap_or_default() > MAX_PATH_POINTS
            || self.pose.is_some_and(|pose| !pose.is_valid())
        {
            return false;
        }
        match self.kind {
            MapKind::Update { snapshot_required } => {
                self.sequence > 0 && (!snapshot_required || self.map_points == 0)
            }
            MapKind::Page {
                index,
                pages,
                points,
            } => {
                points <= meta.point_budget
                    && pages == points.div_ceil(PAGE_POINTS).max(1)
                    && index < pages
                    && self.map_points == (points - index * PAGE_POINTS).min(PAGE_POINTS)
                    && if index == 0 {
                        self.scan_points.is_some() && self.path_points.is_some()
                    } else {
                        self.scan_points.is_none() && self.path_points.is_none()
                    }
            }
        }
    }
}
