//! Studio's ARP control lease and the G1 vendor commands bound to that lease.

use chrono::{SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    net::{TcpStream, ToSocketAddrs},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tungstenite::{client::IntoClientRequest, stream::MaybeTlsStream, Message, WebSocket};
use url::Url;
use uuid::Uuid;
use zenoh::{handlers::FifoChannelHandler, sample::Sample, Wait};

const ENABLE: &str = "vendor.unitree.g1.teleop.enable";
const DISABLE: &str = "vendor.unitree.g1.teleop.disable";
const STAND: &str = "vendor.unitree.g1.loco.stand_up";
const RPC_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArpState {
    #[default]
    Disconnected,
    Connected,
    LeaseHeld,
    TeleopEnabled,
    ReleasePending,
    Estopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TeleopMode {
    ArmSdk,
    LowcmdSim,
}

#[derive(Debug, thiserror::Error)]
pub enum ArpError {
    #[error("Connect to the G1 gateway first")]
    Disconnected,
    #[error("Claim the G1 control lease first")]
    LeaseRequired,
    #[error("Another controller holds the G1 lease. Release it there and retry")]
    LeaseConflict,
    #[error("Emergency stop is active. Use Stand / Reset after confirming the robot is safe")]
    Estopped,
    #[error("The gateway stop was unconfirmed. Confirm the stop at the gateway before resetting")]
    StopUnconfirmed,
    #[error("G1 release is unconfirmed. Retry Release Control or use E-stop")]
    ReleaseUnconfirmed,
    #[error("Enter an ARP gateway WebSocket URL, Bearer token and robot ID")]
    Configuration,
    #[error("G1 control did not respond. Check the gateway and robot network before retrying")]
    Unavailable,
    #[error("G1 returned an invalid or mismatched control response")]
    InvalidResponse,
    #[error("G1 rejected the request ({0}). Check gateway permissions and robot state")]
    Rejected(String),
}

impl ArpError {
    fn rejected(code: &str) -> Self {
        match code {
            "LEASE_CONFLICT" | "CONTROLLER_BUSY" | "RESOURCE_BUSY" => Self::LeaseConflict,
            "SESSION_EXPIRED" | "SESSION_UNAVAILABLE" => Self::LeaseRequired,
            _ => Self::Rejected(
                code.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(64)
                    .collect(),
            ),
        }
    }
}

pub trait ArpRemoteControl {
    fn state(&self) -> ArpState;
    fn connect(&mut self) -> Result<(), ArpError>;
    fn open_and_claim_lease(&mut self) -> Result<(), ArpError>;
    fn stand_up_reset(&mut self) -> Result<(), ArpError>;
    fn enable_teleop(&mut self, mode: TeleopMode) -> Result<(), ArpError>;
    fn disable_teleop(&mut self) -> Result<(), ArpError>;
    fn emergency_stop(&mut self) -> Result<(), ArpError>;
    fn release_lease(&mut self) -> Result<(), ArpError>;
    fn maintain_lease(&mut self) -> Result<(), ArpError>;

    fn teleop_enabled(&self) -> bool {
        self.state() == ArpState::TeleopEnabled
    }
}

pub trait ArpTransport {
    fn connect(&mut self) -> Result<(), ArpError>;
    fn execution(&mut self, op: &str, params: Value) -> Result<Value, ArpError>;
    fn vendor(
        &mut self,
        verb: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<(), ArpError>;
}

#[derive(Deserialize)]
struct Lease {
    session_id: String,
    claimed: bool,
    heartbeat_interval_ns: String,
}

pub struct ArpRemoteBackend<T = ArpWsClient> {
    transport: T,
    state: ArpState,
    lease: Option<Lease>,
    next_heartbeat: Instant,
    heartbeat_sequence: u64,
    rearm_epoch: Option<String>,
    vendor_active: bool,
    teleop_may_be_enabled: bool,
}

impl<T: ArpTransport> ArpRemoteBackend<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            state: ArpState::Disconnected,
            lease: None,
            next_heartbeat: Instant::now(),
            heartbeat_sequence: 0,
            rearm_epoch: None,
            vendor_active: false,
            teleop_may_be_enabled: false,
        }
    }

    fn session_id(&self) -> Result<&str, ArpError> {
        self.lease
            .as_ref()
            .map(|lease| lease.session_id.as_str())
            .ok_or(ArpError::LeaseRequired)
    }

    fn require_control(&self) -> Result<(), ArpError> {
        match self.state {
            ArpState::LeaseHeld | ArpState::TeleopEnabled => Ok(()),
            ArpState::Estopped => Err(ArpError::Estopped),
            _ => Err(ArpError::LeaseRequired),
        }
    }

    fn rearm(&mut self, reason: &str) -> Result<(), ArpError> {
        let epoch = self
            .rearm_epoch
            .as_deref()
            .ok_or(ArpError::StopUnconfirmed)?;
        self.transport.execution(
            "rearm",
            json!({
                "resource": "base", "expected_epoch": epoch, "reason": reason,
            }),
        )?;
        self.rearm_epoch = None;
        Ok(())
    }

    fn vendor_with_lease(&mut self, verb: &str, params: Value) -> Result<(), ArpError> {
        let session_id = self.session_id()?.to_owned();
        self.transport.vendor(verb, params, Some(&session_id))
    }
}

impl<T: ArpTransport> ArpRemoteControl for ArpRemoteBackend<T> {
    fn state(&self) -> ArpState {
        self.state
    }

    fn connect(&mut self) -> Result<(), ArpError> {
        if self.state == ArpState::Disconnected {
            self.transport.connect()?;
            self.state = ArpState::Connected;
        }
        Ok(())
    }

    fn open_and_claim_lease(&mut self) -> Result<(), ArpError> {
        match self.state {
            ArpState::Disconnected => return Err(ArpError::Disconnected),
            ArpState::Estopped => return Err(ArpError::Estopped),
            ArpState::ReleasePending => return Err(ArpError::ReleaseUnconfirmed),
            ArpState::LeaseHeld | ArpState::TeleopEnabled => return Ok(()),
            ArpState::Connected => {}
        }
        if self.rearm_epoch.is_some() {
            self.rearm("Studio operator reclaimed control")?;
        }
        let opened = self
            .transport
            .execution("open_session", json!({"resource":"base"}))?;
        let opened: Lease =
            serde_json::from_value(opened).map_err(|_| ArpError::InvalidResponse)?;
        let session_id = opened.session_id;
        let claimed = self
            .transport
            .execution("claim", json!({"session_id":session_id,"resource":"base"}))
            .and_then(|reply| {
                serde_json::from_value::<Lease>(reply).map_err(|_| ArpError::InvalidResponse)
            })
            .and_then(|lease| {
                if lease.claimed
                    && lease.session_id == session_id
                    && lease
                        .heartbeat_interval_ns
                        .parse::<u64>()
                        .is_ok_and(|ns| ns > 0)
                {
                    Ok(lease)
                } else {
                    Err(ArpError::InvalidResponse)
                }
            });
        match claimed {
            Ok(lease) => {
                self.lease = Some(lease);
                self.state = ArpState::LeaseHeld;
                self.next_heartbeat = Instant::now();
                self.heartbeat_sequence = 0;
                Ok(())
            }
            Err(error) => {
                let _ = self
                    .transport
                    .execution("release_session", json!({"session_id":session_id}));
                Err(error)
            }
        }
    }

    fn stand_up_reset(&mut self) -> Result<(), ArpError> {
        if self.state == ArpState::Estopped {
            self.release_lease()?;
            self.rearm("Studio operator reset")?;
            self.state = ArpState::Connected;
            self.open_and_claim_lease()?;
        }
        self.require_control()?;
        if self.teleop_may_be_enabled {
            self.disable_teleop()?;
        }
        self.vendor_with_lease(STAND, json!({}))?;
        self.vendor_active = true;
        Ok(())
    }

    fn enable_teleop(&mut self, mode: TeleopMode) -> Result<(), ArpError> {
        self.require_control()?;
        self.teleop_may_be_enabled = true;
        self.vendor_with_lease(
            ENABLE,
            json!({
                "mode":mode,"watchdog_timeout_ms":100,"max_delta_rad_per_tick":0.08
            }),
        )?;
        self.vendor_active = true;
        self.state = ArpState::TeleopEnabled;
        Ok(())
    }

    fn disable_teleop(&mut self) -> Result<(), ArpError> {
        self.vendor_with_lease(DISABLE, json!({}))?;
        self.teleop_may_be_enabled = false;
        if self.state == ArpState::TeleopEnabled {
            self.state = ArpState::LeaseHeld;
        }
        Ok(())
    }

    fn emergency_stop(&mut self) -> Result<(), ArpError> {
        let session_id = self.lease.as_ref().map(|lease| lease.session_id.clone());
        self.state = ArpState::Estopped;
        self.rearm_epoch = None;
        self.vendor_active = false;
        // This verb is an unconditional override and disables streaming on the
        // node. Send it first so a stalled gateway cannot delay the G1 stop.
        let robot = self
            .transport
            .vendor("robot.estop", json!({}), session_id.as_deref());
        if robot.is_ok() {
            self.teleop_may_be_enabled = false;
        }
        let gateway = self.transport.execution(
            "stop",
            json!({
                "resource":"base","stop_request_id":Uuid::new_v4().to_string()
            }),
        );
        let gateway = gateway.and_then(|handle| {
            let epoch = handle["control_epoch"]
                .as_str()
                .ok_or(ArpError::InvalidResponse)?;
            if robot.is_ok() {
                self.rearm_epoch = Some(epoch.into());
            }
            Ok(())
        });
        robot.and(gateway)
    }

    fn release_lease(&mut self) -> Result<(), ArpError> {
        let Some(session_id) = self.lease.as_ref().map(|lease| lease.session_id.clone()) else {
            return Ok(());
        };
        // Try all cleanup paths even if an earlier acknowledgement was lost.
        let disable = if self.teleop_may_be_enabled {
            self.disable_teleop()
        } else {
            Ok(())
        };
        let vendor = if self.vendor_active || self.teleop_may_be_enabled {
            self.vendor_with_lease("robot.release_control", json!({}))
        } else {
            Ok(())
        };
        let gateway = self
            .transport
            .execution("release_session", json!({"session_id":session_id}))
            .map(|reply| {
                if self.state != ArpState::Estopped {
                    self.rearm_epoch = reply["stop_handle"]["control_epoch"]
                        .as_str()
                        .map(str::to_owned);
                }
            });
        if vendor.is_err() || gateway.is_err() {
            if self.state != ArpState::Estopped {
                self.state = ArpState::ReleasePending;
            }
            return Err(ArpError::ReleaseUnconfirmed);
        }
        self.lease = None;
        self.vendor_active = false;
        self.teleop_may_be_enabled = false;
        if self.state != ArpState::Estopped {
            self.state = ArpState::Connected;
        }
        disable.and(vendor).and(gateway)
    }

    fn maintain_lease(&mut self) -> Result<(), ArpError> {
        let Some(lease) = &self.lease else {
            return Ok(());
        };
        let now = Instant::now();
        if matches!(self.state, ArpState::Estopped | ArpState::ReleasePending)
            || now < self.next_heartbeat
        {
            return Ok(());
        }
        let interval = Duration::from_nanos(
            lease
                .heartbeat_interval_ns
                .parse()
                .map_err(|_| ArpError::InvalidResponse)?,
        );
        self.next_heartbeat = now + interval.min(Duration::from_millis(500));
        self.heartbeat_sequence += 1;
        let result = self
            .transport
            .execution(
                "heartbeat",
                json!({
                    "session_id":lease.session_id,"sequence":self.heartbeat_sequence.to_string()
                }),
            )
            .and_then(|response| {
                if response["released"] == false && response["session"]["claimed"] == true {
                    Ok(())
                } else {
                    Err(ArpError::LeaseRequired)
                }
            })
            .and_then(|()| {
                if self.vendor_active {
                    self.vendor_with_lease("robot.heartbeat", json!({}))
                } else {
                    Ok(())
                }
            });
        if result.is_err() {
            let _ = self.emergency_stop();
        }
        result
    }
}

/// Prevents queued controls from publishing in a generation revoked by E-stop.
#[derive(Clone, Default)]
pub struct ArpMotionFence {
    generation: Arc<AtomicU64>,
    vendor_send: Arc<Mutex<()>>,
}

impl ArpMotionFence {
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn stop(&self) -> u64 {
        self.generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
    }

    fn allow(&self, generation: u64) -> Result<(), ArpError> {
        if self.generation() == generation {
            Ok(())
        } else {
            Err(ArpError::Estopped)
        }
    }
}

impl ArpRemoteBackend<ArpWsClient> {
    pub fn set_motion_generation(&mut self, generation: u64) {
        self.transport.motion_generation = generation;
    }
}

type GatewaySocket = WebSocket<MaybeTlsStream<TcpStream>>;

/// ARP execution WebSocket for lease and stop RPCs, plus the SDK's vendor
/// envelope on the G1 Zenoh bridge. The execution v1 schema has no vendor op.
pub struct ArpWsClient {
    endpoint: Url,
    token: String,
    robot_id: String,
    zenoh: zenoh::Session,
    vendor_replies: Option<zenoh::pubsub::Subscriber<FifoChannelHandler<Sample>>>,
    socket: Option<GatewaySocket>,
    motion_fence: ArpMotionFence,
    motion_generation: u64,
}

impl ArpWsClient {
    pub fn new(
        endpoint: &str,
        token: &str,
        robot_id: &str,
        zenoh: zenoh::Session,
    ) -> Result<Self, ArpError> {
        let mut endpoint = Url::parse(endpoint.trim()).map_err(|_| ArpError::Configuration)?;
        if endpoint.path() == "/" {
            endpoint.set_path("/execution/v1");
        }
        let token = token.trim();
        if !matches!(endpoint.scheme(), "ws" | "wss")
            || endpoint.path() != "/execution/v1"
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.host().is_none()
            || token.is_empty()
            || token.len() > 8192
            || !token.bytes().all(|b| b.is_ascii_graphic())
            || robot_id.is_empty()
            || !robot_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(ArpError::Configuration);
        }
        Ok(Self {
            endpoint,
            token: token.into(),
            robot_id: robot_id.into(),
            zenoh,
            vendor_replies: None,
            socket: None,
            motion_fence: ArpMotionFence::default(),
            motion_generation: 0,
        })
    }

    pub fn motion_fence(&self) -> ArpMotionFence {
        self.motion_fence.clone()
    }

    /// Publish the node override independently of any gateway or robot RPC
    /// waiting for a reply. The control worker separately obtains confirmation.
    pub fn emergency_sender(&self) -> impl Fn() -> Result<(), ArpError> + Send + 'static {
        let session = self.zenoh.clone();
        let robot_id = self.robot_id.clone();
        let fence = self.motion_fence.clone();
        move || {
            send_vendor(
                &session,
                &robot_id,
                "robot.estop",
                json!({}),
                None,
                &fence,
                None,
            )
            .map(|_| ())
        }
    }

    fn open_socket(&self) -> Result<GatewaySocket, ArpError> {
        let mut request = self
            .endpoint
            .as_str()
            .into_client_request()
            .map_err(|_| ArpError::Configuration)?;
        request.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", self.token)
                .parse()
                .map_err(|_| ArpError::Configuration)?,
        );
        let addresses = (
            self.endpoint
                .host_str()
                .ok_or(ArpError::Configuration)?
                .trim_matches(['[', ']']),
            self.endpoint
                .port_or_known_default()
                .ok_or(ArpError::Configuration)?,
        )
            .to_socket_addrs()
            .map_err(|_| ArpError::Unavailable)?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        let stream = addresses
            .filter_map(|address| {
                let remaining = deadline.saturating_duration_since(Instant::now());
                (!remaining.is_zero())
                    .then(|| TcpStream::connect_timeout(&address, remaining).ok())
                    .flatten()
            })
            .next()
            .ok_or(ArpError::Unavailable)?;
        stream
            .set_read_timeout(Some(RPC_TIMEOUT))
            .map_err(|_| ArpError::Unavailable)?;
        stream
            .set_write_timeout(Some(RPC_TIMEOUT))
            .map_err(|_| ArpError::Unavailable)?;
        let config = tungstenite::protocol::WebSocketConfig {
            max_message_size: Some(1024 * 1024),
            max_frame_size: Some(1024 * 1024),
            ..Default::default()
        };
        tungstenite::client_tls_with_config(request, stream, Some(config), None)
            .map(|(socket, _)| socket)
            .map_err(|error| match error {
                tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response)) => {
                    ArpError::Rejected(format!("HTTP_{}", response.status().as_u16()))
                }
                _ => ArpError::Unavailable,
            })
    }
}

fn send_vendor(
    zenoh: &zenoh::Session,
    robot_id: &str,
    verb: &str,
    params: Value,
    session_id: Option<&str>,
    fence: &ArpMotionFence,
    motion_generation: Option<u64>,
) -> Result<String, ArpError> {
    let request_id = Uuid::new_v4().to_string();
    let auth = session_id
        .map(|id| json!({"cmd_token":id}))
        .unwrap_or_else(|| json!({}));
    let request = json!({
        "envelope_version":"1.0","spec_version":"1.0.0","verb":verb,"target":robot_id,
        "request_id":request_id,"ts":Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "auth":auth,"params":params
    });
    let _send = fence
        .vendor_send
        .lock()
        .map_err(|_| ArpError::Unavailable)?;
    if let Some(generation) = motion_generation {
        fence.allow(generation)?;
    }
    zenoh
        .put(format!("robot/{robot_id}/cmd/request"), request.to_string())
        .priority(zenoh::qos::Priority::RealTime)
        .wait()
        .map_err(|_| ArpError::Unavailable)?;
    Ok(request_id)
}

impl ArpTransport for ArpWsClient {
    fn connect(&mut self) -> Result<(), ArpError> {
        self.vendor_replies = Some(
            self.zenoh
                .declare_subscriber(format!("robot/{}/cmd/response", self.robot_id))
                .wait()
                .map_err(|_| ArpError::Unavailable)?,
        );
        self.socket = Some(self.open_socket()?);
        Ok(())
    }

    fn execution(&mut self, op: &str, params: Value) -> Result<Value, ArpError> {
        let mut socket = match self.socket.take() {
            Some(socket) => socket,
            None => self.open_socket()?,
        };
        let call_id = Uuid::new_v4().to_string();
        let request = json!({
            "schema":"robot-exec/1","call_id":call_id,"robot_id":self.robot_id,
            "operation":{"op":op,"params":params}
        });
        if matches!(op, "open_session" | "claim" | "rearm") {
            self.motion_fence.allow(self.motion_generation)?;
        }
        socket
            .send(Message::Text(request.to_string()))
            .map_err(|_| ArpError::Unavailable)?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        while Instant::now() < deadline {
            let message = socket.read().map_err(|_| ArpError::Unavailable)?;
            let raw = match &message {
                Message::Text(raw) => raw.as_bytes(),
                Message::Binary(raw) => raw,
                Message::Ping(_) | Message::Pong(_) => {
                    socket.flush().map_err(|_| ArpError::Unavailable)?;
                    continue;
                }
                _ => return Err(ArpError::Unavailable),
            };
            let reply: Value =
                serde_json::from_slice(raw).map_err(|_| ArpError::InvalidResponse)?;
            if reply["schema"] != "robot-exec/1" || reply["call_id"] != call_id {
                return Err(ArpError::InvalidResponse);
            }
            self.socket = Some(socket);
            return match reply["outcome"]["status"].as_str() {
                Some("ok") => Ok(reply["outcome"]["value"].clone()),
                Some("error") => reply["outcome"]["error"]["code"]
                    .as_str()
                    .map(|code| Err(ArpError::rejected(code)))
                    .unwrap_or(Err(ArpError::InvalidResponse)),
                _ => Err(ArpError::InvalidResponse),
            };
        }
        Err(ArpError::Unavailable)
    }

    fn vendor(
        &mut self,
        verb: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<(), ArpError> {
        let replies = self.vendor_replies.as_ref().ok_or(ArpError::Disconnected)?;
        let motion = matches!(verb, STAND | ENABLE).then_some(self.motion_generation);
        let request_id = send_vendor(
            &self.zenoh,
            &self.robot_id,
            verb,
            params,
            session_id,
            &self.motion_fence,
            motion,
        )?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        while let Some(sample) = replies
            .recv_deadline(deadline)
            .map_err(|_| ArpError::Unavailable)?
        {
            if let Ok(response) = serde_json::from_slice::<Value>(&sample.payload().to_bytes()) {
                if response["request_id"] == request_id {
                    return match response["ok"].as_bool() {
                        Some(true) => Ok(()),
                        Some(false) => response["code"]
                            .as_str()
                            .map(|code| Err(ArpError::rejected(code)))
                            .unwrap_or(Err(ArpError::InvalidResponse)),
                        None => Err(ArpError::InvalidResponse),
                    };
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Err(ArpError::Unavailable)
    }
}

#[derive(Default)]
pub struct MockArpTransport {
    calls: Vec<(String, Value)>,
    fail: Option<(&'static str, ArpError)>,
}

pub type MockArpBackend = ArpRemoteBackend<MockArpTransport>;

impl Default for MockArpBackend {
    fn default() -> Self {
        Self::new(MockArpTransport::default())
    }
}

impl MockArpTransport {
    fn record(&mut self, which: &str, params: Value) -> Result<(), ArpError> {
        self.calls.push((which.into(), params));
        if self
            .fail
            .as_ref()
            .is_some_and(|(expected, _)| *expected == which)
        {
            return Err(self.fail.take().expect("checked above").1);
        }
        Ok(())
    }
}

impl ArpTransport for MockArpTransport {
    fn connect(&mut self) -> Result<(), ArpError> {
        Ok(())
    }

    fn execution(&mut self, op: &str, params: Value) -> Result<Value, ArpError> {
        self.record(op, params)?;
        Ok(match op {
            "open_session" | "claim" => {
                json!({"session_id":"mock","claimed":op == "claim","heartbeat_interval_ns":"500000000"})
            }
            "heartbeat" => json!({"released":false,"session":{"claimed":true}}),
            "stop" => json!({"control_epoch":"9"}),
            _ => json!({}),
        })
    }

    fn vendor(
        &mut self,
        verb: &str,
        params: Value,
        _session_id: Option<&str>,
    ) -> Result<(), ArpError> {
        self.record(verb, params)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_is_required_before_teleop() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        assert!(matches!(
            backend.enable_teleop(TeleopMode::LowcmdSim),
            Err(ArpError::LeaseRequired)
        ));
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::LowcmdSim).unwrap();
        assert!(backend.teleop_enabled());
        assert_eq!(
            backend.transport.calls.last().unwrap(),
            &(
                "vendor.unitree.g1.teleop.enable".into(),
                json!({"mode":"lowcmd_sim","watchdog_timeout_ms":100,"max_delta_rad_per_tick":0.08})
            )
        );
    }

    #[test]
    fn emergency_stop_overrides_teleop_and_blocks_enable_until_release() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::ArmSdk).unwrap();
        backend.emergency_stop().unwrap();
        assert!(!backend.teleop_enabled());
        assert_eq!(backend.state(), ArpState::Estopped);
        assert!(backend.enable_teleop(TeleopMode::ArmSdk).is_err());
        assert_eq!(
            &backend.transport.calls[3..]
                .iter()
                .map(|(op, _)| op.as_str())
                .collect::<Vec<_>>(),
            &["robot.estop", "stop"]
        );
    }

    #[test]
    fn release_disables_teleop_before_releasing_ownership() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::ArmSdk).unwrap();
        backend.release_lease().unwrap();
        assert_eq!(backend.state(), ArpState::Connected);
        let calls = backend
            .transport
            .calls
            .iter()
            .map(|(op, _)| op.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            &calls[3..],
            &[
                "vendor.unitree.g1.teleop.disable",
                "robot.release_control",
                "release_session"
            ]
        );
    }

    #[test]
    fn contention_releases_unclaimed_session_and_keeps_teleop_disabled() {
        let mut backend = MockArpBackend::default();
        backend.transport.fail = Some(("claim", ArpError::LeaseConflict));
        backend.connect().unwrap();
        assert!(matches!(
            backend.open_and_claim_lease(),
            Err(ArpError::LeaseConflict)
        ));
        assert!(!backend.teleop_enabled());
        assert_eq!(backend.state(), ArpState::Connected);
        assert_eq!(backend.transport.calls.last().unwrap().0, "release_session");
    }

    #[test]
    fn stand_reset_rearms_the_acknowledged_stop_before_claiming_control() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.stand_up_reset().unwrap();
        backend.emergency_stop().unwrap();
        backend.stand_up_reset().unwrap();
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        let calls = &backend.transport.calls;
        assert_eq!(
            calls[calls.len() - 4],
            (
                "rearm".into(),
                json!({"resource":"base","expected_epoch":"9","reason":"Studio operator reset"})
            )
        );
        assert_eq!(calls.last().unwrap().0, "vendor.unitree.g1.loco.stand_up");
        assert!(!backend.teleop_enabled());
    }

    #[test]
    fn unconfirmed_gateway_release_stays_retryable_and_blocks_a_new_claim() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::LowcmdSim).unwrap();
        backend.transport.fail = Some(("release_session", ArpError::Unavailable));
        assert!(backend.release_lease().is_err());
        assert!(backend.open_and_claim_lease().is_err());
        backend.release_lease().unwrap();
        assert_eq!(backend.transport.calls.last().unwrap().0, "release_session");
        backend.open_and_claim_lease().unwrap();
    }

    #[test]
    fn a_new_stop_revokes_motion_queued_by_an_earlier_reset() {
        let fence = ArpMotionFence::default();
        let earlier_reset = fence.generation();
        assert!(fence.allow(earlier_reset).is_ok());
        let stop = fence.stop();
        assert!(fence.allow(earlier_reset).is_err());
        assert!(fence.allow(stop).is_ok());
    }

    #[test]
    fn release_still_reaches_gateway_when_disable_fails() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::ArmSdk).unwrap();
        backend.transport.fail = Some(("vendor.unitree.g1.teleop.disable", ArpError::Unavailable));
        assert!(backend.release_lease().is_err());
        assert_eq!(backend.transport.calls.last().unwrap().0, "release_session");
        assert!(!backend.teleop_enabled());
    }
}
