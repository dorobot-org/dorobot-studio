use dorobot_studio_core::{
    arp_backend::{
        send_emergency_stop, ArpMotionFence, ArpRemoteBackend, ArpRemoteControl, ArpState,
        ArpWsClient, RobotCapabilities, TeleopMode,
    },
    guided_session::{
        preview_topic, recorder_command_topic, recorder_status_topic, tracking_status_topic,
        xr_gesture_topic, PreviewFrame, RecorderCmd, RecorderStatus, TrackingStatus,
        XrGestureEvent,
    },
    robot_state::{parse_robot_state, robot_state_topic, RobotStateMsg},
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};
use zenoh::{
    handlers::{RingChannel, RingChannelHandler},
    pubsub::Subscriber,
    sample::Sample,
    Wait,
};

pub fn background<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<Receiver<Result<T, String>>, String> {
    let (send, receive) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = send.send(work());
        })
        .map_err(|error| format!("Could not start {name} request ({error})"))?;
    Ok(receive)
}

pub fn poll<T>(pending: &mut Option<Receiver<Result<T, String>>>) -> Option<Result<T, String>> {
    let result = match pending.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Err("The background request ended unexpectedly".into()),
    };
    *pending = None;
    Some(result)
}

type Subscription = Subscriber<RingChannelHandler<Sample>>;
/// VR gestures, oldest first, each with the `Instant` it reached Studio.
type GestureQueue = Arc<Mutex<VecDeque<(XrGestureEvent, Instant)>>>;
const GESTURE_QUEUE: usize = 16;

/// IDs become Zenoh key segments, so they must not carry separators or wildcards.
pub(crate) fn valid_key_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub struct RecorderLink {
    session: zenoh::Session,
    pub device_id: String,
    status: Subscription,
    tracking: Subscription,
    preview: Subscription,
    _gesture: Subscriber<()>,
    gestures: GestureQueue,
    robot: Option<Subscription>,
}

impl RecorderLink {
    pub fn open(endpoint: &str, device_id: String) -> Result<Self, String> {
        if !valid_key_id(&device_id) {
            return Err(
                "Enter a device ID using letters, numbers, dots, hyphens or underscores".into(),
            );
        }
        let endpoints =
            serde_json::to_string(&[endpoint.trim()]).map_err(|error| error.to_string())?;
        let mut config = zenoh::Config::default();
        for (key, value) in [
            ("mode", r#""client""#),
            ("connect/endpoints", endpoints.as_str()),
            ("connect/timeout_ms", "1500"),
            ("scouting/multicast/enabled", "false"),
            ("scouting/gossip/enabled", "false"),
        ] {
            config
                .insert_json5(key, value)
                .map_err(|_| "Check the Zenoh endpoint (for example tcp/localhost:7447)")?;
        }
        let session = zenoh::open(config).wait().map_err(|_| {
            "Could not connect to recorder telemetry. Check the Zenoh endpoint and network"
        })?;
        Self::from_session(session, device_id)
    }

    pub(crate) fn from_session(session: zenoh::Session, device_id: String) -> Result<Self, String> {
        let declare = |key: String, depth| {
            session
                .declare_subscriber(key)
                .with(RingChannel::new(depth))
                .wait()
                .map_err(|_| "Could not subscribe to recorder telemetry".to_string())
        };
        let gestures = GestureQueue::default();
        let queue = Arc::clone(&gestures);
        let gesture = session
            .declare_subscriber(xr_gesture_topic(&device_id))
            .callback(move |sample| {
                // Stamp the arrival: the panel polls only while it is shown.
                let received = Instant::now();
                let Some(event) = read_json(&sample, 4096) else {
                    return;
                };
                let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
                if queue.len() == GESTURE_QUEUE {
                    queue.pop_front();
                }
                queue.push_back((event, received));
            })
            .wait()
            .map_err(|_| "Could not subscribe to recorder telemetry".to_string())?;
        Ok(Self {
            status: declare(recorder_status_topic(&device_id), 32)?,
            tracking: declare(tracking_status_topic(&device_id), 1)?,
            preview: declare(preview_topic(&device_id, "*"), 64)?,
            _gesture: gesture,
            gestures,
            robot: None,
            session,
            device_id,
        })
    }

    pub fn session(&self) -> zenoh::Session {
        self.session.clone()
    }

    pub fn emergency_stop(&self, robot_id: String) -> Result<Receiver<Result<(), String>>, String> {
        let session = self.session();
        background("robot stop", move || {
            send_emergency_stop(&session, &robot_id).map_err(|error| error.to_string())
        })
    }

    pub fn publish(&self, command: RecorderCmd) -> Result<Receiver<Result<(), String>>, String> {
        self.publish_after(command, None)
    }

    pub fn publish_after(
        &self,
        command: RecorderCmd,
        previous: Option<Receiver<Result<(), String>>>,
    ) -> Result<Receiver<Result<(), String>>, String> {
        let session = self.session();
        let topic = recorder_command_topic(&self.device_id);
        background("recorder command", move || {
            if let Some(previous) = previous {
                // Preserve ordering even if Studio is no longer polling the panel.
                let _ = previous.recv();
            }
            let payload = serde_json::to_vec(&command).map_err(|error| error.to_string())?;
            session
                .put(topic, payload)
                .encoding(zenoh::bytes::Encoding::APPLICATION_JSON)
                .congestion_control(zenoh::qos::CongestionControl::Block)
                .wait()
                .map_err(|_| {
                    "Could not send the recorder command. Check the Zenoh connection".into()
                })
        })
    }

    pub fn statuses(&self) -> impl Iterator<Item = RecorderStatus> + '_ {
        std::iter::from_fn(|| self.status.try_recv().ok().flatten())
            .take(32)
            .filter_map(|sample| read_json(&sample, 64 * 1024))
    }

    pub fn tracking(&self) -> Option<TrackingStatus> {
        read_json(&self.tracking.try_recv().ok().flatten()?, 4096)
    }

    /// Drain the queued VR gestures, oldest first, each with the `Instant` it arrived.
    pub fn gestures(&self) -> Vec<(XrGestureEvent, Instant)> {
        self.gestures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Follow the robot gate's `robot.state` stream, replacing any earlier robot.
    pub fn watch_robot(&mut self, robot_id: &str) -> Result<(), String> {
        if !valid_key_id(robot_id) {
            return Err(
                "Enter a robot ID using letters, numbers, dots, hyphens or underscores".into(),
            );
        }
        self.robot = Some(
            self.session
                .declare_subscriber(robot_state_topic(robot_id))
                .with(RingChannel::new(8))
                .wait()
                .map_err(|_| "Could not subscribe to the robot state".to_string())?,
        );
        Ok(())
    }

    /// Drain the queued `robot.state` messages and return the newest valid one.
    pub fn robot_state(&self) -> Option<RobotStateMsg> {
        let robot = self.robot.as_ref()?;
        std::iter::from_fn(|| robot.try_recv().ok().flatten())
            .take(8)
            .filter_map(|sample| parse_robot_state(&sample.payload().to_bytes()))
            .last()
    }

    pub fn previews(&self) -> impl Iterator<Item = PreviewFrame> + '_ {
        std::iter::from_fn(|| self.preview.try_recv().ok().flatten())
            .take(64)
            .filter_map(|sample| {
                if sample.payload().len() > 256 * 1024 {
                    return None;
                }
                let camera = sample.key_expr().as_str().rsplit('/').next()?;
                let jpeg = sample.payload().to_bytes();
                if jpeg_dimensions(&jpeg) != Some((320, 240)) {
                    return None;
                }
                Some(PreviewFrame {
                    camera: camera.into(),
                    jpeg: jpeg.into_owned(),
                })
            })
    }
}

fn read_json<T: serde::de::DeserializeOwned>(sample: &Sample, max_bytes: usize) -> Option<T> {
    (sample.payload().len() <= max_bytes)
        .then(|| serde_json::from_slice(&sample.payload().to_bytes()).ok())
        .flatten()
}

// Check the dimensions before allocating a decoded image. JPEG frame headers
// precede the scan and encode height and width as big-endian values.
fn jpeg_dimensions(jpeg: &[u8]) -> Option<(u16, u16)> {
    let mut rest = jpeg.strip_prefix(&[0xff, 0xd8])?;
    while let Some(next) = rest.strip_prefix(&[0xff]) {
        rest = next;
        let (&marker, after_marker) = rest.split_first()?;
        rest = after_marker;
        if marker == 0xff {
            continue;
        }
        if matches!(marker, 0xd9 | 0xda) {
            return None;
        }
        let length = u16::from_be_bytes(rest.get(..2)?.try_into().ok()?) as usize;
        let segment = rest.get(2..length)?;
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let height = u16::from_be_bytes(segment.get(1..3)?.try_into().ok()?);
            let width = u16::from_be_bytes(segment.get(3..5)?.try_into().ok()?);
            return Some((width, height));
        }
        rest = rest.get(length..)?;
    }
    None
}

#[derive(Clone, Debug)]
pub enum ControlAction {
    Connect,
    Claim,
    Reset,
    Enable(TeleopMode),
    Release,
    Estop,
}

pub struct ControlUpdate {
    pub action: Option<ControlAction>,
    pub generation: u64,
    pub state: ArpState,
    pub stopping: bool,
    pub result: Result<(), String>,
    /// This action opened the robot link: a `Connect`, or a `Claim` that had to reconnect.
    pub connected: bool,
    /// The advert the link read when `connected`; `None` for a robot without one (G1).
    pub capabilities: Option<RobotCapabilities>,
}

pub struct ControlLink {
    requests: SyncSender<(ControlAction, u64)>,
    fence: ArpMotionFence,
    priority_stop: SyncSender<()>,
    estop: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
    worker: thread::JoinHandle<()>,
    pub updates: Receiver<ControlUpdate>,
}

impl ControlLink {
    pub fn start(mut client: ArpWsClient) -> Result<Self, String> {
        let (requests, commands) = mpsc::sync_channel(1);
        let (updates, events) = mpsc::channel();
        let (priority_stop, urgent) = mpsc::sync_channel(1);
        let fence = client.motion_fence();
        let worker_fence = fence.clone();
        let send_stop = client.emergency_sender();
        thread::Builder::new()
            .name("orchestration-estop".into())
            .spawn(move || {
                while urgent.recv().is_ok() {
                    let _ = send_stop();
                }
            })
            .map_err(|error| format!("Could not start the robot stop worker ({error})"))?;
        let estop = Arc::new(AtomicBool::new(false));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let shutdown_requested = Arc::clone(&shutting_down);
        let stop_requested = Arc::clone(&estop);
        let heartbeat_stop = Arc::clone(&estop);
        let heartbeat_updates = updates.clone();
        let heartbeat_priority_stop = priority_stop.clone();
        let heartbeat_fence = fence.clone();
        client.on_heartbeat_failure(move |generation, error| {
            if let Some(generation) = heartbeat_fence.stop_if_current(generation) {
                let _ = heartbeat_updates.send(ControlUpdate {
                    action: None,
                    generation,
                    state: ArpState::Estopped,
                    stopping: true,
                    result: Err(format!("Robot heartbeat failed. {error}")),
                    connected: false,
                    capabilities: None,
                });
                heartbeat_stop.store(true, Ordering::Release);
                let _ = heartbeat_priority_stop.try_send(());
            }
        });
        let worker = thread::Builder::new()
            .name("orchestration-arp".into())
            .spawn(move || {
                let mut arp = ArpRemoteBackend::new(client);
                loop {
                    let mut generation = worker_fence.generation();
                    let action = if stop_requested.swap(false, Ordering::AcqRel) {
                        generation = worker_fence.generation();
                        let _ = commands.try_recv();
                        Some(ControlAction::Estop)
                    } else {
                        match commands.recv_timeout(Duration::from_millis(25)) {
                            Ok((action, requested)) if requested == generation => Some(action),
                            Ok(_) => continue,
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                if shutdown_requested.load(Ordering::Acquire) {
                                    let _ = arp.release_lease();
                                }
                                break;
                            }
                        }
                    };
                    if shutdown_requested.load(Ordering::Acquire)
                        && !matches!(action, Some(ControlAction::Estop))
                    {
                        let _ = arp.release_lease();
                        break;
                    }
                    arp.set_motion_generation(generation);
                    let reconnecting = arp.state() == ArpState::Disconnected;
                    let result = match &action {
                        Some(ControlAction::Connect) => arp.connect(),
                        Some(ControlAction::Claim) => arp.open_and_claim_lease(),
                        Some(ControlAction::Reset) => arp.stand_up_reset(),
                        Some(ControlAction::Enable(mode)) => arp.enable_teleop(mode.clone()),
                        Some(ControlAction::Release) => arp.release_lease(),
                        Some(ControlAction::Estop) => arp.emergency_stop(),
                        None => arp.maintain_lease(),
                    };
                    // Opening the link reads the robot's advert again, e.g. when Studio
                    // started before the gate or the gate closed an idle link.
                    let connected = arp.state() != ArpState::Disconnected
                        && match action {
                            Some(ControlAction::Connect) => true,
                            Some(ControlAction::Claim) => reconnecting,
                            _ => false,
                        };
                    let capabilities = connected.then(|| arp.capabilities().cloned()).flatten();
                    if (action.is_some() || result.is_err())
                        && updates
                            .send(ControlUpdate {
                                action,
                                generation,
                                state: arp.state(),
                                stopping: false,
                                result: result.map_err(|error| error.to_string()),
                                connected,
                                capabilities,
                            })
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|error| format!("Could not start the robot control worker ({error})"))?;
        Ok(Self {
            requests,
            fence,
            priority_stop,
            estop,
            shutting_down,
            worker,
            updates: events,
        })
    }

    pub fn request(&self, action: ControlAction) -> Result<(), String> {
        self.requests
            .try_send((action, self.generation()))
            .map_err(|_| "Robot control is busy or disconnected".into())
    }

    pub fn generation(&self) -> u64 {
        self.fence.generation()
    }

    pub fn stop(&self) {
        self.fence.stop();
        self.estop.store(true, Ordering::Release);
        let _ = self.priority_stop.try_send(());
    }

    pub fn shutdown(self) {
        self.shutting_down.store(true, Ordering::Release);
        drop(self.requests);
        let _ = self.worker.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::robot_state::{robot_state_topic, GatePhase, GateState};

    #[test]
    fn robot_state_stream_yields_the_newest_gate_state() {
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        let mut link = RecorderLink::from_session(session.clone(), "g1-lab-01".into()).unwrap();
        assert!(link.watch_robot("g1/*").is_err());
        link.watch_robot("g1-shelf-sim").unwrap();
        let envelope = |gate_state: &str, phase: &str| {
            serde_json::to_vec(&serde_json::json!({
                "stream": "robot.state",
                "schema": "robot.state.v1",
                "payload": {
                    "gate_state": gate_state, "phase": phase,
                    "robot_state": "RUNNING", "lease_holder": "studio",
                },
            }))
            .unwrap()
        };
        let topic = robot_state_topic("g1-shelf-sim");
        for payload in [
            envelope("LEASED", "NONE"),
            envelope("TELEOP", "APPROACH"),
            envelope("TELEOP", "FOLLOW"),
            b"not json".to_vec(),
        ] {
            session.put(&topic, payload).wait().unwrap();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        let newest = loop {
            if let Some(state) = link.robot_state() {
                break state;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no robot.state received"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(newest.gate_state, GateState::Teleop);
        assert_eq!(newest.phase, GatePhase::Follow);
        assert_eq!(link.robot_state(), None);
    }
}
