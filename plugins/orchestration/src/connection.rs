use dorobot_studio_core::{
    arp_backend::{
        new_stop_id, send_named_stop, ArpError, ArpMotionFence, ArpRemoteBackend, ArpRemoteControl,
        ArpState, ArpWsClient, HandbackStarted, RobotCapabilities, TeleopMode,
    },
    guided_session::{
        monotonic_ns, preview_topic, recorder_command_topic, recorder_status_topic,
        tracking_status_topic, xr_gesture_topic, PreviewFrame, RecorderCmd, RecorderStatus,
        TrackingStatus, XrGestureEvent,
    },
    robot_state::{
        parse_enable_refused, parse_mode_lost, parse_robot_state, robot_safety_event_topic,
        robot_state_topic, EnableRefused, ModeLost, NewestSent, RobotStateMsg,
    },
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc, Mutex, MutexGuard, PoisonError,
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
/// VR gestures, oldest first.
type GestureQueue = Arc<Mutex<VecDeque<ArrivedGesture>>>;
const GESTURE_QUEUE: usize = 16;

/// A VR gesture and when it reached Studio.
#[derive(Clone, Debug)]
pub struct ArrivedGesture {
    pub event: XrGestureEvent,
    pub received: Instant,
    /// The arrival on `CLOCK_MONOTONIC`, the clock of the event's `fired_ns` (same laptop).
    pub received_ns: Option<u64>,
}

/// The newest `robot.state` that nobody read yet.
#[derive(Clone, Debug)]
pub struct ArrivedState {
    pub state: RobotStateMsg,
    /// When the gate made it, or when it arrived if nobody can tell: its age counts from here.
    pub at: Instant,
    pub received: Instant,
    /// The stops that it and the unread messages before it named as the newest one.
    pub stops: VecDeque<String>,
}

/// So many of them are kept: the last ones count.
pub const STOPS_NAMED: usize = 16;

#[derive(Default)]
struct StateInbox {
    unread: Option<ArrivedState>,
    sent: NewestSent,
}

impl StateInbox {
    /// Keep the message unless a newer one came before it.
    fn put(&mut self, state: RobotStateMsg, at: Instant, received: Instant) {
        if !self.sent.admits(&state) {
            return;
        }
        let mut stops = self
            .unread
            .take()
            .map(|unread| unread.stops)
            .unwrap_or_default();
        let stop = state
            .robot
            .as_ref()
            .and_then(|robot| robot.stop_request.value());
        if let Some(stop) = stop.filter(|stop| stops.back() != Some(stop)) {
            if stops.len() == STOPS_NAMED {
                stops.pop_front();
            }
            stops.push_back(stop.clone());
        }
        self.unread = Some(ArrivedState {
            state,
            at,
            received,
            stops,
        });
    }
}

/// What the page reads of the gate's `robot.safety_event` stream.
#[derive(Clone, Debug)]
pub enum GateEvent {
    EnableRefused(EnableRefused),
    ModeLost(ModeLost),
}

/// A recorder status, and what only the answer to a discard adds to it.
#[derive(Clone, Debug, PartialEq)]
pub struct RecorderAnswer {
    pub status: RecorderStatus,
    pub kept: Option<KeptTake>,
}

/// The recorder moved a discarded take away instead of deleting it (`discard` with `kept`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptTake {
    /// From when the recorder may delete it, RFC 3339; none if it never does.
    pub until: Option<String>,
    /// The command that brings it back.
    pub recover: Option<String>,
}

impl RecorderAnswer {
    pub fn parse(payload: &[u8]) -> Option<Self> {
        #[derive(Deserialize)]
        struct Wire {
            #[serde(flatten)]
            status: RecorderStatus,
            // Read leniently: a malformed one is dropped, not the status.
            #[serde(default)]
            discard: Value,
        }
        let Wire { status, discard } = serde_json::from_slice(payload).ok()?;
        let text = |key: &str| discard[key].as_str().map(str::to_owned);
        let kept = (discard["kept"] == true).then(|| KeptTake {
            until: text("auto_delete_from"),
            recover: text("recover"),
        });
        Some(Self { status, kept })
    }
}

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
    robot: Option<(Subscriber<()>, Arc<Mutex<StateInbox>>)>,
    safety: Option<Subscription>,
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
                let received_ns = monotonic_ns();
                let Some(event) = read_json(&sample, 4096) else {
                    return;
                };
                let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
                if queue.len() == GESTURE_QUEUE {
                    queue.pop_front();
                }
                queue.push_back(ArrivedGesture {
                    event,
                    received,
                    received_ns,
                });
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
            safety: None,
            session,
            device_id,
        })
    }

    pub fn session(&self) -> zenoh::Session {
        self.session.clone()
    }

    pub fn emergency_stop(
        &self,
        robot_id: String,
        stop_id: String,
    ) -> Result<Receiver<Result<(), String>>, String> {
        let session = self.session();
        background("robot stop", move || {
            send_named_stop(&session, &robot_id, stop_id).map_err(|error| error.to_string())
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

    pub fn statuses(&self) -> impl Iterator<Item = RecorderAnswer> + '_ {
        std::iter::from_fn(|| self.status.try_recv().ok().flatten())
            .take(32)
            .filter(|sample| sample.payload().len() <= 64 * 1024)
            .filter_map(|sample| RecorderAnswer::parse(&sample.payload().to_bytes()))
    }

    pub fn tracking(&self) -> Option<TrackingStatus> {
        read_json(&self.tracking.try_recv().ok().flatten()?, 4096)
    }

    /// Drain the queued VR gestures, oldest first.
    pub fn gestures(&self) -> Vec<ArrivedGesture> {
        self.gestures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Follow the robot gate's `robot.state` and `robot.safety_event` streams, replacing any
    /// earlier robot.
    pub fn watch_robot(&mut self, robot_id: &str) -> Result<(), String> {
        if !valid_key_id(robot_id) {
            return Err(
                "Enter a robot ID using letters, numbers, dots, hyphens or underscores".into(),
            );
        }
        const FAILED: &str = "Could not subscribe to the robot state";
        let inbox = Arc::<Mutex<StateInbox>>::default();
        let arrived = Arc::clone(&inbox);
        let robot = self
            .session
            .declare_subscriber(robot_state_topic(robot_id))
            .callback(move |sample| {
                // Stamp the arrival: the panel polls only while it is shown.
                let received = Instant::now();
                let received_ns = monotonic_ns();
                if let Some(state) = parse_robot_state(&sample.payload().to_bytes()) {
                    if let Some(at) = state.counts_from(received, received_ns) {
                        lock(&arrived).put(state, at, received);
                    }
                }
            })
            .wait()
            .map_err(|_| FAILED.to_string())?;
        let safety = self
            .session
            .declare_subscriber(robot_safety_event_topic(robot_id))
            .with(RingChannel::new(16))
            .wait()
            .map_err(|_| FAILED.to_string())?;
        self.robot = Some((robot, inbox));
        self.safety = Some(safety);
        Ok(())
    }

    /// Follow no robot until the next `watch_robot`.
    pub fn unwatch_robot(&mut self) {
        self.robot = None;
        self.safety = None;
    }

    /// Drain the queued `robot.safety_event` messages the page reads, oldest first.
    pub fn gate_events(&self) -> Vec<GateEvent> {
        let Some(safety) = self.safety.as_ref() else {
            return Vec::new();
        };
        std::iter::from_fn(|| safety.try_recv().ok().flatten())
            .take(16)
            .filter_map(|sample| {
                let payload = sample.payload().to_bytes();
                parse_enable_refused(&payload)
                    .map(GateEvent::EnableRefused)
                    .or_else(|| parse_mode_lost(&payload).map(GateEvent::ModeLost))
            })
            .collect()
    }

    /// The newest valid `robot.state`, if one came since the last call.
    pub fn robot_state(&self) -> Option<ArrivedState> {
        lock(&self.robot.as_ref()?.1).unread.take()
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
    /// `robot.state` reports this pending Enable granted with the gate in TELEOP.
    ConfirmEnable(String),
    /// The gate refused this pending Enable; `reason` is shown, nothing is sent.
    RefuseEnable {
        mode_id: String,
        reason: String,
    },
    /// This pending Enable was not granted in time: withdraw it with a disable.
    CancelEnable(String),
    /// The operator confirmed Return arm.
    Handback,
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
    /// The Enable the gate still holds pending after this update.
    pub pending_enable: Option<String>,
    /// What a `Handback` started.
    pub handback: Option<HandbackStarted>,
    /// A stop latched, but the robot did not confirm ESTOPPED (`STOP_UNCONFIRMED`).
    pub stop_unconfirmed: bool,
    /// The action failed and certainly did nothing at the robot.
    pub refused: bool,
    /// The id of the newest stop that was sent to the robot since the last update, if any was.
    pub stop_id: Option<String>,
}

pub struct ControlLink {
    requests: SyncSender<(ControlAction, u64)>,
    fence: ArpMotionFence,
    priority_stop: SyncSender<()>,
    estop: Arc<AtomicBool>,
    /// The id of the newest plain stop, which every request for it carries.
    stop_id: Arc<Mutex<String>>,
    /// The id of a confirming stop that still has to be sent, and the recovery prompt it names;
    /// written only by `confirm_stop`.
    confirm: Arc<Mutex<Option<(String, String)>>>,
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
        let stop_id = Arc::new(Mutex::new(String::new()));
        let urgent_id = Arc::clone(&stop_id);
        thread::Builder::new()
            .name("orchestration-estop".into())
            .spawn(move || {
                while urgent.recv().is_ok() {
                    let stop_id = lock(&urgent_id).clone();
                    let _ = send_stop(stop_id);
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
        let heartbeat_id = Arc::clone(&stop_id);
        client.on_heartbeat_failure(move |generation, error| {
            // As in `stop`: the id belongs to the newest generation.
            let mut stop_id = lock(&heartbeat_id);
            if let Some(generation) = heartbeat_fence.stop_if_current(generation) {
                *stop_id = new_stop_id();
                let _ = heartbeat_updates.send(ControlUpdate {
                    action: None,
                    generation,
                    state: ArpState::Estopped,
                    stopping: true,
                    result: Err(format!("Robot heartbeat failed. {error}")),
                    connected: false,
                    capabilities: None,
                    pending_enable: None,
                    handback: None,
                    stop_unconfirmed: false,
                    refused: false,
                    stop_id: Some(stop_id.clone()),
                });
                heartbeat_stop.store(true, Ordering::Release);
                let _ = heartbeat_priority_stop.try_send(());
            }
        });
        let confirm = Arc::new(Mutex::new(None::<(String, String)>));
        let to_confirm = Arc::clone(&confirm);
        let plain_id = Arc::clone(&stop_id);
        let worker = thread::Builder::new()
            .name("orchestration-arp".into())
            .spawn(move || {
                let mut arp = ArpRemoteBackend::new(client);
                loop {
                    let mut generation = worker_fence.generation();
                    // The plain stop first: it never waits for, or merges with, a confirming one.
                    let stop = if stop_requested.swap(false, Ordering::AcqRel) {
                        Some((lock(&plain_id).clone(), None))
                    } else {
                        let confirm = lock(&to_confirm).take();
                        confirm.map(|(stop_id, prompt)| (stop_id, Some(prompt)))
                    };
                    let action = if stop.is_some() {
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
                    let mut handback = None;
                    let result = match &action {
                        Some(ControlAction::Connect) => arp.connect(),
                        Some(ControlAction::Claim) => arp.open_and_claim_lease(),
                        Some(ControlAction::Reset) => arp.stand_up_reset(),
                        Some(ControlAction::Enable(mode)) => arp.enable_teleop(mode.clone()),
                        Some(ControlAction::ConfirmEnable(mode_id)) => arp.confirm_enable(mode_id),
                        Some(ControlAction::RefuseEnable { mode_id, .. }) => {
                            arp.refuse_enable(mode_id);
                            Ok(())
                        }
                        Some(ControlAction::CancelEnable(mode_id)) => arp.cancel_enable(mode_id),
                        Some(ControlAction::Handback) => {
                            arp.handback_arm().map(|started| handback = Some(started))
                        }
                        Some(ControlAction::Release) => arp.release_lease(),
                        Some(ControlAction::Estop) => {
                            let (stop_id, prompt) = stop.unwrap_or_else(|| (new_stop_id(), None));
                            arp.operator_stop(&stop_id, prompt)
                        }
                        None => arp.maintain_lease(),
                    };
                    // The confirming stop goes next: its result counts, not this one.
                    if matches!(action, Some(ControlAction::Estop)) && lock(&to_confirm).is_some() {
                        continue;
                    }
                    let stop_unconfirmed = matches!(action, Some(ControlAction::Estop))
                        && matches!(result, Err(ArpError::StopUnconfirmed));
                    let refused = result.as_ref().is_err_and(ArpError::refused);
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
                                pending_enable: arp.pending_enable().map(str::to_owned),
                                handback,
                                stop_unconfirmed,
                                refused,
                                stop_id: arp.take_sent_stop(),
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
            stop_id,
            confirm,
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

    /// The plain stop: the vendor override at once, then the worker's E-stop. A press of E-Stop,
    /// a heartbeat failure and a gate latch come here and never name a prompt.
    pub fn stop(&self, stop_id: String) {
        {
            let mut newest = lock(&self.stop_id);
            self.fence.stop();
            *newest = stop_id;
        }
        self.estop.store(true, Ordering::Release);
        let _ = self.priority_stop.try_send(());
    }

    /// One more stop, whose gateway `stop` names the recovery prompt the operator confirmed. It is
    /// sent after a plain stop that still waits, or runs, and in addition to it.
    pub fn confirm_stop(&self, stop_id: String, recover_prompt: String) {
        let mut confirm = lock(&self.confirm);
        self.fence.stop();
        *confirm = Some((stop_id, recover_prompt));
    }

    pub fn shutdown(self) {
        self.shutting_down.store(true, Ordering::Release);
        drop(self.requests);
        let _ = self.worker.join();
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::robot_state::{robot_state_topic, GatePhase, GateState};

    /// Between two looks of the page the one that was made last counts, not the one that came last.
    #[test]
    fn the_inbox_keeps_the_message_that_was_made_last() {
        let mut inbox = StateInbox::default();
        let now = Instant::now();
        let state = |mono_ns: u64, stop: &str| {
            let state = serde_json::json!({
                "stream": "robot.state", "schema": "robot.state.v1",
                "payload": {
                    "gate_state": "LEASED", "phase": "NONE", "robot_state": "HOLDING",
                    "robot": {"stop_request": stop, "sent": {"boot": "one", "mono_ns": mono_ns}},
                },
            });
            parse_robot_state(state.to_string().as_bytes()).unwrap()
        };
        for (mono_ns, stop) in [(1, "a"), (3, "b"), (2, "late"), (4, "b"), (5, "c")] {
            inbox.put(state(mono_ns, stop), now, now);
            let newest = inbox.unread.as_ref().unwrap();
            assert_eq!(
                newest.state == state(mono_ns, stop),
                stop != "late",
                "{mono_ns}"
            );
        }
        assert_eq!(inbox.unread.take().unwrap().stops, ["a", "b", "c"]);
        // The order holds after the page has read it, the stops are told once.
        inbox.put(state(4, "late"), now, now);
        assert!(inbox.unread.is_none());
        for stop in 0..=STOPS_NAMED {
            inbox.put(state(6, &stop.to_string()), now, now);
        }
        let stops = inbox.unread.take().unwrap().stops;
        assert_eq!(stops.len(), STOPS_NAMED);
        assert_eq!(stops.back().unwrap(), &STOPS_NAMED.to_string());
    }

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
            if let Some(ArrivedState { state, at, .. }) = link.robot_state() {
                assert!(at.elapsed() < Duration::from_secs(1));
                if state.phase == GatePhase::Follow {
                    break state;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no robot.state received"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(newest.gate_state, GateState::Teleop);
        assert_eq!(newest.phase, GatePhase::Follow);
        assert!(link.robot_state().is_none());
    }
}
