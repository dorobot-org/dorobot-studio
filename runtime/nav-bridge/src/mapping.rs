//! Bounded Super-LIO observer. Map state changes on the worker and queries read
//! a shared, immutable copy of the last committed sequence.

use crate::{formats, model::ReplyQueue};
use dviz_protocol::mapping::{
    snapshot_key, updates_key, valid_label, valid_point, MapIdentity, MapKind, MapMetadata,
    MapPacket, MapPose, MAX_MAP_POINTS, MAX_PATH_POINTS, MAX_SCAN_POINTS, PAGE_POINTS,
};
use serde::Deserialize;
use std::{
    collections::HashSet,
    sync::{Arc, PoisonError, RwLock},
    thread::JoinHandle,
    time::Instant,
};
use zenoh::{
    pubsub::Publisher,
    qos::CongestionControl,
    query::{Query, Queryable},
    Wait,
};

const DEFAULT_VOXEL_SIZE: f32 = 0.15;
const DEFAULT_POINT_BUDGET: usize = 100_000;
const MIN_VOXEL_SIZE: f32 = 0.001;
const MAX_INITIAL_VOXEL_SIZE: f32 = 10_000_000.0;
const QUERY_QUEUE: usize = 4;
const RATE_WINDOW_MIN_SECONDS: f32 = 0.2;
const PATH_MIN_DISTANCE_SQUARED: f32 = 0.01;
const STALE_SOURCE_MS: u64 = 2_000;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MappingConfig {
    pub robot_id: String,
    #[serde(default)]
    pub run_id: String,
    pub frame: String,
    pub profile: String,
    pub listen: String,
    #[serde(default = "default_voxel_size")]
    pub voxel_size: f32,
    #[serde(default = "default_point_budget")]
    pub point_budget: usize,
}

fn default_voxel_size() -> f32 {
    DEFAULT_VOXEL_SIZE
}
fn default_point_budget() -> usize {
    DEFAULT_POINT_BUDGET
}

impl Default for MappingConfig {
    fn default() -> Self {
        Self {
            robot_id: "tracer".into(),
            run_id: "".into(),
            frame: "odom".into(),
            profile: "tracer_mini".into(),
            listen: "tcp/127.0.0.1:7461".into(),
            voxel_size: DEFAULT_VOXEL_SIZE,
            point_budget: DEFAULT_POINT_BUDGET,
        }
    }
}

/// One representative per voxel. When another voxel would exceed the budget,
/// double the spacing and reinsert representatives in insertion order.
pub struct VoxelMap {
    initial_spacing: f32,
    spacing: f32,
    budget: usize,
    revision: u64,
    points: Vec<[f32; 3]>,
    keys: HashSet<[i64; 3]>,
}

impl VoxelMap {
    pub fn new(spacing: f32, budget: usize) -> Result<Self, String> {
        if !(MIN_VOXEL_SIZE..=MAX_INITIAL_VOXEL_SIZE).contains(&spacing)
            || !(1..=MAX_MAP_POINTS).contains(&budget)
        {
            return Err(format!("voxel size must be {MIN_VOXEL_SIZE}..={MAX_INITIAL_VOXEL_SIZE} m and point budget 1..={MAX_MAP_POINTS}"));
        }
        Ok(Self {
            initial_spacing: spacing,
            spacing,
            budget,
            revision: 0,
            points: Vec::new(),
            keys: HashSet::new(),
        })
    }

    pub fn points(&self) -> &[[f32; 3]] {
        &self.points
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn voxel_size(&self) -> f32 {
        self.spacing
    }

    fn reset(&mut self) {
        self.spacing = self.initial_spacing;
        self.revision += 1;
        self.points.clear();
        self.keys.clear();
    }

    pub fn insert(&mut self, point: [f32; 3]) -> Option<[f32; 3]> {
        if !valid_point(&point) {
            return None;
        }
        loop {
            let key = voxel_key(point, self.spacing);
            if self.keys.contains(&key) {
                return None;
            }
            if self.points.len() < self.budget {
                self.keys.insert(key);
                self.points.push(point);
                return Some(point);
            }
            self.spacing *= 2.0;
            self.revision += 1;
            self.keys.clear();
            self.points
                .retain(|point| self.keys.insert(voxel_key(*point, self.spacing)));
        }
    }
}

fn voxel_key(point: [f32; 3], spacing: f32) -> [i64; 3] {
    // Center the origin voxel so sufficiently coarse grids converge across both signs.
    point.map(|axis| (f64::from(axis) / f64::from(spacing) + 0.5).floor() as i64)
}

/// Super-LIO odometry uses the standard DORA_NAV JSON envelope. The cloud's
/// binary format has no frame label, so the accompanying pose must match the
/// frame supplied by the launcher.
pub fn parse_lio_pose(bytes: &[u8], frame: &str) -> Result<MapPose, String> {
    let odom = formats::parse_json(bytes)?;
    odom_stamp(&odom, frame)?;
    parse_pose(&odom)
}

fn odom_frame(odom: &serde_json::Value) -> Option<&str> {
    odom["header"]["frame_id"].as_str()
}

fn odom_stamp(odom: &serde_json::Value, frame: &str) -> Result<f64, String> {
    if odom_frame(odom) != Some(frame) {
        return Err(format!(
            "odometry frame {:?} does not match {frame:?}",
            odom_frame(odom)
        ));
    }
    odom["header"]["timestamp"]
        .as_f64()
        .filter(|stamp| stamp.is_finite())
        .ok_or_else(|| "invalid odometry timestamp".into())
}

fn parse_pose(odom: &serde_json::Value) -> Result<MapPose, String> {
    #[derive(Deserialize)]
    struct Position {
        x: f32,
        y: f32,
        z: f32,
    }
    #[derive(Deserialize)]
    struct Orientation {
        x: f32,
        y: f32,
        z: f32,
        w: f32,
    }
    #[derive(Deserialize)]
    struct Pose {
        position: Position,
        orientation: Orientation,
    }
    let pose = Pose::deserialize(&odom["pose"]).map_err(|err| format!("odometry pose: {err}"))?;
    let Position { x, y, z } = pose.position;
    let position = [x, y, z];
    let Orientation { x, y, z, w } = pose.orientation;
    let pose = MapPose {
        position,
        orientation: [x, y, z, w],
    };
    pose.is_valid()
        .then_some(pose)
        .ok_or_else(|| "invalid odometry pose".into())
}

struct CommittedPreview {
    identity: MapIdentity,
    metadata: MapMetadata,
    sequence: u64,
    pose: Option<MapPose>,
    map: Arc<[[f32; 3]]>,
    scan: Arc<[[f32; 3]]>,
    path: Arc<[[f32; 3]]>,
    stamp: Instant,
}

impl CommittedPreview {
    fn reply(&self, query: Query) {
        let points = self.map.len();
        let pages = points.div_ceil(PAGE_POINTS).max(1);
        let mut metadata = self.metadata.clone();
        metadata.source_age_ms = metadata
            .source_age_ms
            .saturating_add(elapsed_ms(self.stamp));
        if metadata.source_age_ms >= STALE_SOURCE_MS {
            metadata.cloud_hz = 0.0;
            metadata.odom_hz = 0.0;
        }
        for index in 0..pages {
            let start = index * PAGE_POINTS;
            let end = (start + PAGE_POINTS).min(points);
            let bytes = MapPacket {
                identity: self.identity.clone(),
                metadata: metadata.clone(),
                sequence: self.sequence,
                pose: self.pose,
                kind: MapKind::Page {
                    index,
                    pages,
                    points,
                },
                map: self.map[start..end].to_vec(),
                scan: (index == 0).then(|| self.scan.to_vec()),
                path: (index == 0).then(|| self.path.to_vec()),
            }
            .encode();
            if query.reply(query.key_expr().clone(), bytes).wait().is_err() {
                break;
            }
        }
    }
}

fn elapsed_ms(stamp: Instant) -> u64 {
    u64::try_from(stamp.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Publishes map mutations and serves snapshots from the same committed state.
/// Call ingestion and `publish_pending` from one background worker.
pub struct MappingPublisher {
    queryable: Queryable<()>,
    queries: Arc<ReplyQueue<Query>>,
    replies: JoinHandle<()>,
    updates: Publisher<'static>,
    session: zenoh::Session,
    committed: Arc<RwLock<Arc<CommittedPreview>>>,
    previous: Arc<CommittedPreview>,
    identity: MapIdentity,
    profile: String,
    map: VoxelMap,
    scan: Vec<[f32; 3]>,
    path: Vec<[f32; 3]>,
    path_dirty: bool,
    pose: Option<MapPose>,
    odom_stamp: Option<f64>,
    scan_stamp: Option<f64>,
    waiting_for_frame: bool,
    recovered_frame_stamp: Option<f64>,
    pending_cloud: Option<(f64, Vec<[f32; 4]>)>,
    clouds: u64,
    odoms: u64,
    last_commit: Instant,
    last_source: Instant,
}

impl MappingPublisher {
    pub fn listen(config: MappingConfig) -> Result<Self, String> {
        let updates_key = updates_key(&config.robot_id).ok_or("invalid robot ID")?;
        let snapshot_key = snapshot_key(&config.robot_id).ok_or("invalid robot ID")?;
        if !valid_label(&config.frame)
            || !valid_label(&config.run_id)
            || !valid_label(&config.profile)
        {
            return Err("frame, run ID and profile must be nonempty labels".into());
        }
        if !config.listen.starts_with("tcp/") {
            return Err("mapping observer requires an explicit TCP listen endpoint".into());
        }
        let map = VoxelMap::new(config.voxel_size, config.point_budget)?;
        let bridge = crate::config::BridgeConfig {
            listen: vec![config.listen],
            ..Default::default()
        };
        let session = crate::publish::open_session(&bridge)?;
        let updates = session
            .declare_publisher(updates_key)
            .congestion_control(CongestionControl::Drop)
            .wait()
            .map_err(|err| format!("mapping updates: {err}"))?;
        let now = Instant::now();
        let identity = MapIdentity {
            robot_id: config.robot_id,
            run_id: config.run_id,
            frame: config.frame,
            revision: 0,
        };
        let previous = Arc::new(CommittedPreview {
            identity: identity.clone(),
            metadata: MapMetadata {
                profile: config.profile.clone(),
                cloud_hz: 0.0,
                odom_hz: 0.0,
                point_budget: config.point_budget,
                voxel_size: config.voxel_size,
                source_age_ms: 0,
            },
            sequence: 0,
            pose: None,
            map: Arc::from([]),
            scan: Arc::from([]),
            path: Arc::from([]),
            stamp: now,
        });
        let committed = Arc::new(RwLock::new(previous.clone()));
        let snapshots = committed.clone();
        let (queries, replies) = ReplyQueue::spawn(QUERY_QUEUE, move |query: Query| {
            let snapshot = snapshots
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            snapshot.reply(query);
        })
        .map_err(|err| format!("mapping snapshot worker: {err}"))?;
        let offered = queries.clone();
        let queryable = session
            .declare_queryable(snapshot_key)
            .callback(move |query: Query| {
                offered.offer(query);
            })
            .wait()
            .map_err(|err| format!("mapping snapshot queryable: {err}"))?;
        Ok(Self {
            queryable,
            queries,
            replies,
            updates,
            session,
            committed,
            previous,
            identity,
            profile: config.profile,
            map,
            scan: Vec::new(),
            path: Vec::new(),
            path_dirty: false,
            pose: None,
            odom_stamp: None,
            scan_stamp: None,
            waiting_for_frame: false,
            recovered_frame_stamp: None,
            pending_cloud: None,
            clouds: 0,
            odoms: 0,
            last_commit: now,
            last_source: now,
        })
    }

    /// Returns an error for malformed source packets. `cloud_world` uses the
    /// same packed XYZI format as `cloud_body`, with coordinates in the mapping frame.
    pub fn ingest_source(&mut self, id: &str, bytes: &[u8]) -> Result<(), String> {
        match id {
            "cloud_world" => {
                let (stamp, points) = formats::parse_cloud_xyzi(bytes)?;
                if !stamp.is_finite() {
                    return Err("nonfinite cloud timestamp".into());
                }
                self.stage_cloud(stamp, points);
            }
            "odom" => self.ingest_odom(bytes)?,
            _ => return Err(format!("unknown mapping input {id}")),
        }
        Ok(())
    }

    fn stage_cloud(&mut self, stamp: f64, points: Vec<[f32; 4]>) {
        if self.scan_stamp.is_some_and(|current| stamp <= current)
            || self
                .recovered_frame_stamp
                .is_some_and(|first| stamp < first)
        {
            return;
        }
        // A cloud has no frame label. Keep the latest unmatched scan until a
        // same-frame pose reaches its source time, regardless of delivery order.
        if self.pose.is_some() && self.odom_stamp.is_some_and(|odom| odom >= stamp) {
            self.ingest_cloud(stamp, points);
        } else if self
            .pending_cloud
            .as_ref()
            .is_none_or(|(pending, _)| stamp > *pending)
        {
            self.pending_cloud = Some((stamp, points));
        }
    }

    fn ingest_odom(&mut self, bytes: &[u8]) -> Result<(), String> {
        let odom = formats::parse_json(bytes)?;
        if let Some(frame) = odom_frame(&odom).filter(|frame| *frame != self.identity.frame) {
            if let Some(stamp) = odom["header"]["timestamp"]
                .as_f64()
                .filter(|stamp| stamp.is_finite())
            {
                if self
                    .recovered_frame_stamp
                    .is_some_and(|first| stamp < first)
                {
                    return Ok(());
                }
                self.odom_stamp = Some(
                    self.odom_stamp
                        .map_or(stamp, |previous| previous.max(stamp)),
                );
            }
            self.pending_cloud = None;
            if !self.waiting_for_frame {
                self.waiting_for_frame = true;
                self.map.reset();
                self.scan.clear();
                self.scan_stamp = None;
                self.path.clear();
                self.pose = None;
                self.clouds = 0;
                self.odoms = 0;
                self.path_dirty = false;
                self.publish_pending();
            }
            return Err(format!(
                "odometry frame {frame:?} does not match {:?}",
                self.identity.frame
            ));
        }
        let stamp = odom_stamp(&odom, &self.identity.frame)?;
        if self.odom_stamp.is_some_and(|current| stamp <= current) {
            return Ok(());
        }
        let pose = parse_pose(&odom)?;
        self.odom_stamp = Some(stamp);
        if self.waiting_for_frame {
            self.waiting_for_frame = false;
            // An unlabelled scan between the mismatch and this pose could
            // belong to either frame. Start a new preview at the verified pose.
            self.recovered_frame_stamp = Some(stamp);
            self.pending_cloud = self
                .pending_cloud
                .take()
                .filter(|(pending, _)| *pending == stamp);
        }
        self.ingest_pose(pose);
        if let Some((stamp, points)) = self.pending_cloud.take() {
            self.stage_cloud(stamp, points);
        }
        Ok(())
    }

    fn ingest_cloud(&mut self, stamp: f64, points: Vec<[f32; 4]>) {
        let mut scan = Vec::new();
        let mut stride = 1;
        for (index, point) in points
            .into_iter()
            .map(|[x, y, z, _]| [x, y, z])
            .filter(valid_point)
            .enumerate()
        {
            self.map.insert(point);
            if index % stride != 0 {
                continue;
            }
            if scan.len() == MAX_SCAN_POINTS {
                let mut i = 0;
                scan.retain(|_| {
                    let keep = i % 2 == 0;
                    i += 1;
                    keep
                });
                stride *= 2;
            }
            if index % stride == 0 {
                scan.push(point);
            }
        }
        if !scan.is_empty() {
            self.scan_stamp = Some(stamp);
            self.scan = scan;
            self.clouds += 1;
            self.last_source = Instant::now();
        }
    }

    fn ingest_pose(&mut self, pose: MapPose) {
        self.pose = Some(pose);
        self.odoms += 1;
        self.last_source = Instant::now();
        let moved = self.path.last().is_none_or(|previous| {
            (0..3)
                .map(|i| (previous[i] - pose.position[i]).powi(2))
                .sum::<f32>()
                >= PATH_MIN_DISTANCE_SQUARED
        });
        if moved {
            if self.path.len() == MAX_PATH_POINTS {
                let mut i = 0;
                self.path.retain(|_| {
                    let keep = i % 2 == 0;
                    i += 1;
                    keep
                });
            }
            self.path.push(pose.position);
            self.path_dirty = true;
        }
    }

    /// Advances the sequence and makes it available to queries before sending
    /// the update. A missed update therefore remains recoverable.
    pub fn commit(&mut self) -> Option<MapPacket> {
        let revision = self.map.revision();
        let previous = &self.previous;
        let same_revision = previous.identity.revision == revision;
        if self.clouds == 0 && self.odoms == 0 && same_revision {
            return None;
        }
        let previous_points = previous.map.len();
        let points = self.map.points();
        let snapshot_required =
            !same_revision || points.len().saturating_sub(previous_points) > PAGE_POINTS;
        let delta = if snapshot_required {
            Vec::new()
        } else {
            points[previous_points..].to_vec()
        };
        let map_changed = !same_revision || points.len() != previous_points;
        let window = self
            .last_commit
            .elapsed()
            .as_secs_f32()
            .max(RATE_WINDOW_MIN_SECONDS);
        let metadata = MapMetadata {
            profile: self.profile.clone(),
            cloud_hz: self.clouds as f32 / window,
            odom_hz: self.odoms as f32 / window,
            voxel_size: self.map.voxel_size(),
            point_budget: self.map.budget,
            source_age_ms: elapsed_ms(self.last_source).max(if self.waiting_for_frame {
                STALE_SOURCE_MS
            } else {
                0
            }),
        };
        self.identity.revision = revision;
        let sequence = previous.sequence + 1;
        let committed = Arc::new(CommittedPreview {
            identity: self.identity.clone(),
            metadata: metadata.clone(),
            sequence,
            pose: self.pose,
            map: if map_changed {
                Arc::from(points)
            } else {
                previous.map.clone()
            },
            scan: if self.clouds > 0 || self.waiting_for_frame {
                Arc::from(self.scan.as_slice())
            } else {
                previous.scan.clone()
            },
            path: if self.path_dirty || self.waiting_for_frame {
                Arc::from(self.path.as_slice())
            } else {
                previous.path.clone()
            },
            stamp: Instant::now(),
        });
        let packet = MapPacket {
            identity: self.identity.clone(),
            metadata,
            sequence,
            pose: self.pose,
            kind: MapKind::Update { snapshot_required },
            map: delta,
            scan: (self.clouds > 0).then(|| self.scan.clone()),
            path: self.path_dirty.then(|| self.path.clone()),
        };
        *self
            .committed
            .write()
            .unwrap_or_else(PoisonError::into_inner) = committed.clone();
        self.previous = committed;
        self.last_commit = Instant::now();
        self.clouds = 0;
        self.odoms = 0;
        self.path_dirty = false;
        Some(packet)
    }

    pub fn publish_pending(&mut self) {
        if let Some(packet) = self.commit() {
            let _ = self.updates.put(packet.encode()).wait();
        }
    }

    pub fn close(self) {
        let _ = self.queryable.undeclare().wait();
        self.queries.close();
        let _ = self.replies.join();
        let _ = self.updates.undeclare().wait();
        let _ = self.session.close().wait();
    }
}
