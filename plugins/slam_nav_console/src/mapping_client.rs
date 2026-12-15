//! Background reader for the read-only mapping stream. The UI sees only complete
//! snapshots and can hold their point buffers independently of the transport.

use dviz_protocol::mapping::{
    snapshot_key, updates_key, MapIdentity, MapKind, MapMetadata, MapPacket, MapPose,
    MAX_PACKET_BYTES, MAX_PAGES,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, PoisonError, RwLock,
    },
    thread,
    time::{Duration, Instant},
};
use zenoh::{
    config::EndPoint,
    handlers::{FifoChannel, RingChannel},
    query::ConsolidationMode,
    sample::Sample,
    Wait,
};

const UPDATE_QUEUE: usize = 32;
const STALE_AFTER: Duration = Duration::from_secs(2);
const RETRY_AFTER: Duration = Duration::from_millis(500);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappingStatus {
    Connecting,
    Waiting,
    Live,
    Recovering,
    Stale,
    Error,
}

#[derive(Debug)]
pub struct MappingSnapshot {
    pub identity: MapIdentity,
    pub metadata: MapMetadata,
    pub sequence: u64,
    pub map: Arc<[[f32; 3]]>,
    pub scan: Arc<[[f32; 3]]>,
    pub path: Arc<[[f32; 3]]>,
    pub pose: Option<MapPose>,
    pub received_at: Instant,
}

impl MappingSnapshot {
    pub fn age(&self) -> Duration {
        self.received_at
            .elapsed()
            .saturating_add(Duration::from_millis(self.metadata.source_age_ms))
    }
}

struct Shared {
    snapshot: Option<Arc<MappingSnapshot>>,
    status: MappingStatus,
    last_error: Option<String>,
}

pub struct MappingClient {
    stop: Arc<AtomicBool>,
    shared: Arc<RwLock<Shared>>,
}

impl MappingClient {
    pub fn connect(endpoint: &str, robot_id: &str) -> Result<Self, String> {
        let updates = updates_key(robot_id)
            .ok_or("enter a single robot ID using letters, digits, dots, hyphens or underscores")?;
        let snapshot = snapshot_key(robot_id).ok_or("invalid robot ID")?;
        let endpoint = endpoint.trim();
        if !endpoint.starts_with("tcp/") || endpoint.parse::<EndPoint>().is_err() {
            return Err("enter a Zenoh TCP endpoint such as tcp/192.168.1.20:7461".into());
        }
        let mut config = zenoh::Config::default();
        let endpoints = serde_json::to_string(&[endpoint]).map_err(|err| err.to_string())?;
        let message_limit = (MAX_PACKET_BYTES + 8_192).to_string();
        for (key, value) in [
            ("mode", r#""client""#),
            ("connect/endpoints", endpoints.as_str()),
            ("connect/timeout_ms", "1000"),
            ("connect/exit_on_failure", "false"),
            ("listen/endpoints", "[]"),
            ("scouting/multicast/enabled", "false"),
            ("scouting/gossip/enabled", "false"),
            ("transport/shared_memory/enabled", "false"),
            ("transport/link/rx/max_message_size", message_limit.as_str()),
        ] {
            config
                .insert_json5(key, value)
                .map_err(|err| format!("mapping connection {key}: {err}"))?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(RwLock::new(Shared {
            snapshot: None,
            status: MappingStatus::Connecting,
            last_error: None,
        }));
        let worker_state = shared.clone();
        let worker_stop = stop.clone();
        let robot_id = robot_id.to_owned();
        thread::Builder::new()
            .name("studio-mapping".into())
            .spawn(move || {
                let mut scene = None;
                while !worker_stop.load(Ordering::Relaxed) {
                    let result = zenoh::open(config.clone())
                        .wait()
                        .map_err(|err| err.to_string())
                        .and_then(|session| {
                            read_stream(
                                &session,
                                &updates,
                                &snapshot,
                                &robot_id,
                                &worker_stop,
                                &worker_state,
                                &mut scene,
                            )
                        });
                    if let Err(error) = result {
                        let mut shared =
                            worker_state.write().unwrap_or_else(PoisonError::into_inner);
                        shared.status = if shared.snapshot.is_some() {
                            MappingStatus::Stale
                        } else {
                            MappingStatus::Error
                        };
                        shared.last_error = Some(error);
                    }
                    if !worker_stop.load(Ordering::Relaxed) {
                        thread::sleep(RETRY_AFTER);
                    }
                }
            })
            .map_err(|err| format!("mapping connection worker: {err}"))?;
        Ok(Self { stop, shared })
    }

    pub fn snapshot(&self) -> Option<Arc<MappingSnapshot>> {
        self.shared
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot
            .clone()
    }

    pub fn status(&self) -> MappingStatus {
        self.shared
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .status
    }

    pub fn last_error(&self) -> Option<String> {
        self.shared
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .last_error
            .clone()
    }
}

impl Drop for MappingClient {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn receive_packet(sample: &Sample, key: &str, robot_id: &str) -> Option<MapPacket> {
    if sample.key_expr().as_str() != key || sample.payload().len() > MAX_PACKET_BYTES {
        return None;
    }
    MapPacket::decode(&sample.payload().to_bytes()).filter(|p| p.identity.robot_id == robot_id)
}

fn read_stream(
    session: &zenoh::Session,
    updates_key: &str,
    snapshot_key: &str,
    robot_id: &str,
    stop: &AtomicBool,
    shared: &RwLock<Shared>,
    scene: &mut Option<Arc<MappingSnapshot>>,
) -> Result<(), String> {
    // Install the bounded update queue before querying. After the last page is
    // received we replay the updates newer than the snapshot sequence.
    let updates = session
        .declare_subscriber(updates_key)
        .with(RingChannel::new(UPDATE_QUEUE))
        .wait()
        .map_err(|err| format!("mapping subscription: {err}"))?;
    let mut retry = Instant::now();
    let mut recovering = true;
    let mut was_live = scene.is_some();
    let mut pending = None;
    while !stop.load(Ordering::Relaxed) {
        if (recovering || scene.as_ref().is_some_and(|s| s.age() >= STALE_AFTER))
            && Instant::now() >= retry
        {
            if let Some(snapshot) = fetch_snapshot(session, snapshot_key, robot_id, stop) {
                if scene.as_ref().is_none_or(|s| {
                    s.identity.run_id != snapshot.identity.run_id
                        || (s.identity.frame == snapshot.identity.frame
                            && s.identity.revision <= snapshot.identity.revision
                            && s.sequence <= snapshot.sequence)
                }) {
                    // Retain the current buffers when polling the same committed sequence.
                    if scene.as_ref().is_none_or(|s| {
                        s.identity != snapshot.identity || s.sequence != snapshot.sequence
                    }) {
                        *scene = Some(Arc::new(snapshot));
                    }
                    recovering = false;
                }
            }
            retry = Instant::now() + RETRY_AFTER;
        }
        for _ in 0..=UPDATE_QUEUE {
            let sample = match pending.take() {
                Some(sample) => sample,
                None => match updates.try_recv().map_err(|err| err.to_string())? {
                    Some(sample) => sample,
                    None => break,
                },
            };
            let Some(packet) = receive_packet(&sample, updates_key, robot_id) else {
                continue;
            };
            match apply_update(scene, packet) {
                UpdateAction::Applied | UpdateAction::Duplicate => {}
                UpdateAction::Recover => recovering = true,
            }
        }
        let status = match scene.as_ref() {
            Some(snapshot) if snapshot.sequence == 0 => MappingStatus::Waiting,
            Some(snapshot) if snapshot.age() >= STALE_AFTER => MappingStatus::Stale,
            Some(_) if recovering => MappingStatus::Recovering,
            Some(_) => MappingStatus::Live,
            None if was_live => MappingStatus::Recovering,
            None => MappingStatus::Waiting,
        };
        was_live |= status == MappingStatus::Live;
        {
            let mut shared = shared.write().unwrap_or_else(PoisonError::into_inner);
            shared.snapshot = scene.clone();
            shared.status = status;
            shared.last_error = None;
        }
        pending = updates.recv_timeout(POLL).map_err(|err| err.to_string())?;
    }
    Ok(())
}

enum UpdateAction {
    Applied,
    Duplicate,
    Recover,
}

fn apply_update(scene: &mut Option<Arc<MappingSnapshot>>, update: MapPacket) -> UpdateAction {
    let MapKind::Update { snapshot_required } = update.kind else {
        return UpdateAction::Recover;
    };
    let Some(current) = scene.as_ref() else {
        return UpdateAction::Recover;
    };
    if current.identity.run_id == update.identity.run_id {
        if current.identity.frame != update.identity.frame {
            return UpdateAction::Recover;
        }
        if update.identity.revision < current.identity.revision {
            return UpdateAction::Duplicate;
        }
    }
    if current.identity != update.identity {
        *scene = None;
        return UpdateAction::Recover;
    }
    if update.sequence <= current.sequence {
        return UpdateAction::Duplicate;
    }
    if snapshot_required
        || current.sequence.checked_add(1) != Some(update.sequence)
        || current.metadata.profile != update.metadata.profile
        || current.metadata.point_budget != update.metadata.point_budget
        || current.metadata.voxel_size != update.metadata.voxel_size
        || current.map.len() + update.map.len() > current.metadata.point_budget
    {
        return UpdateAction::Recover;
    }
    let map = if update.map.is_empty() {
        current.map.clone()
    } else {
        let mut points = Vec::with_capacity(current.map.len() + update.map.len());
        points.extend_from_slice(&current.map);
        points.extend(update.map);
        Arc::from(points)
    };
    *scene = Some(Arc::new(MappingSnapshot {
        identity: update.identity,
        metadata: update.metadata,
        sequence: update.sequence,
        map,
        scan: update.scan.map_or_else(|| current.scan.clone(), Arc::from),
        path: update.path.map_or_else(|| current.path.clone(), Arc::from),
        pose: update.pose,
        received_at: Instant::now(),
    }));
    UpdateAction::Applied
}

fn fetch_snapshot(
    session: &zenoh::Session,
    key: &str,
    robot_id: &str,
    stop: &AtomicBool,
) -> Option<MappingSnapshot> {
    let replies = session
        .get(key)
        .consolidation(ConsolidationMode::None)
        .timeout(SNAPSHOT_TIMEOUT)
        .with(FifoChannel::new(MAX_PAGES + 1))
        .wait()
        .ok()?;
    let deadline = Instant::now() + SNAPSHOT_TIMEOUT;
    let mut assembly = None::<SnapshotAssembly>;
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        let Some(reply) = replies.recv_timeout(POLL).ok()? else {
            continue;
        };
        let packet = receive_packet(reply.result().ok()?, key, robot_id)?;
        let MapKind::Page {
            pages,
            points,
            index,
        } = packet.kind
        else {
            return None;
        };
        let assembled = assembly.get_or_insert_with(|| SnapshotAssembly {
            pages: vec![None; pages],
            count: 0,
            points,
            scene: MappingSnapshot {
                identity: packet.identity.clone(),
                metadata: packet.metadata.clone(),
                sequence: packet.sequence,
                map: Arc::from([]),
                scan: Arc::from([]),
                path: Arc::from([]),
                pose: packet.pose,
                received_at: Instant::now(),
            },
        });
        if !assembled.add(packet, pages, points, index) {
            return None;
        }
        if assembled.count == pages {
            let SnapshotAssembly {
                mut scene,
                pages,
                points,
                ..
            } = assembly.take()?;
            let mut map = Vec::with_capacity(points);
            for page in pages {
                map.extend(page?);
            }
            scene.map = Arc::from(map);
            return Some(scene);
        }
    }
    None
}

struct SnapshotAssembly {
    pages: Vec<Option<Vec<[f32; 3]>>>,
    count: usize,
    points: usize,
    scene: MappingSnapshot,
}

impl SnapshotAssembly {
    fn add(&mut self, packet: MapPacket, pages: usize, points: usize, index: usize) -> bool {
        if self.pages.len() != pages
            || self.points != points
            || self.scene.identity != packet.identity
            || self.scene.metadata != packet.metadata
            || self.scene.sequence != packet.sequence
            || self.scene.pose != packet.pose
        {
            return false;
        }
        if self.pages[index].is_none() {
            self.pages[index] = Some(packet.map);
            self.count += 1;
            if index == 0 {
                self.scene.scan = Arc::from(packet.scan.unwrap_or_default());
                self.scene.path = Arc::from(packet.path.unwrap_or_default());
            }
        }
        true
    }
}
