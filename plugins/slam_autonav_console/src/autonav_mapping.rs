use std::{
    io,
    net::{TcpStream, ToSocketAddrs},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket, protocol::WebSocketConfig};

use crate::{
    autonav::{Api, segment},
    viewport::CloudScene,
};

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct NamedOption {
    pub name: String,
    label: Localized,
    pub waypoints: bool,
}

impl NamedOption {
    pub fn label(&self) -> String {
        self.label.en.as_deref().unwrap_or(&self.name).to_owned()
    }
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
struct Localized {
    en: Option<String>,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct SlamOption {
    pub name: String,
    pub algorithm: String,
    pub sources: Vec<String>,
    pub config: bool,
}

impl SlamOption {
    pub fn supports(&self, source: &str) -> bool {
        self.sources.is_empty() || self.sources.iter().any(|entry| entry == source)
    }

    pub fn label(&self) -> String {
        if self.algorithm.is_empty() {
            self.name.clone()
        } else {
            self.algorithm.clone()
        }
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Stack {
    pub name: String,
    pub state: String,
    pub origin: Option<String>,
    pub preset: Option<String>,
}

impl Stack {
    pub fn running(&self) -> bool {
        self.state == "running"
    }

    pub fn active(&self) -> bool {
        self.running() || self.state == "stopping"
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Mapping {
    pub epoch: u64,
    pub frame: String,
    pose: Option<Pose>,
    pub initialized: bool,
    pub length: f64,
    pub voxels: usize,
    pub run: Option<String>,
    pub stacks: StackNames,
    pub slam: Option<String>,
    pub algorithm: Option<String>,
    pub save_mode: Option<String>,
    pub slam_options: Vec<SlamOption>,
    pub save: SaveStatus,
    pub playback: Playback,
    pub waypoints: Option<WaypointStatus>,
    teleop: Option<Teleop>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct WaypointStatus {
    pub done: usize,
    pub total: Option<usize>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Teleop {
    active: bool,
    locked: bool,
    busy: bool,
    max_v: f64,
    max_w: f64,
}

#[derive(Clone, Deserialize)]
struct Pose {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct StackNames {
    pub sim: String,
    pub waypoints: String,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct SaveStatus {
    pub state: String,
    pub name: Option<String>,
    pub step: Option<String>,
    pub code: Option<String>,
}

impl SaveStatus {
    pub fn message(&self) -> String {
        let name = self.name.as_deref().unwrap_or("map");
        match self.state.as_str() {
            "running" => format!(
                "Saving {name} · {}",
                self.step.as_deref().unwrap_or("starting")
            ),
            "done" => format!("Saved {name}"),
            "failed" => format!("Save failed · {}", self.code.as_deref().unwrap_or(name)),
            _ => String::new(),
        }
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Playback {
    pub available: bool,
    pub state: String,
    pub bag: Option<String>,
    pub name: Option<String>,
    pub paused: bool,
    pub finished: bool,
    pub position: f64,
    pub duration: f64,
    pub rate: Option<f64>,
    pub rates: Vec<f64>,
    pub slam_ready: bool,
    pub needs_slam_restart: bool,
    pub catching_up: bool,
    pub scan_slams: Vec<String>,
    pub scans: bool,
}

impl Playback {
    pub fn active(&self) -> bool {
        matches!(self.state.as_str(), "running" | "stopping")
    }
}

pub(crate) fn set_stack(
    api: &Api,
    name: &str,
    stop: bool,
    origin: &str,
    preset: Option<&str>,
    bag: Option<&str>,
) -> Result<(), String> {
    let name = segment(name);
    let path = format!("/api/stacks/{name}/{}", if stop { "stop" } else { "start" });
    let mut query = Vec::new();
    if !stop {
        query.push(("origin", origin));
        if let Some(preset) = preset {
            query.push(("preset", preset));
        }
        if let Some(bag) = bag {
            query.push(("bag", bag));
        }
    }
    api.post::<Value>(&path, &query, None).map(|_| ())
}

pub(crate) fn save(api: &Api, name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("Enter a map name".into());
    }
    api.post::<Value>("/api/mapping/save", &[("name", name.trim())], None)
        .map(|_| ())
}

pub(crate) fn import_scene(
    api: &Api,
    name: &str,
    path: &Path,
    spawn: &str,
) -> Result<NamedOption, String> {
    if name.is_empty()
        || name.len() > 48
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(
            "Enter a scene name with up to 48 letters, digits, dashes or underscores.".into(),
        );
    }
    let limit = match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("sdf") => 8 * 1024 * 1024,
        Some("zip") => 256 * 1024 * 1024,
        _ => return Err("Choose a local .sdf file or .zip scene package.".into()),
    };
    if !path.is_absolute() {
        return Err("Enter an absolute path to the scene file.".into());
    }
    let file = std::fs::metadata(path).map_err(|error| format!("Read scene file: {error}"))?;
    if !file.is_file() || file.len() == 0 || file.len() > limit {
        return Err(
            "The scene must be a nonempty file. SDF is limited to 8 MiB and ZIP to 256 MiB.".into(),
        );
    }
    let [x, y, z, yaw] = scene_spawn(spawn)?.map(|value| value.to_string());
    let response = api.post_files(
        "/api/mapping/import",
        &[
            ("name", name),
            ("x", &x),
            ("y", &y),
            ("z", &z),
            ("yaw", &yaw),
        ],
        &[("file", path)],
    )?;
    serde_json::from_value(response).map_err(|error| format!("Invalid imported scene: {error}"))
}

fn scene_spawn(input: &str) -> Result<[f64; 4], String> {
    if input.trim().is_empty() {
        return Ok([0.0, 0.0, 0.1, 0.0]);
    }
    let error = || "Enter four finite spawn values for x, y, z and yaw in degrees.".to_owned();
    let position = input
        .split(',')
        .map(|value| value.trim().parse::<f64>().map_err(|_| error()))
        .collect::<Result<Vec<_>, _>>()?;
    let [x, y, z, yaw]: [f64; 4] = position.try_into().map_err(|_| error())?;
    let pose = [x, y, z, yaw.to_radians()];
    if pose
        .iter()
        .any(|value| !value.is_finite() || value.abs() > 1_000_000.0)
    {
        return Err(error());
    }
    Ok(pose)
}

#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    pub stacks: Arc<[Stack]>,
    pub mapping: Mapping,
    pub scene: CloudScene,
    pub connected: bool,
    pub error: Option<String>,
    stacks_received: Option<Instant>,
    mapping_received: Option<Instant>,
}

impl Snapshot {
    pub fn stack(&self, name: &str) -> Option<&Stack> {
        self.stacks.iter().find(|stack| stack.name == name)
    }

    pub fn sim(&self) -> Option<&Stack> {
        let sim = self.mapping.stacks.sim.as_str();
        self.stack(if sim.is_empty() { "sim" } else { sim })
    }

    pub fn active_slam(&self) -> Option<&Stack> {
        self.stacks.iter().find(|stack| {
            stack.active()
                && (self.mapping.slam.as_deref() == Some(stack.name.as_str())
                    || self
                        .mapping
                        .slam_options
                        .iter()
                        .any(|slam| slam.name == stack.name))
        })
    }

    pub fn can_save(&self) -> bool {
        self.connected
            && self.active_slam().is_some_and(|stack| stack.running())
            && self.mapping.initialized
            && self.mapping.save.state != "running"
            && !self.mapping.playback.catching_up
    }

    fn drive_status(&self) -> Option<&Teleop> {
        let teleop = self.mapping.teleop.as_ref()?;
        let fresh =
            |received: Option<Instant>, age| received.is_some_and(|time| time.elapsed() < age);
        let owned_mapping_stack =
            |stack: &Stack| stack.running() && stack.origin.as_deref() == Some("mapping");
        if !self.connected
            || !fresh(self.stacks_received, Duration::from_millis(1200))
            || !fresh(self.mapping_received, Duration::from_millis(700))
            || !self.sim().is_some_and(owned_mapping_stack)
            || !self.active_slam().is_some_and(owned_mapping_stack)
            || !self.mapping.initialized
            || self.mapping.playback.active()
            || self.stacks.iter().any(|stack| {
                stack.active()
                    && (stack.name == self.mapping.stacks.waypoints
                        || matches!(stack.name.as_str(), "sim_gui" | "navigation")
                        || stack.origin.as_deref() == Some("navigation"))
            })
            || teleop.busy
            || !teleop.max_v.is_finite()
            || !teleop.max_w.is_finite()
            || teleop.max_v <= 0.0
            || teleop.max_w <= 0.0
        {
            return None;
        }
        Some(teleop)
    }

    fn drive_velocity(&self, direction: Direction, beginning: bool) -> Option<(f64, f64)> {
        let teleop = self.drive_status()?;
        if teleop.locked || (beginning && teleop.active) {
            return None;
        }
        let speed = 0.25_f64.min(teleop.max_v);
        let turn = 0.4_f64.min(teleop.max_w);
        Some(match direction {
            Direction::Forward => (speed, 0.0),
            Direction::Reverse => (-speed, 0.0),
            Direction::Left => (0.0, turn),
            Direction::Right => (0.0, -turn),
        })
    }
}

pub(crate) struct Stream {
    stop: Arc<AtomicBool>,
    snapshot: Arc<Mutex<Snapshot>>,
}

impl Stream {
    pub fn start(api: &Api) -> Self {
        let worker_origin = api.origin().to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let worker_stop = stop.clone();
        let worker_snapshot = snapshot.clone();
        thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                let result = run(&worker_origin, &worker_stop, &worker_snapshot);
                {
                    let mut snapshot = worker_snapshot.lock().unwrap();
                    snapshot.connected = false;
                    snapshot.error = result.err();
                }
                for _ in 0..10 {
                    if worker_stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
        Self { stop, snapshot }
    }

    pub fn manual_drive(&self, api: &Api) -> DriveSource {
        DriveSource {
            api: api.clone(),
            snapshot: self.snapshot.clone(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().unwrap().clone()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn connect_stream(origin: &str) -> Result<WebSocket<TcpStream>, String> {
    let authority = origin
        .strip_prefix("http://")
        .ok_or("The AutoNav stream requires a local HTTP URL")?;
    let address = if authority
        .rsplit_once(':')
        .is_some_and(|(_, port)| port.parse::<u16>().is_ok())
    {
        authority.to_owned()
    } else {
        format!("{authority}:80")
    };
    let socket = address
        .to_socket_addrs()
        .map_err(|error| error.to_string())?
        .find_map(|address| TcpStream::connect_timeout(&address, Duration::from_millis(500)).ok())
        .ok_or("Could not connect to the AutoNav stream")?;
    socket
        .set_read_timeout(Some(Duration::from_millis(500)))
        .and_then(|_| socket.set_write_timeout(Some(Duration::from_millis(500))))
        .map_err(|error| error.to_string())?;
    let mut config = WebSocketConfig::default();
    config.max_message_size = Some(32 * 1024 * 1024);
    config.max_frame_size = config.max_message_size;
    let (ws, _) = tungstenite::client::client_with_config(
        format!("ws://{authority}/ws"),
        socket,
        Some(config),
    )
    .map_err(|error| error.to_string())?;
    Ok(ws)
}

fn run(origin: &str, stop: &AtomicBool, snapshot: &Mutex<Snapshot>) -> Result<(), String> {
    let mut ws = connect_stream(origin)?;
    subscribe(&mut ws)?;

    let mut mapping = Mapping::default();
    let mut stacks: Arc<[Stack]> = Arc::from([]);
    let mut points = StreamPoints::default();
    let mut scene = CloudScene::default();
    let mut next_publish = Instant::now();
    let mut last_message = Instant::now();
    let mut stacks_received = None;
    let mut mapping_received = None;
    while !stop.load(Ordering::Relaxed) {
        match ws.read() {
            Ok(Message::Text(text)) => {
                last_message = Instant::now();
                let message: Value =
                    serde_json::from_str(&text).map_err(|error| error.to_string())?;
                match message.get("type").and_then(Value::as_str) {
                    Some("status") => {
                        if let Some(entries) = message.get("stacks") {
                            stacks = serde_json::from_value::<Vec<Stack>>(entries.clone())
                                .map_err(|error| error.to_string())?
                                .into();
                            stacks_received = Some(Instant::now());
                        }
                    }
                    Some("mapping") => {
                        mapping =
                            serde_json::from_value(message).map_err(|error| error.to_string())?;
                        mapping_received = Some(Instant::now());
                    }
                    Some("mapping_reset") => {
                        points.reset(message.get("epoch").and_then(Value::as_u64));
                        scene = CloudScene::default();
                    }
                    _ => {}
                }
            }
            Ok(Message::Binary(data)) => {
                last_message = Instant::now();
                if let Err(error) = points.apply(&data) {
                    match error {
                        FrameError::Gap => {
                            points.reset(None);
                            scene = CloudScene::default();
                            subscribe(&mut ws)?;
                        }
                        FrameError::Malformed => {
                            return Err("Invalid AutoNav point-cloud frame".into());
                        }
                    }
                }
            }
            Ok(Message::Close(_)) => return Err("AutoNav closed the point-cloud stream".into()),
            Ok(Message::Ping(_)) => ws.flush().map_err(|error| error.to_string())?,
            Ok(_) => {}
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if last_message.elapsed() > Duration::from_secs(5) {
                    return Err("AutoNav point-cloud stream timed out".into());
                }
            }
            Err(error) => return Err(error.to_string()),
        }
        if mapping_received.is_some() && Instant::now() >= next_publish {
            next_publish = Instant::now() + Duration::from_millis(150);
            points.publish(&mut scene);
            scene.pose = mapping
                .pose
                .as_ref()
                .filter(|_| points.epoch == Some(mapping.epoch))
                .map(|pose| [pose.x, pose.y, pose.z]);
            let mut latest = snapshot.lock().unwrap();
            *latest = Snapshot {
                stacks: stacks.clone(),
                mapping: mapping.clone(),
                scene: scene.clone(),
                connected: true,
                error: None,
                stacks_received,
                mapping_received,
            };
        }
    }
    let _ = ws.close(None);
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum Direction {
    Forward,
    Reverse,
    Left,
    Right,
}

#[derive(Clone)]
pub(crate) struct DriveSource {
    api: Api,
    snapshot: Arc<Mutex<Snapshot>>,
}

impl DriveSource {
    pub fn matches(&self, other: &Self) -> bool {
        self.api.id() == other.api.id() && Arc::ptr_eq(&self.snapshot, &other.snapshot)
    }

    pub fn ready(&self, beginning: bool) -> bool {
        self.velocity(Direction::Forward, beginning).is_some()
    }

    pub fn can_unlock(&self) -> bool {
        !self.api.stopped()
            && self
                .snapshot
                .lock()
                .unwrap()
                .drive_status()
                .is_some_and(|teleop| teleop.locked)
    }

    fn velocity(&self, direction: Direction, beginning: bool) -> Option<(f64, f64)> {
        if self.api.stopped() {
            return None;
        }
        self.snapshot
            .lock()
            .unwrap()
            .drive_velocity(direction, beginning)
    }

    pub fn hold(&self, direction: Direction) -> Option<DriveHold> {
        self.velocity(direction, true)?;
        let lease = Arc::new(DriveLease {
            held: AtomicBool::new(true),
            renewed: Mutex::new(Instant::now()),
        });
        let source = self.clone();
        let worker = lease.clone();
        thread::spawn(move || {
            let _ = drive_socket(&source, direction, &worker);
            worker.held.store(false, Ordering::Release);
        });
        Some(DriveHold { lease })
    }
}

struct DriveLease {
    held: AtomicBool,
    renewed: Mutex<Instant>,
}

impl DriveLease {
    fn active(&self) -> bool {
        self.held.load(Ordering::Acquire)
            && self.renewed.lock().unwrap().elapsed() < Duration::from_millis(280)
    }
}

pub(crate) struct DriveHold {
    lease: Arc<DriveLease>,
}

impl DriveHold {
    pub fn renew(&self) -> bool {
        if !self.lease.active() {
            return false;
        }
        *self.lease.renewed.lock().unwrap() = Instant::now();
        true
    }
}

impl Drop for DriveHold {
    fn drop(&mut self) {
        self.lease.held.store(false, Ordering::Release);
    }
}

fn drive_socket(
    source: &DriveSource,
    direction: Direction,
    lease: &DriveLease,
) -> Result<(), String> {
    if !lease.active() {
        return Ok(());
    }
    let mut socket = connect_stream(source.api.origin())?;
    socket
        .get_mut()
        .set_read_timeout(Some(Duration::from_millis(25)))
        .and_then(|_| {
            socket
                .get_mut()
                .set_write_timeout(Some(Duration::from_millis(100)))
        })
        .map_err(|error| error.to_string())?;
    let mut next = Instant::now();
    let mut beginning = true;
    while lease.active() {
        let Some((v, w)) = source.velocity(direction, beginning) else {
            break;
        };
        if Instant::now() >= next {
            // A delayed handshake or a release during a status read must not start motion.
            if !lease.active() || source.api.stopped() {
                break;
            }
            socket
                .send(Message::Text(
                    json!({"type":"teleop","v":v,"w":w}).to_string(),
                ))
                .map_err(|error| error.to_string())?;
            beginning = false;
            next = Instant::now() + Duration::from_millis(100);
        }
        match socket.read() {
            Ok(Message::Close(_)) => break,
            Ok(Message::Ping(_)) => socket.flush().map_err(|error| error.to_string())?,
            Ok(_) => {}
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    // The service releases motion for this WebSocket owner on connection close.
    let _ = socket.close(None);
    Ok(())
}

fn subscribe(ws: &mut WebSocket<TcpStream>) -> Result<(), String> {
    ws.send(Message::Text(
        json!({"type": "subscribe", "streams": ["mapping"]}).to_string(),
    ))
    .map_err(|error| error.to_string())
}

const MAX_MAP_POINTS: usize = 1_000_000;
const MAX_PATH_POINTS: usize = 100_000;
const MAX_SCAN_POINTS: usize = 80_000;

#[derive(Default)]
struct StreamPoints {
    epoch: Option<u64>,
    map: PointBuffer,
    scan: PointBuffer,
    path: PointBuffer,
}

#[derive(Default)]
struct PointBuffer {
    offset: usize,
    visible: Vec<[f32; 3]>,
    dirty: bool,
}

#[derive(Deserialize)]
struct BinaryHeader {
    #[serde(rename = "type")]
    kind: String,
    epoch: u64,
    #[serde(default)]
    offset: usize,
    count: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum FrameError {
    Gap,
    Malformed,
}

impl StreamPoints {
    fn reset(&mut self, epoch: Option<u64>) {
        *self = Self {
            epoch,
            ..Self::default()
        };
    }

    fn apply(&mut self, frame: &[u8]) -> Result<(), FrameError> {
        let (header, data) = parse_frame(frame)?;
        if self.epoch != Some(header.epoch) {
            return Ok(());
        }
        let (buffer, limit) = match header.kind.as_str() {
            "map" => (&mut self.map, MAX_MAP_POINTS),
            "est" => (&mut self.path, MAX_PATH_POINTS),
            "scan" => {
                self.scan.visible.clear();
                self.scan.offset = 0;
                (&mut self.scan, MAX_SCAN_POINTS)
            }
            _ => return Ok(()),
        };
        if header.kind != "scan" && header.offset != buffer.offset {
            return Err(FrameError::Gap);
        }
        buffer.offset = buffer
            .offset
            .checked_add(header.count)
            .ok_or(FrameError::Malformed)?;
        let remaining = limit.saturating_sub(buffer.visible.len());
        buffer
            .visible
            .extend(data.chunks_exact(12).take(remaining).filter_map(|point| {
                let xyz = std::array::from_fn(|axis| {
                    let start = axis * 4;
                    f32::from_le_bytes(point[start..start + 4].try_into().unwrap())
                });
                xyz.iter()
                    .all(|coordinate| coordinate.is_finite())
                    .then_some(xyz)
            }));
        buffer.dirty |= remaining != 0;
        Ok(())
    }

    fn publish(&mut self, scene: &mut CloudScene) {
        for (buffer, dst) in [
            (&mut self.map, &mut scene.map),
            (&mut self.scan, &mut scene.scan),
            (&mut self.path, &mut scene.trajectory),
        ] {
            if std::mem::take(&mut buffer.dirty) {
                *dst = Arc::from(buffer.visible.as_slice());
            }
        }
    }
}

fn parse_frame(frame: &[u8]) -> Result<(BinaryHeader, &[u8]), FrameError> {
    let bytes = frame.get(..4).ok_or(FrameError::Malformed)?;
    let len = u32::from_le_bytes(bytes.try_into().unwrap()) as usize;
    let end = 4usize.checked_add(len).ok_or(FrameError::Malformed)?;
    let header = frame.get(4..end).ok_or(FrameError::Malformed)?;
    let header: BinaryHeader = serde_json::from_slice(header).map_err(|_| FrameError::Malformed)?;
    let data = &frame[end..];
    if header.count.checked_mul(12) != Some(data.len()) {
        return Err(FrameError::Malformed);
    }
    Ok((header, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: &str, epoch: u64, offset: usize, points: &[[f32; 3]]) -> Vec<u8> {
        let header = json!({"type": kind, "epoch": epoch, "offset": offset, "count": points.len()})
            .to_string();
        let mut bytes = (header.len() as u32).to_le_bytes().to_vec();
        bytes.extend(header.as_bytes());
        bytes.extend(
            points
                .iter()
                .flatten()
                .flat_map(|value| value.to_le_bytes()),
        );
        bytes
    }

    fn drive_snapshot() -> Snapshot {
        let now = Instant::now();
        Snapshot {
            stacks: serde_json::from_value::<Vec<Stack>>(json!([
                {"name":"sim","state":"running","origin":"mapping"},
                {"name":"slam","state":"running","origin":"mapping"}
            ]))
            .unwrap()
            .into(),
            mapping: serde_json::from_value(json!({
                "initialized":true,"slam":"slam","stacks":{"sim":"sim","waypoints":"waypoints"},
                "teleop":{"max_v":0.20,"max_w":0.30}
            }))
            .unwrap(),
            connected: true,
            stacks_received: Some(now),
            mapping_received: Some(now),
            ..Snapshot::default()
        }
    }

    #[test]
    fn drive_requires_fresh_mapping_ownership_and_idle_autonomous_controls() {
        let mut snapshot = drive_snapshot();
        assert_eq!(
            snapshot.drive_velocity(Direction::Forward, true),
            Some((0.2, 0.0))
        );
        assert_eq!(
            snapshot.drive_velocity(Direction::Left, true),
            Some((0.0, 0.3))
        );
        snapshot.mapping.teleop.as_mut().unwrap().busy = true;
        assert!(snapshot.drive_velocity(Direction::Forward, false).is_none());
        snapshot.mapping.teleop.as_mut().unwrap().busy = false;
        snapshot.mapping_received = Some(Instant::now() - Duration::from_secs(2));
        assert!(snapshot.drive_velocity(Direction::Forward, false).is_none());
        snapshot = drive_snapshot();
        let mut stacks = snapshot.stacks.to_vec();
        stacks.push(Stack {
            name: "custom_nav".into(),
            state: "running".into(),
            origin: Some("navigation".into()),
            preset: None,
        });
        snapshot.stacks = stacks.into();
        assert!(snapshot.drive_velocity(Direction::Forward, true).is_none());
        let mut snapshot = drive_snapshot();
        snapshot.mapping.teleop.as_mut().unwrap().active = true;
        assert!(snapshot.drive_velocity(Direction::Forward, true).is_none());
    }

    #[test]
    fn manual_drive_closes_on_release_stop_or_missing_heartbeat() {
        use std::{net::TcpListener, sync::mpsc};

        #[derive(Clone, Copy)]
        enum End {
            Release,
            Stop,
            Expiry,
        }

        for end in [End::Release, End::Stop, End::Expiry] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let source = DriveSource {
                api: api.clone(),
                snapshot: Arc::new(Mutex::new(drive_snapshot())),
            };
            let (ready, commands) = mpsc::channel();
            let server = thread::spawn(move || {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut server = tungstenite::accept(socket).unwrap();
                for _ in 0..2 {
                    let command: Value =
                        serde_json::from_str(&server.read().unwrap().into_text().unwrap()).unwrap();
                    assert_eq!(command, json!({"type":"teleop","v":0.2,"w":0.0}));
                    ready.send(()).unwrap();
                }
                loop {
                    match server.read().unwrap() {
                        Message::Close(_) => break,
                        Message::Text(_) if matches!(end, End::Expiry) => {}
                        other => panic!("Expected the motion socket to close, received {other:?}"),
                    }
                }
            });

            let hold = source.hold(Direction::Forward).unwrap();
            commands.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(hold.renew());
            commands.recv_timeout(Duration::from_secs(2)).unwrap();
            match end {
                End::Release => {
                    drop(hold);
                    server.join().unwrap();
                }
                End::Stop => {
                    api.latch_stop();
                    assert!(source.hold(Direction::Forward).is_none());
                    server.join().unwrap();
                }
                End::Expiry => {
                    server.join().unwrap();
                    assert!(!hold.renew());
                }
            }
        }
    }

    #[test]
    fn scene_placement_uses_degrees_and_validates_finite_coordinates() {
        assert_eq!(scene_spawn("").unwrap(), [0.0, 0.0, 0.1, 0.0]);
        assert_eq!(
            scene_spawn("1, -2, 0.5, 90").unwrap(),
            [1.0, -2.0, 0.5, std::f64::consts::FRAC_PI_2]
        );
        assert!(scene_spawn("1, 2, NaN, 4").is_err());
        assert!(scene_spawn("1, 2, 3").is_err());
    }

    #[test]
    fn stream_subscribes_and_publishes_the_server_snapshot() {
        use std::{net::TcpListener, sync::mpsc};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let (done, keep_open) = mpsc::channel();
        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut server = tungstenite::accept(socket).unwrap();
            let subscription: Value =
                serde_json::from_str(&server.read().unwrap().into_text().unwrap()).unwrap();
            assert_eq!(
                subscription,
                json!({"type":"subscribe","streams":["mapping"]})
            );
            let status = json!({"type":"status","stacks":[{"name":"slam","state":"running","origin":"mapping"}]});
            let mapping = json!({"type":"mapping","epoch":7,"slam":"slam","initialized":true,"pose":{"x":1.0,"y":2.0,"z":3.0}});
            let reset = json!({"type":"mapping_reset","epoch":7});
            for message in [status, mapping, reset] {
                server.send(Message::Text(message.to_string())).unwrap();
            }
            server
                .send(Message::Binary(frame("map", 7, 0, &[[1.0, 2.0, 3.0]])))
                .unwrap();
            keep_open.recv_timeout(Duration::from_secs(3)).unwrap();
        });

        let stream = Stream::start(&api);
        let deadline = Instant::now() + Duration::from_secs(2);
        let latest = loop {
            let snapshot = stream.snapshot();
            if !snapshot.scene.map.is_empty() || Instant::now() >= deadline {
                break snapshot;
            }
            thread::sleep(Duration::from_millis(10));
        };
        done.send(()).unwrap();
        server.join().unwrap();
        assert!(latest.can_save(), "{:?}", latest.error);
        assert_eq!(latest.scene.map.as_ref(), &[[1.0, 2.0, 3.0]]);
        assert_eq!(latest.scene.pose, Some([1.0, 2.0, 3.0]));
    }

    #[test]
    fn cloud_epochs_reject_old_data_and_report_missing_deltas() {
        let mut points = StreamPoints::default();
        points.reset(Some(2));
        points.apply(&frame("map", 1, 0, &[[1.0; 3]])).unwrap();
        points.apply(&frame("map", 2, 0, &[[2.0; 3]])).unwrap();
        assert_eq!(
            points.apply(&frame("map", 2, 2, &[[3.0; 3]])),
            Err(FrameError::Gap)
        );
        points.apply(&frame("map", 2, 1, &[[4.0; 3]])).unwrap();
        let mut scene = CloudScene::default();
        points.publish(&mut scene);
        assert_eq!(scene.map.as_ref(), &[[2.0; 3], [4.0; 3]]);
    }

    #[test]
    fn scans_replace_current_points_and_truncated_frames_are_rejected() {
        let mut points = StreamPoints::default();
        points.reset(Some(1));
        points.apply(&frame("scan", 1, 0, &[[1.0; 3]])).unwrap();
        let mut next = frame("scan", 1, 0, &[[2.0; 3]]);
        points.apply(&next).unwrap();
        next.pop();
        assert_eq!(points.apply(&next), Err(FrameError::Malformed));
        let mut scene = CloudScene::default();
        points.publish(&mut scene);
        assert_eq!(scene.scan.as_ref(), &[[2.0; 3]]);
    }
}
