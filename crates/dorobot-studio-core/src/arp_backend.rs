//! Studio's ARP control lease and the robot vendor commands bound to that lease.

use crate::robot_state::plain_text;
use chrono::{SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io,
    net::{TcpStream, ToSocketAddrs},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::{client::IntoClientRequest, stream::MaybeTlsStream, Message, WebSocket};
use url::Url;
use uuid::Uuid;
use zenoh::{
    handlers::{RingChannel, RingChannelHandler},
    sample::Sample,
    Wait,
};

pub const GET_CAPABILITIES: &str = "robot.get_capabilities";
pub const GENERIC_ENABLE: &str = "robot.teleop.enable";
pub const GENERIC_DISABLE: &str = "robot.teleop.disable";
pub const GENERIC_RESET: &str = "robot.reset";
/// Hands the arms back to the robot's own controller; advertised only by RNC/1 gates.
pub const GENERIC_HANDBACK: &str = "robot.teleop.handback";
// G1 compatibility verbs, used when the robot does not advertise the generic set.
const G1_ENABLE: &str = "vendor.unitree.g1.teleop.enable";
const G1_DISABLE: &str = "vendor.unitree.g1.teleop.disable";
const G1_STAND: &str = "vendor.unitree.g1.loco.stand_up";
const RPC_TIMEOUT: Duration = Duration::from_secs(2);
const G1_DEADMAN_DEFAULT: Duration = Duration::from_millis(500);
const G1_HEARTBEAT_MAX_INTERVAL: Duration = Duration::from_millis(150);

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeleopMode {
    ArmSdk,
    LowcmdSim,
    Named(String),
}

impl TeleopMode {
    pub fn as_str(&self) -> &str {
        match self {
            Self::ArmSdk => "arm_sdk",
            Self::LowcmdSim => "lowcmd_sim",
            Self::Named(name) => name,
        }
    }
}

impl serde::Serialize for TeleopMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Which verb family the connected robot understands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VerbSet {
    #[default]
    G1,
    Generic,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JointGroup {
    pub name: String,
    pub joints: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RobotCapabilities {
    pub model: String,
    pub joint_names: Vec<String>,
    pub cameras: Vec<String>,
    pub teleop_modes: Vec<String>,
    pub control_groups: Vec<JointGroup>,
    pub reports_follow_phase: bool,
    pub verbs: Vec<String>,
}

fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

impl RobotCapabilities {
    /// Parse a `robot.get_capabilities` advert. Only `model` is mandatory.
    pub fn from_advert(advert: &Value) -> Result<Self, ArpError> {
        let model = advert["model"]
            .as_str()
            .filter(|model| !model.is_empty())
            .ok_or(ArpError::InvalidResponse)?
            .to_owned();
        let robot = &advert["robot"];
        let verbs = advert["commands"]
            .as_array()
            .map(|commands| {
                commands
                    .iter()
                    .filter_map(|command| command["verb"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let control_groups = robot["control_groups"]
            .as_array()
            .map(|groups| {
                groups
                    .iter()
                    .filter_map(|group| {
                        Some(JointGroup {
                            name: group["name"].as_str()?.to_owned(),
                            joints: string_list(&group["joints"]),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            model,
            joint_names: string_list(&robot["joint_names"]),
            cameras: string_list(&robot["cameras"]),
            teleop_modes: string_list(&robot["teleop_modes"]),
            control_groups,
            reports_follow_phase: robot["reports_follow_phase"].as_bool().unwrap_or(false),
            verbs,
        })
    }

    /// The advert lists `robot.teleop.handback`.
    pub fn supports_handback(&self) -> bool {
        self.verbs.iter().any(|verb| verb == GENERIC_HANDBACK)
    }

    pub fn verb_set(&self) -> VerbSet {
        if self.verbs.iter().any(|verb| verb == GENERIC_ENABLE) {
            VerbSet::Generic
        } else {
            VerbSet::G1
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ArpError {
    #[error("Connect to the robot gateway first")]
    Disconnected,
    #[error("Claim the robot control lease first")]
    LeaseRequired,
    #[error("Another controller holds the robot lease. Release it there and retry")]
    LeaseConflict,
    #[error("The robot controller is busy. Check that you hold control, then use Stand / Reset before enabling teleop")]
    ControllerBusy,
    #[error("Emergency stop is active. Use Stand / Reset after confirming the robot is safe")]
    Estopped,
    #[error(
        "The robot had not confirmed the stop yet. Once the line beside E-Stop says that it has, \
         click Stand / Reset"
    )]
    StopUnconfirmed,
    #[error("Robot release is unconfirmed. Retry Release Control or use E-stop")]
    ReleaseUnconfirmed,
    #[error("Enter an ARP gateway WebSocket URL, Bearer token and robot ID")]
    Configuration,
    #[error("Robot control did not respond. Check the gateway and robot network before retrying")]
    Unavailable,
    #[error(
        "The robot gateway closed the connection. Claim Control or Connect again to reconnect"
    )]
    GatewayClosed,
    #[error("The robot returned an invalid or mismatched control response")]
    InvalidResponse,
    #[error("Teleop is still enabled or pending. Use Stand / Reset to stop it first")]
    TeleopActive,
    #[error("Robot heartbeat timed out")]
    HeartbeatLost,
    #[error("The robot deadman tripped and the robot stopped")]
    DeadmanTripped,
    #[error("The robot rejected the request ({code}{}). Check gateway permissions and robot state",
        .reason.as_ref().map(|reason| format!(": {reason}")).unwrap_or_default())]
    Rejected {
        code: String,
        /// The robot's own words, as plain text.
        reason: Option<String>,
    },
}

impl ArpError {
    #[cfg(test)]
    fn rejected(code: &str) -> Self {
        Self::rejected_with(code, None)
    }

    /// `message` is what the robot or the gateway says about its `code`. A code with a text of its
    /// own keeps that.
    fn rejected_with(code: &str, message: Option<&str>) -> Self {
        match code {
            "LEASE_CONFLICT" | "RESOURCE_BUSY" => Self::LeaseConflict,
            "CONTROLLER_BUSY" => Self::ControllerBusy,
            // A stop that latched but the robot did not confirm ESTOPPED in time.
            "STOP_UNCONFIRMED" => Self::StopUnconfirmed,
            "SESSION_EXPIRED" | "SESSION_UNAVAILABLE" => Self::LeaseRequired,
            _ => Self::Rejected {
                code: code
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(64)
                    .collect(),
                reason: message.and_then(plain_text).filter(|reason| reason != code),
            },
        }
    }

    /// The request certainly did nothing: the robot or the gateway answered no, or Studio did not
    /// send it. After any other error the robot may have carried it out.
    pub fn refused(&self) -> bool {
        match self {
            Self::Disconnected
            | Self::LeaseRequired
            | Self::LeaseConflict
            | Self::ControllerBusy
            | Self::Estopped
            | Self::Configuration
            | Self::TeleopActive => true,
            Self::Rejected { code, .. } => code != "INTERNAL",
            Self::StopUnconfirmed
            | Self::ReleaseUnconfirmed
            | Self::Unavailable
            | Self::GatewayClosed
            | Self::InvalidResponse
            | Self::HeartbeatLost
            | Self::DeadmanTripped => false,
        }
    }

    fn motion_denied(&self) -> bool {
        matches!(self, Self::ControllerBusy | Self::Estopped)
            || matches!(self, Self::Rejected { code, .. } if code == "INVALID_PARAMS")
    }
}

/// `robot.teleop.handback` accepted. Its progress is the `robot.state` `handback` block with this
/// id; `None` when the robot had already handed the arms back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandbackStarted {
    pub handback_id: Option<String>,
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
    /// The Enable the gate accepted and holds pending until the robot grants the arm mode.
    fn pending_enable(&self) -> Option<&str>;
    /// `robot.state` reports `mode_id` granted and the gate in TELEOP: teleop is enabled.
    fn confirm_enable(&mut self, mode_id: &str) -> Result<(), ArpError>;
    /// The gate refused the pending Enable `mode_id` (`enable_refused`); nothing is sent.
    fn refuse_enable(&mut self, mode_id: &str);
    /// No grant in time: withdraw the pending Enable `mode_id` with `robot.teleop.disable`.
    fn cancel_enable(&mut self, mode_id: &str) -> Result<(), ArpError>;
    /// Hand the arms back to the robot's own controller: `robot.teleop.handback`
    /// `{"confirm": true}`, sent only after the operator confirmed it.
    fn handback_arm(&mut self) -> Result<HandbackStarted, ArpError>;
    /// Rearm the ARP gateway safety latch into a disarmed `Connected` state (releasing any
    /// stale lease without standing up or enabling teleop).
    fn rearm_disarmed(&mut self, reason: &str) -> Result<(), ArpError>;
    /// Record an authoritative remote E-STOP observed on `robot.state` telemetry, revoking
    /// active vendor heartbeat/teleop state so subsequent ticks preserve `Estopped`.
    fn mark_remote_estop(&mut self);
    /// The operator's Stop: `emergency_stop` under the id made at the click, whose gateway `stop`
    /// also names the recovery prompt the operator saw. The vendor `robot.estop` never carries it.
    fn operator_stop(
        &mut self,
        stop_id: &str,
        recover_prompt: Option<String>,
    ) -> Result<(), ArpError>;

    fn teleop_enabled(&self) -> bool {
        self.state() == ArpState::TeleopEnabled
    }
}

pub trait ArpTransport {
    fn connect(&mut self) -> Result<(), ArpError>;
    /// Every `stop` and `robot.estop` from now on carries this request id: the gate repeats the
    /// newest one in `robot.state`, so Studio sees which stop the robot confirmed.
    fn name_stop(&mut self, stop_id: &str);
    fn execution(&mut self, op: &str, params: Value) -> Result<Value, ArpError>;
    fn vendor(
        &mut self,
        verb: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, ArpError>;
    fn start_vendor_heartbeat(
        &mut self,
        session_id: &str,
        interval: Duration,
    ) -> Result<(), ArpError>;
    fn stop_vendor_heartbeat(&mut self);
    fn vendor_heartbeat_failed(&self) -> bool;
    /// Serve the gateway link between calls, e.g. answer its keepalive pings. `GatewayClosed`
    /// once the gateway closed it; the next call then opens a new connection.
    fn keep_alive(&mut self) -> Result<(), ArpError>;
}

#[derive(Deserialize)]
struct Lease {
    session_id: String,
    claimed: bool,
    heartbeat_interval_ns: String,
}

impl Lease {
    fn heartbeat_interval(&self) -> Result<Duration, ArpError> {
        self.heartbeat_interval_ns
            .parse::<u64>()
            .ok()
            .filter(|ns| *ns > 0)
            .map(Duration::from_nanos)
            .ok_or(ArpError::InvalidResponse)
    }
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
    /// The `mode_id` of an Enable the gate holds pending until the robot grants the arm mode.
    pending_mode: Option<String>,
    /// The id of the last stop, until `take_sent_stop`.
    sent_stop: Option<String>,
    capabilities: Option<RobotCapabilities>,
    verb_set: VerbSet,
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
            pending_mode: None,
            sent_stop: None,
            capabilities: None,
            verb_set: VerbSet::G1,
        }
    }

    pub fn capabilities(&self) -> Option<&RobotCapabilities> {
        self.capabilities.as_ref()
    }

    pub fn verb_set(&self) -> VerbSet {
        self.verb_set
    }

    /// Force a verb family, e.g. the G1 compatibility path in loopback tests.
    pub fn set_verb_set(&mut self, verbs: VerbSet) {
        self.verb_set = verbs;
    }

    /// The id of the last stop that was sent since the last call, if any was.
    pub fn take_sent_stop(&mut self) -> Option<String> {
        self.sent_stop.take()
    }

    /// Whether the latest stop was confirmed by both robot and gateway (holding a valid rearm epoch).
    pub fn has_confirmed_stop_epoch(&self) -> bool {
        self.rearm_epoch.is_some()
    }

    fn name_stop(&mut self, stop_id: &str) {
        self.transport.name_stop(stop_id);
        self.sent_stop = Some(stop_id.to_owned());
    }

    fn enable_verb(&self) -> &'static str {
        match self.verb_set {
            VerbSet::Generic => GENERIC_ENABLE,
            VerbSet::G1 => G1_ENABLE,
        }
    }

    fn disable_verb(&self) -> &'static str {
        match self.verb_set {
            VerbSet::Generic => GENERIC_DISABLE,
            VerbSet::G1 => G1_DISABLE,
        }
    }

    fn reset_verb(&self) -> &'static str {
        match self.verb_set {
            VerbSet::Generic => GENERIC_RESET,
            VerbSet::G1 => G1_STAND,
        }
    }

    fn session_id(&self) -> Result<&str, ArpError> {
        self.lease
            .as_ref()
            .map(|lease| lease.session_id.as_str())
            .ok_or(ArpError::LeaseRequired)
    }

    fn require_control(&self) -> Result<(), ArpError> {
        match self.state() {
            ArpState::LeaseHeld | ArpState::TeleopEnabled => Ok(()),
            ArpState::Estopped => Err(ArpError::Estopped),
            _ => Err(ArpError::LeaseRequired),
        }
    }

    /// The gateway `stop`: the control epoch once the robot confirmed ESTOPPED. When the gate is
    /// already latched the epoch stays. A real G1 has to confirm the new stop too, so this fails if
    /// its driver has just died.
    fn gateway_stop(&mut self) -> Result<String, ArpError> {
        self.name_stop(&new_stop_id());
        self.gateway_stop_naming(None)
    }

    /// The gateway `stop`, naming the recovery prompt only for the operator's Stop.
    fn gateway_stop_naming(&mut self, recover_prompt: Option<&str>) -> Result<String, ArpError> {
        let mut params = json!({
            "resource":"base","stop_request_id":Uuid::new_v4().to_string()
        });
        if let Some(prompt) = recover_prompt {
            params["recover_prompt"] = json!(prompt);
        }
        let handle = self.transport.execution("stop", params)?;
        handle["control_epoch"]
            .as_str()
            .map(str::to_owned)
            .ok_or(ArpError::InvalidResponse)
    }

    /// The robot override first, then the gateway stop. Only `operator_stop` names a prompt.
    fn stop_robot(&mut self, stop_id: &str, recover_prompt: Option<&str>) -> Result<(), ArpError> {
        self.name_stop(stop_id);
        let session_id = self.lease.as_ref().map(|lease| lease.session_id.clone());
        self.state = ArpState::Estopped;
        self.rearm_epoch = None;
        self.vendor_active = false;
        self.pending_mode = None;
        self.transport.stop_vendor_heartbeat();
        // This verb is an unconditional override and disables streaming on the
        // node. Send it first so a stalled gateway cannot delay the robot stop.
        let robot = self
            .transport
            .vendor("robot.estop", json!({}), session_id.as_deref());
        if robot.is_ok() {
            self.teleop_may_be_enabled = false;
        }
        let gateway = self.gateway_stop_naming(recover_prompt).map(|epoch| {
            if robot.is_ok() {
                self.rearm_epoch = Some(epoch);
            }
        });
        robot.and(gateway)
    }

    /// Stand / Reset after a stop: give the old session back, rearm and claim a new lease. A
    /// latch the gate raised itself (VR stop gesture, deadman, lease expiry) or an E-stop whose
    /// confirmation was lost leaves no epoch; one more `stop` reads it back.
    fn rearm_and_reclaim(&mut self) -> Result<(), ArpError> {
        self.release_lease()?;
        if self.rearm_epoch.is_none() {
            self.rearm_epoch = Some(self.gateway_stop()?);
        }
        if let Err(error) = self.rearm("Studio operator reset") {
            // The gate may have been rearmed and latched again since: read the epoch next time.
            self.rearm_epoch = None;
            return Err(error);
        }
        self.state = ArpState::Connected;
        self.open_and_claim_lease()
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

    fn vendor_with_lease(&mut self, verb: &str, params: Value) -> Result<Value, ArpError> {
        let session_id = self.session_id()?.to_owned();
        self.transport.vendor(verb, params, Some(&session_id))
    }

    /// Starts the vendor heartbeat under the lease (never without one), then sends `verb`.
    fn motion_with_lease(&mut self, verb: &str, params: Value) -> Result<Value, ArpError> {
        let lease = self.lease.as_ref().ok_or(ArpError::LeaseRequired)?;
        self.transport
            .start_vendor_heartbeat(&lease.session_id, lease.heartbeat_interval()?)?;
        let result = self.vendor_with_lease(verb, params);
        if result.as_ref().is_err_and(|err| err.motion_denied()) {
            if !self.vendor_active {
                self.transport.stop_vendor_heartbeat();
            }
        } else {
            // A lost motion acknowledgement can still leave the vendor slot active.
            self.vendor_active = true;
        }
        result
    }
}

impl<T: ArpTransport> ArpRemoteControl for ArpRemoteBackend<T> {
    fn state(&self) -> ArpState {
        if self.transport.vendor_heartbeat_failed() {
            ArpState::Estopped
        } else {
            self.state
        }
    }

    fn connect(&mut self) -> Result<(), ArpError> {
        if self.state == ArpState::Disconnected {
            self.transport.connect()?;
            // Any failure here (unsupported, timeout, bad advert) means a robot
            // without the generic verbs: keep the G1 compatibility path.
            self.capabilities = self
                .transport
                .vendor(GET_CAPABILITIES, json!({}), None)
                .and_then(|advert| RobotCapabilities::from_advert(&advert))
                .ok();
            self.verb_set = self
                .capabilities
                .as_ref()
                .map_or(VerbSet::G1, RobotCapabilities::verb_set);
            self.state = ArpState::Connected;
        }
        Ok(())
    }

    fn open_and_claim_lease(&mut self) -> Result<(), ArpError> {
        match self.state {
            // Also after the gateway closed an idle link.
            ArpState::Disconnected => self.connect()?,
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
                    && lease.heartbeat_interval().is_ok()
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
            self.rearm_and_reclaim()?;
        }
        self.require_control()?;
        if self.teleop_may_be_enabled {
            self.disable_teleop()?;
        }
        self.motion_with_lease(self.reset_verb(), json!({}))
            .map(|_| ())
    }

    fn enable_teleop(&mut self, mode: TeleopMode) -> Result<(), ArpError> {
        self.require_control()?;
        self.teleop_may_be_enabled = true;
        let reply = self.motion_with_lease(
            self.enable_verb(),
            json!({
                "mode":mode.as_str(),"watchdog_timeout_ms":100,"max_delta_rad_per_tick":0.08
            }),
        )?;
        // An RNC/1 gate holds the Enable pending until the robot grants the arm mode; only the
        // `robot.state` grant of this mode_id enables teleop (confirm_enable).
        if reply["pending"] == true {
            let mode_id = reply["mode_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or(ArpError::InvalidResponse)?;
            self.pending_mode = Some(mode_id.to_owned());
            return Ok(());
        }
        self.pending_mode = None;
        self.state = ArpState::TeleopEnabled;
        Ok(())
    }

    fn disable_teleop(&mut self) -> Result<(), ArpError> {
        self.vendor_with_lease(self.disable_verb(), json!({}))?;
        // The gate cancels a pending Enable on disable.
        self.pending_mode = None;
        self.teleop_may_be_enabled = false;
        if self.state == ArpState::TeleopEnabled {
            self.state = ArpState::LeaseHeld;
        }
        Ok(())
    }

    fn emergency_stop(&mut self) -> Result<(), ArpError> {
        self.stop_robot(&new_stop_id(), None)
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
        // Stop and join the heartbeat first: a beat the robot accepts after release_control
        // re-arms its deadman, which then latches an E-stop once the beats stop.
        self.transport.stop_vendor_heartbeat();
        let vendor = if self.vendor_active || self.teleop_may_be_enabled {
            self.vendor_with_lease("robot.release_control", json!({}))
                .map(|_| ())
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
        self.pending_mode = None;
        if self.state != ArpState::Estopped {
            self.state = ArpState::Connected;
        }
        disable.and(vendor).and(gateway)
    }

    fn pending_enable(&self) -> Option<&str> {
        self.pending_mode.as_deref()
    }

    fn confirm_enable(&mut self, mode_id: &str) -> Result<(), ArpError> {
        self.require_control()?;
        if self.pending_mode.as_deref() != Some(mode_id) {
            return Err(ArpError::InvalidResponse);
        }
        self.pending_mode = None;
        self.state = ArpState::TeleopEnabled;
        Ok(())
    }

    fn refuse_enable(&mut self, mode_id: &str) {
        if self.pending_mode.as_deref() == Some(mode_id) {
            self.pending_mode = None;
        }
    }

    fn cancel_enable(&mut self, mode_id: &str) -> Result<(), ArpError> {
        if self.pending_mode.as_deref() != Some(mode_id) {
            // Already granted, refused or ended by a stop, Reset or Release.
            return Ok(());
        }
        self.disable_teleop()
    }

    fn handback_arm(&mut self) -> Result<HandbackStarted, ArpError> {
        match self.state() {
            ArpState::LeaseHeld if self.pending_mode.is_none() => {}
            ArpState::LeaseHeld | ArpState::TeleopEnabled => return Err(ArpError::TeleopActive),
            ArpState::Estopped => return Err(ArpError::Estopped),
            _ => return Err(ArpError::LeaseRequired),
        }
        let reply = self.motion_with_lease(GENERIC_HANDBACK, json!({"confirm": true}))?;
        match &reply["handback_id"] {
            Value::String(id) if !id.is_empty() => Ok(HandbackStarted {
                handback_id: Some(id.clone()),
            }),
            Value::Null if reply["already"] == true => Ok(HandbackStarted { handback_id: None }),
            _ => Err(ArpError::InvalidResponse),
        }
    }

    fn operator_stop(
        &mut self,
        stop_id: &str,
        recover_prompt: Option<String>,
    ) -> Result<(), ArpError> {
        self.stop_robot(stop_id, recover_prompt.as_deref())
    }

    fn rearm_disarmed(&mut self, reason: &str) -> Result<(), ArpError> {
        if self.transport.vendor_heartbeat_failed() {
            let _ = self.emergency_stop();
            return Err(ArpError::HeartbeatLost);
        }
        if self.state != ArpState::Estopped {
            return Ok(());
        }
        self.release_lease()?;
        if self.rearm_epoch.is_none() {
            self.rearm_epoch = Some(self.gateway_stop()?);
        }
        if let Err(error) = self.rearm(reason) {
            self.rearm_epoch = None;
            return Err(error);
        }
        self.state = ArpState::Connected;
        Ok(())
    }

    fn mark_remote_estop(&mut self) {
        self.state = ArpState::Estopped;
        self.rearm_epoch = None;
        self.vendor_active = false;
        self.pending_mode = None;
        self.teleop_may_be_enabled = false;
        self.transport.stop_vendor_heartbeat();
    }

    fn maintain_lease(&mut self) -> Result<(), ArpError> {
        if self.transport.vendor_heartbeat_failed() {
            let _ = self.emergency_stop();
            return Err(ArpError::HeartbeatLost);
        }
        if let Err(error) = self.transport.keep_alive() {
            // Without a lease nothing else uses the link: show it lost until Claim reconnects.
            // Under a lease or a stop, the next gateway call reconnects.
            if self.state == ArpState::Connected {
                self.state = ArpState::Disconnected;
                return Err(error);
            }
        }
        let Some(lease) = &self.lease else {
            return Ok(());
        };
        let now = Instant::now();
        if matches!(self.state, ArpState::Estopped | ArpState::ReleasePending)
            || now < self.next_heartbeat
        {
            return Ok(());
        }
        let interval = lease.heartbeat_interval()?;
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

    pub fn stop_if_current(&self, generation: u64) -> Option<u64> {
        let stopped = generation.wrapping_add(1);
        self.generation
            .compare_exchange(generation, stopped, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| stopped)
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
type VendorReplies = zenoh::pubsub::Subscriber<RingChannelHandler<Sample>>;
type HeartbeatFailure = Arc<dyn Fn(u64, ArpError) + Send + Sync>;

struct VendorHeartbeat {
    cancelled: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Drop for VendorHeartbeat {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// ARP execution WebSocket for lease and stop RPCs, plus the SDK's vendor
/// envelope on the robot's Zenoh bridge. The execution v1 schema has no vendor op.
pub struct ArpWsClient {
    endpoint: Url,
    token: String,
    robot_id: String,
    zenoh: zenoh::Session,
    vendor_replies: Option<VendorReplies>,
    vendor_heartbeat: Option<VendorHeartbeat>,
    heartbeat_failure: Option<HeartbeatFailure>,
    socket: Option<GatewaySocket>,
    motion_fence: ArpMotionFence,
    motion_generation: u64,
    stop_id: String,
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
            || !valid_robot_id(robot_id)
        {
            return Err(ArpError::Configuration);
        }
        Ok(Self {
            endpoint,
            token: token.into(),
            robot_id: robot_id.into(),
            zenoh,
            vendor_replies: None,
            vendor_heartbeat: None,
            heartbeat_failure: None,
            socket: None,
            motion_fence: ArpMotionFence::default(),
            motion_generation: 0,
            stop_id: new_stop_id(),
        })
    }

    pub fn motion_fence(&self) -> ArpMotionFence {
        self.motion_fence.clone()
    }

    pub fn on_heartbeat_failure(&mut self, notify: impl Fn(u64, ArpError) + Send + Sync + 'static) {
        self.heartbeat_failure = Some(Arc::new(notify));
    }

    /// Publish the node override, as the stop with this id, independently of any gateway or robot
    /// RPC waiting for a reply. The control worker separately obtains confirmation.
    pub fn emergency_sender(&self) -> impl Fn(String) -> Result<(), ArpError> + Send + 'static {
        let session = self.zenoh.clone();
        let robot_id = self.robot_id.clone();
        let fence = self.motion_fence.clone();
        move |stop_id| {
            send_vendor(
                &session,
                &robot_id,
                "robot.estop",
                stop_id,
                json!({}),
                None,
                &fence,
                None,
            )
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
                    ArpError::Rejected {
                        code: format!("HTTP_{}", response.status().as_u16()),
                        reason: None,
                    }
                }
                _ => ArpError::Unavailable,
            })
    }
}

/// The TCP stream under a plain or TLS gateway socket.
fn tcp_stream(socket: &GatewaySocket) -> Option<&TcpStream> {
    match socket.get_ref() {
        MaybeTlsStream::Plain(stream) => Some(stream),
        MaybeTlsStream::Rustls(stream) => Some(stream.get_ref()),
        _ => None,
    }
}

/// Read what the gateway sent since the last call without blocking: tungstenite queues and
/// writes a pong for every ping. False once the gateway closed the link.
fn answer_pings(socket: &mut GatewaySocket) -> bool {
    let would_block = |error: &tungstenite::Error| matches!(error, tungstenite::Error::Io(error) if error.kind() == io::ErrorKind::WouldBlock);
    let Some(stream) = tcp_stream(socket) else {
        // Not a stream type this build makes: nothing to serve.
        return true;
    };
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let open = loop {
        match socket.read() {
            Ok(Message::Close(_)) => break false,
            // A reply nobody waits for: each call reads its own before it returns.
            Ok(_) => {}
            Err(error) => break would_block(&error),
        }
    };
    let flushed = socket
        .flush()
        .map_or_else(|error| would_block(&error), |()| true);
    open && flushed
        && tcp_stream(socket).is_some_and(|stream| stream.set_nonblocking(false).is_ok())
}

fn valid_robot_id(robot_id: &str) -> bool {
    !robot_id.is_empty()
        && robot_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The id of one stop of Studio's, made when it is asked for. All its requests carry it.
pub fn new_stop_id() -> String {
    Uuid::new_v4().to_string()
}

/// Publish an unconditional robot E-stop (`robot.estop`) over telemetry without a gateway session.
pub fn send_emergency_stop(zenoh: &zenoh::Session, robot_id: &str) -> Result<(), ArpError> {
    send_named_stop(zenoh, robot_id, new_stop_id())
}

/// The same, as the stop with this id.
pub fn send_named_stop(
    zenoh: &zenoh::Session,
    robot_id: &str,
    stop_id: String,
) -> Result<(), ArpError> {
    if !valid_robot_id(robot_id) {
        return Err(ArpError::Configuration);
    }
    send_vendor(
        zenoh,
        robot_id,
        "robot.estop",
        stop_id,
        json!({}),
        None,
        &ArpMotionFence::default(),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn send_vendor(
    zenoh: &zenoh::Session,
    robot_id: &str,
    verb: &str,
    request_id: String,
    params: Value,
    session_id: Option<&str>,
    fence: &ArpMotionFence,
    motion_generation: Option<u64>,
) -> Result<(), ArpError> {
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
    let publish = zenoh
        .put(format!("robot/{robot_id}/cmd/request"), request.to_string())
        .priority(zenoh::qos::Priority::RealTime);
    if verb == "robot.heartbeat" {
        publish
            .congestion_control(zenoh::qos::CongestionControl::Drop)
            .wait()
    } else {
        publish.wait()
    }
    .map_err(|_| ArpError::Unavailable)
}

fn subscribe_vendor_replies(
    zenoh: &zenoh::Session,
    robot_id: &str,
) -> Result<VendorReplies, ArpError> {
    zenoh
        .declare_subscriber(format!("robot/{robot_id}/cmd/response"))
        .with(RingChannel::new(32))
        .wait()
        .map_err(|_| ArpError::Unavailable)
}

fn vendor_response(response: &Value) -> Result<Value, ArpError> {
    match response["ok"].as_bool() {
        Some(true) => Ok(response["data"].clone()),
        Some(false) => response["code"]
            .as_str()
            .map(|code| Err(ArpError::rejected_with(code, response["msg"].as_str())))
            .unwrap_or(Err(ArpError::InvalidResponse)),
        None => Err(ArpError::InvalidResponse),
    }
}

/// The `outcome` of a robot-exec/1 reply.
fn execution_outcome(outcome: &Value) -> Result<Value, ArpError> {
    let error = &outcome["error"];
    match outcome["status"].as_str() {
        Some("ok") => Ok(outcome["value"].clone()),
        Some("error") => error["code"]
            .as_str()
            .map(|code| Err(ArpError::rejected_with(code, error["message"].as_str())))
            .unwrap_or(Err(ArpError::InvalidResponse)),
        _ => Err(ArpError::InvalidResponse),
    }
}

fn run_vendor_heartbeat(
    replies: &VendorReplies,
    safety_events: &VendorReplies,
    session_id: &str,
    send: impl Fn() -> Result<String, ArpError>,
    gateway_interval: Duration,
    cancelled: &AtomicBool,
) -> Result<(), ArpError> {
    let interval = |deadman| {
        gateway_interval
            .min(deadman / 3)
            .min(G1_HEARTBEAT_MAX_INTERVAL)
    };
    let mut deadman = G1_DEADMAN_DEFAULT;
    let mut next_send = Instant::now();
    let mut expires = next_send + deadman;
    let mut last_send = next_send;
    let mut pending = VecDeque::new();
    while !cancelled.load(Ordering::Acquire) {
        for _ in 0..16 {
            let Some(sample) = safety_events
                .try_recv()
                .map_err(|_| ArpError::Unavailable)?
            else {
                break;
            };
            if let Ok(event) = serde_json::from_slice::<Value>(&sample.payload().to_bytes()) {
                if event["stream"] == "robot.safety_event"
                    && event["payload"]["event"] == "deadman_timeout"
                    && event["payload"]["controller"] == session_id
                {
                    return Err(ArpError::DeadmanTripped);
                }
            }
        }
        let now = Instant::now();
        if now >= expires {
            return Err(ArpError::HeartbeatLost);
        }
        if now >= next_send {
            if pending.len() == 32 {
                pending.pop_front();
            }
            pending.push_back((send()?, now));
            last_send = now;
            next_send = now + interval(deadman);
        }
        // Replies can arrive after another tick. Keep sending on schedule and
        // measure the timeout from the send time of the last acknowledged beat.
        let Some(sample) = replies
            .recv_deadline(next_send.min(expires))
            .map_err(|_| ArpError::Unavailable)?
        else {
            continue;
        };
        let Ok(response) = serde_json::from_slice::<Value>(&sample.payload().to_bytes()) else {
            continue;
        };
        let Some(index) = pending
            .iter()
            .position(|(id, _)| response["request_id"] == id.as_str())
        else {
            continue;
        };
        vendor_response(&response)?;
        deadman = response["data"]["deadline_ms"]
            .as_u64()
            .filter(|ms| *ms > 0)
            .map(Duration::from_millis)
            .ok_or(ArpError::InvalidResponse)?;
        expires = pending[index]
            .1
            .checked_add(deadman)
            .ok_or(ArpError::InvalidResponse)?;
        pending.drain(..=index);
        next_send = last_send + interval(deadman);
    }
    Ok(())
}

impl ArpTransport for ArpWsClient {
    fn name_stop(&mut self, stop_id: &str) {
        self.stop_id = stop_id.to_owned();
    }

    fn connect(&mut self) -> Result<(), ArpError> {
        self.vendor_replies = Some(subscribe_vendor_replies(&self.zenoh, &self.robot_id)?);
        self.socket = Some(self.open_socket()?);
        Ok(())
    }

    fn execution(&mut self, op: &str, params: Value) -> Result<Value, ArpError> {
        let mut socket = match self.socket.take() {
            Some(socket) => socket,
            None => self.open_socket()?,
        };
        let call_id = match op {
            "stop" => self.stop_id.clone(),
            _ => Uuid::new_v4().to_string(),
        };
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
            return execution_outcome(&reply["outcome"]);
        }
        Err(ArpError::Unavailable)
    }

    fn vendor(
        &mut self,
        verb: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, ArpError> {
        let replies = self.vendor_replies.as_ref().ok_or(ArpError::Disconnected)?;
        let motion = matches!(
            verb,
            G1_STAND | G1_ENABLE | GENERIC_ENABLE | GENERIC_RESET | GENERIC_HANDBACK
        )
        .then_some(self.motion_generation);
        let request_id = match verb {
            "robot.estop" => self.stop_id.clone(),
            _ => Uuid::new_v4().to_string(),
        };
        send_vendor(
            &self.zenoh,
            &self.robot_id,
            verb,
            request_id.clone(),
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
                    return vendor_response(&response);
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Err(ArpError::Unavailable)
    }

    fn start_vendor_heartbeat(
        &mut self,
        session_id: &str,
        interval: Duration,
    ) -> Result<(), ArpError> {
        if self.vendor_heartbeat_failed() {
            return Err(ArpError::HeartbeatLost);
        }
        if self.vendor_heartbeat.is_some() {
            return Ok(());
        }
        self.motion_fence.allow(self.motion_generation)?;
        let replies = subscribe_vendor_replies(&self.zenoh, &self.robot_id)?;
        let safety_events = self
            .zenoh
            .declare_subscriber(format!("robot/{}/safety_event", self.robot_id))
            .with(RingChannel::new(16))
            .wait()
            .map_err(|_| ArpError::Unavailable)?;
        let zenoh = self.zenoh.clone();
        let robot_id = self.robot_id.clone();
        let session_id = session_id.to_owned();
        let fence = self.motion_fence.clone();
        let generation = self.motion_generation;
        let notify = self.heartbeat_failure.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let worker_failed = failed.clone();
        let worker = thread::Builder::new()
            .name("robot-heartbeat".into())
            .spawn(move || {
                let result = run_vendor_heartbeat(
                    &replies,
                    &safety_events,
                    &session_id,
                    || {
                        let request_id = Uuid::new_v4().to_string();
                        send_vendor(
                            &zenoh,
                            &robot_id,
                            "robot.heartbeat",
                            request_id.clone(),
                            json!({}),
                            Some(&session_id),
                            &fence,
                            Some(generation),
                        )
                        .map(|()| request_id)
                    },
                    interval,
                    &worker_cancelled,
                );
                if let Err(error) = result {
                    if !worker_cancelled.load(Ordering::Acquire) && fence.generation() == generation
                    {
                        worker_failed.store(true, Ordering::Release);
                        if let Some(notify) = notify {
                            notify(generation, error);
                        }
                    }
                }
            })
            .map_err(|_| ArpError::Unavailable)?;
        self.vendor_heartbeat = Some(VendorHeartbeat {
            cancelled,
            failed,
            worker: Some(worker),
        });
        Ok(())
    }

    fn stop_vendor_heartbeat(&mut self) {
        self.vendor_heartbeat = None;
    }

    fn vendor_heartbeat_failed(&self) -> bool {
        self.vendor_heartbeat
            .as_ref()
            .is_some_and(|heartbeat| heartbeat.failed.load(Ordering::Acquire))
    }

    /// The socket is read only while a call waits for its reply, so without this an idle link
    /// (connected without a lease, or E-stopped) leaves the gateway's pings unanswered until it
    /// closes the link: robot_gate's `websockets` server does after 20 s.
    fn keep_alive(&mut self) -> Result<(), ArpError> {
        let Some(socket) = self.socket.as_mut() else {
            return Ok(());
        };
        if answer_pings(socket) {
            Ok(())
        } else {
            self.socket = None;
            Err(ArpError::GatewayClosed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockArpTransport {
        calls: Vec<(String, Value)>,
        fail: Option<(&'static str, ArpError)>,
        advert: Option<Value>,
        advert_error: Option<ArpError>,
        capability_requests: usize,
        /// `calls.len()` at each `stop_vendor_heartbeat`, i.e. the call it preceded.
        heartbeat_stops: Vec<usize>,
        /// The next `keep_alive` finds the link closed.
        link_closed: bool,
        /// Vendor replies by verb; `null` otherwise.
        replies: std::collections::HashMap<&'static str, Value>,
        /// The vendor heartbeat loop runs.
        beating: bool,
        /// `calls.len()` at each start of the vendor heartbeat loop.
        heartbeat_starts: Vec<usize>,
        /// The calls made while the vendor heartbeat loop ran.
        beating_calls: Vec<String>,
        stop_id: String,
        /// The id that each `stop` and `robot.estop` carried.
        stop_ids: Vec<String>,
    }

    type MockArpBackend = ArpRemoteBackend<MockArpTransport>;

    impl Default for MockArpBackend {
        fn default() -> Self {
            Self::new(MockArpTransport::default())
        }
    }

    impl MockArpTransport {
        fn record(&mut self, which: &str, params: Value) -> Result<(), ArpError> {
            if self.beating {
                self.beating_calls.push(which.into());
            }
            self.calls.push((which.into(), params));
            if matches!(which, "stop" | "robot.estop") {
                self.stop_ids.push(self.stop_id.clone());
            }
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
        fn name_stop(&mut self, stop_id: &str) {
            self.stop_id = stop_id.into();
        }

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
        ) -> Result<Value, ArpError> {
            if verb == GET_CAPABILITIES {
                self.capability_requests += 1;
                if let Some(error) = self.advert_error.take() {
                    return Err(error);
                }
                return self.advert.clone().ok_or(ArpError::Unavailable);
            }
            self.record(verb, params)?;
            Ok(self.replies.get(verb).cloned().unwrap_or(Value::Null))
        }

        fn start_vendor_heartbeat(
            &mut self,
            _session_id: &str,
            _interval: Duration,
        ) -> Result<(), ArpError> {
            if !self.beating {
                self.heartbeat_starts.push(self.calls.len());
            }
            self.beating = true;
            Ok(())
        }

        fn stop_vendor_heartbeat(&mut self) {
            self.beating = false;
            self.heartbeat_stops.push(self.calls.len());
        }

        fn vendor_heartbeat_failed(&self) -> bool {
            false
        }

        fn keep_alive(&mut self) -> Result<(), ArpError> {
            if std::mem::take(&mut self.link_closed) {
                Err(ArpError::GatewayClosed)
            } else {
                Ok(())
            }
        }
    }

    fn gate_advert() -> Value {
        json!({"model":"unitree_g1_23dof_dex1","commands":[{"verb":"robot.teleop.enable"},{"verb":"robot.reset"}],
               "robot":{"joint_names":["left_hip_pitch"],"cameras":["head_rgb","left_wrist_rgb","right_wrist_rgb"],
                        "teleop_modes":["sim","lowcmd_sim"],"reports_follow_phase":true,
                        "control_groups":[{"name":"left_leg","joints":["left_hip_pitch"]}]}})
    }

    #[test]
    fn connect_reads_capabilities_and_selects_generic_verbs() {
        let mut backend = MockArpBackend::default();
        backend.transport.advert = Some(gate_advert());
        backend.connect().unwrap();
        assert_eq!(backend.verb_set(), VerbSet::Generic);
        assert_eq!(
            backend.capabilities().unwrap().teleop_modes,
            ["sim", "lowcmd_sim"]
        );
        backend.open_and_claim_lease().unwrap();
        backend.stand_up_reset().unwrap();
        backend
            .enable_teleop(TeleopMode::Named("sim".into()))
            .unwrap();
        backend.release_lease().unwrap();
        let ops: Vec<_> = backend
            .transport
            .calls
            .iter()
            .map(|(op, _)| op.as_str())
            .collect();
        assert_eq!(
            &ops[2..],
            &[
                "robot.reset",
                "robot.teleop.enable",
                "robot.teleop.disable",
                "robot.release_control",
                "release_session"
            ]
        );
        assert_eq!(
            backend.transport.calls[3].1,
            json!({"mode":"sim","watchdog_timeout_ms":100,"max_delta_rad_per_tick":0.08})
        );
        assert_eq!(backend.transport.capability_requests, 1);
    }

    #[test]
    fn capabilities_failure_falls_back_to_g1_verbs() {
        let mut backend = MockArpBackend::default();
        backend.transport.advert_error = Some(ArpError::Unavailable);
        backend.connect().unwrap();
        assert!(backend.capabilities().is_none());
        assert_eq!(backend.verb_set(), VerbSet::G1);
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::LowcmdSim).unwrap();
        assert_eq!(
            backend.transport.calls.last().unwrap().0,
            "vendor.unitree.g1.teleop.enable"
        );
    }

    #[test]
    fn advert_without_generic_enable_keeps_g1_verbs() {
        let mut backend = MockArpBackend::default();
        backend.transport.advert = Some(json!({
            "model":"g1","commands":[{"verb":"vendor.unitree.g1.teleop.enable"}]
        }));
        backend.connect().unwrap();
        assert_eq!(backend.verb_set(), VerbSet::G1);
        assert_eq!(backend.capabilities().unwrap().model, "g1");
        backend.open_and_claim_lease().unwrap();
        backend.stand_up_reset().unwrap();
        assert_eq!(
            backend.transport.calls.last().unwrap().0,
            "vendor.unitree.g1.loco.stand_up"
        );
    }

    #[test]
    fn advert_without_model_is_rejected() {
        assert!(matches!(
            RobotCapabilities::from_advert(&json!({"robot":{}})),
            Err(ArpError::InvalidResponse)
        ));
        let mut backend = MockArpBackend::default();
        backend.transport.advert = Some(json!({"robot":{}}));
        backend.connect().unwrap();
        assert!(backend.capabilities().is_none());
        assert_eq!(backend.verb_set(), VerbSet::G1);
    }

    #[test]
    fn teleop_mode_serializes_as_wire_string() {
        assert_eq!(
            serde_json::to_value(TeleopMode::ArmSdk).unwrap(),
            json!("arm_sdk")
        );
        assert_eq!(
            serde_json::to_value(TeleopMode::LowcmdSim).unwrap(),
            json!("lowcmd_sim")
        );
        assert_eq!(
            serde_json::to_value(TeleopMode::Named("sim".into())).unwrap(),
            json!("sim")
        );
    }

    #[test]
    fn controller_busy_does_not_claim_another_controller_holds_the_gateway_lease() {
        let busy = ArpError::rejected("CONTROLLER_BUSY").to_string();
        assert!(busy.contains("busy"), "{busy}");
        assert_ne!(busy, ArpError::rejected("LEASE_CONFLICT").to_string());
        assert!(ArpError::rejected("VENDOR_UNREACHABLE")
            .to_string()
            .contains("VENDOR_UNREACHABLE"));
    }

    #[test]
    fn a_rejected_request_shows_the_robots_own_reason() {
        // robot_gate's `cmd/response` and robot-exec/1 answers.
        let vendor = |code: &str, msg: Value| {
            vendor_response(&json!({"ok":false,"code":code,"msg":msg}))
                .unwrap_err()
                .to_string()
        };
        let gateway = |code: &str, message: Value| {
            execution_outcome(&json!({"status":"error","error":{"code":code,"message":message}}))
                .unwrap_err()
                .to_string()
        };
        for refused in [
            vendor("NOT_READY", json!("source_missing")),
            gateway("NOT_READY", json!("source_missing")),
        ] {
            assert_eq!(
                refused,
                "The robot rejected the request (NOT_READY: source_missing). \
                 Check gateway permissions and robot state"
            );
        }
        assert_eq!(
            vendor("INVALID_PARAMS", json!("mode must be one of ['arm_sdk']")),
            "The robot rejected the request (INVALID_PARAMS: mode must be one of ['arm_sdk']). \
             Check gateway permissions and robot state"
        );
        // Plain text, one line, 120 characters.
        assert!(gateway("NOT_READY", json!("gate\n\u{1b}is\u{202e} closed"))
            .contains("(NOT_READY: gate is closed)"));
        let long = vendor("NOT_READY", json!("x".repeat(5000)));
        assert_eq!(long.matches('x').count(), 119);
        assert!(long.contains("x\u{2026})"), "{long}");
        // No reason, or one that only repeats the code: as before.
        for nothing in [
            json!(""),
            Value::Null,
            json!({"a":1}),
            json!(" \n"),
            json!("NOT_READY"),
        ] {
            for refused in [
                vendor("NOT_READY", nothing.clone()),
                gateway("NOT_READY", nothing.clone()),
            ] {
                assert_eq!(
                    refused,
                    "The robot rejected the request (NOT_READY). \
                     Check gateway permissions and robot state"
                );
            }
        }
        // A code with its own text keeps it.
        assert_eq!(
            vendor(
                "CONTROLLER_BUSY",
                json!("auth.cmd_token must match the claimed session")
            ),
            ArpError::ControllerBusy.to_string()
        );
        assert!(matches!(
            execution_outcome(&json!({"status":"error","error":{"message":"x"}})),
            Err(ArpError::InvalidResponse)
        ));
        assert_eq!(
            execution_outcome(&json!({"status":"ok","value":{"control_epoch":"9"}})).unwrap(),
            json!({"control_epoch":"9"})
        );
    }

    #[test]
    fn only_an_answer_proves_that_a_request_did_nothing() {
        for refused in [
            ArpError::rejected("NOT_READY"),
            ArpError::rejected("CONTROLLER_BUSY"),
            ArpError::rejected("LEASE_CONFLICT"),
            ArpError::LeaseRequired,
            ArpError::Estopped,
            ArpError::Disconnected,
            ArpError::TeleopActive,
        ] {
            assert!(refused.refused(), "{refused}");
        }
        for doubtful in [
            // The gate failed while it carried the request out.
            ArpError::rejected("INTERNAL"),
            ArpError::Unavailable,
            ArpError::InvalidResponse,
            ArpError::HeartbeatLost,
            ArpError::DeadmanTripped,
            ArpError::StopUnconfirmed,
            ArpError::ReleaseUnconfirmed,
            ArpError::GatewayClosed,
        ] {
            assert!(!doubtful.refused(), "{doubtful}");
        }
    }

    #[test]
    fn vendor_heartbeat_continues_while_stand_waits_for_its_reply() {
        let (client, zenoh, requests, gateway) = g1_loopback();
        let control = thread::spawn(move || {
            let mut backend = ArpRemoteBackend::new(client);
            backend.connect().unwrap();
            backend.open_and_claim_lease().unwrap();
            backend.stand_up_reset()
        });
        let mut stand = None;
        let mut last_beat_after_stand = None;
        let mut beats_after_stand = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        while let Some(sample) = requests.recv_deadline(deadline).unwrap() {
            let request: Value = serde_json::from_slice(&sample.payload().to_bytes()).unwrap();
            match request["verb"].as_str().unwrap() {
                GET_CAPABILITIES => reply(
                    &zenoh,
                    &request["request_id"],
                    json!({"model":"g1","commands":[{"verb":"vendor.unitree.g1.teleop.enable"}]}),
                ),
                G1_STAND => stand = Some(request["request_id"].clone()),
                "robot.heartbeat" => {
                    assert_eq!(request["auth"]["cmd_token"], "lease-test");
                    reply(&zenoh, &request["request_id"], json!({"deadline_ms":180}));
                    if let Some(stand_id) = &stand {
                        let now = Instant::now();
                        if let Some(previous) = last_beat_after_stand {
                            assert!(now - previous < Duration::from_millis(130));
                        }
                        beats_after_stand += 1;
                        if beats_after_stand == 10 {
                            reply(&zenoh, stand_id, json!({}));
                            assert!(control.join().unwrap().is_ok());
                            gateway.join().unwrap();
                            return;
                        }
                        last_beat_after_stand = Some(now);
                    }
                }
                verb => panic!("unexpected verb {verb}"),
            }
        }
        panic!("missing independent vendor heartbeats while stand is waiting");
    }

    #[test]
    fn live_heartbeat_acknowledgements_do_not_hide_a_robot_deadman_event() {
        heartbeat_fault_downgrades_teleop(true);
    }

    #[test]
    fn missing_heartbeat_acknowledgements_downgrade_teleop() {
        heartbeat_fault_downgrades_teleop(false);
    }

    fn heartbeat_fault_downgrades_teleop(robot_deadman: bool) {
        let (mut client, zenoh, requests, gateway) = g1_loopback();
        let (failed, faults) = std::sync::mpsc::channel();
        client.on_heartbeat_failure(move |_, error| failed.send(error).unwrap());
        let (inspect, inspection) = std::sync::mpsc::channel();
        let control = thread::spawn(move || {
            let mut backend = ArpRemoteBackend::new(client);
            backend.connect().unwrap();
            backend.open_and_claim_lease().unwrap();
            backend.enable_teleop(TeleopMode::ArmSdk).unwrap();
            inspection.recv_timeout(Duration::from_secs(2)).unwrap();
            backend.state()
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut enabled = false;
        while let Some(sample) = requests.recv_deadline(deadline).unwrap() {
            let request: Value = serde_json::from_slice(&sample.payload().to_bytes()).unwrap();
            match request["verb"].as_str().unwrap() {
                GET_CAPABILITIES => reply(
                    &zenoh,
                    &request["request_id"],
                    json!({"model":"g1","commands":[{"verb":"vendor.unitree.g1.teleop.enable"}]}),
                ),
                G1_ENABLE => {
                    reply(&zenoh, &request["request_id"], json!({}));
                    enabled = true;
                }
                "robot.heartbeat" => {
                    if !enabled || robot_deadman {
                        reply(&zenoh, &request["request_id"], json!({"deadline_ms":500}));
                    }
                    if !enabled {
                        continue;
                    }
                    if robot_deadman {
                        zenoh.put("robot/g1-test/safety_event", json!({
                            "source":"g1-test", "stream":"robot.safety_event", "schema":"robot.safety_event.v1",
                            "payload":{"event":"deadman_timeout", "controller":"lease-test"}
                        }).to_string()).wait().unwrap();
                    }
                    let fault = faults.recv_timeout(Duration::from_secs(1)).unwrap();
                    if robot_deadman {
                        assert!(matches!(fault, ArpError::DeadmanTripped));
                    } else {
                        assert!(matches!(fault, ArpError::HeartbeatLost));
                    }
                    inspect.send(()).unwrap();
                    assert_eq!(control.join().unwrap(), ArpState::Estopped);
                    gateway.join().unwrap();
                    return;
                }
                verb => panic!("unexpected verb {verb}"),
            }
        }
        panic!("teleop never enabled");
    }

    fn reply(zenoh: &zenoh::Session, request_id: &Value, data: Value) {
        zenoh
            .put(
                "robot/g1-test/cmd/response",
                json!({
                    "request_id":request_id, "ok":true, "data":data
                })
                .to_string(),
            )
            .wait()
            .unwrap();
    }

    fn g1_loopback() -> (
        ArpWsClient,
        zenoh::Session,
        VendorReplies,
        thread::JoinHandle<()>,
    ) {
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let zenoh = zenoh::open(config).wait().unwrap();
        let requests = zenoh
            .declare_subscriber("robot/g1-test/cmd/request")
            .with(RingChannel::new(32))
            .wait()
            .unwrap();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let gateway = std::thread::spawn(move || {
            let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            for claimed in [false, true] {
                let message = socket.read().unwrap();
                let request: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
                socket.send(Message::Text(json!({
                    "schema":"robot-exec/1", "call_id":request["call_id"],
                    "outcome":{"status":"ok", "value":{
                        "session_id":"lease-test", "claimed":claimed, "heartbeat_interval_ns":"1000000000"
                    }}
                }).to_string())).unwrap();
            }
        });
        let client = ArpWsClient::new(&endpoint, "sample-token", "g1-test", zenoh.clone()).unwrap();
        (client, zenoh, requests, gateway)
    }

    // ---- P5 Task 15: id-checked Enable, hand-back, operator-only recovery prompt ----

    fn generic_leased() -> MockArpBackend {
        let mut backend = MockArpBackend::default();
        backend.transport.advert = Some(json!({
            "model":"unitree_g1_23dof_dex1",
            "commands":[{"verb":GENERIC_ENABLE},{"verb":GENERIC_DISABLE},{"verb":GENERIC_RESET},
                        {"verb":GENERIC_HANDBACK}],
            "robot":{"teleop_modes":["arm_sdk"]}
        }));
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend
    }

    fn pending_enable_reply(backend: &mut MockArpBackend, mode_id: &str) {
        backend.transport.replies.insert(
            GENERIC_ENABLE,
            json!({"applied":true,"pending":true,"mode_id":mode_id}),
        );
    }

    fn ops(backend: &MockArpBackend, from: usize) -> Vec<&str> {
        backend.transport.calls[from..]
            .iter()
            .map(|(op, _)| op.as_str())
            .collect()
    }

    /// The gateway `stop` calls without their random `stop_request_id`.
    fn stops(backend: &MockArpBackend) -> Vec<Value> {
        backend
            .transport
            .calls
            .iter()
            .filter(|(op, _)| op == "stop")
            .map(|(_, params)| {
                let mut params = params.clone();
                assert!(params["stop_request_id"].is_string(), "{params}");
                params.as_object_mut().unwrap().remove("stop_request_id");
                params
            })
            .collect()
    }

    #[test]
    fn advert_lists_handback_only_when_the_gate_has_it() {
        let backend = generic_leased();
        assert!(backend.capabilities().unwrap().supports_handback());
        assert!(!RobotCapabilities::from_advert(&gate_advert())
            .unwrap()
            .supports_handback());
    }

    #[test]
    fn enable_pending_succeeds_only_on_own_mode_id() {
        let mut backend = generic_leased();
        pending_enable_reply(&mut backend, "m-1");
        backend
            .enable_teleop(TeleopMode::Named("arm_sdk".into()))
            .unwrap();
        // The gate holds it pending until the robot grants the arm mode.
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        assert_eq!(backend.pending_enable(), Some("m-1"));
        assert!(!backend.teleop_enabled());
        // Another Enable's grant is not ours.
        assert!(backend.confirm_enable("m-2").is_err());
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        assert_eq!(backend.pending_enable(), Some("m-1"));
        backend.confirm_enable("m-1").unwrap();
        assert_eq!(backend.state(), ArpState::TeleopEnabled);
        assert_eq!(backend.pending_enable(), None);
        // A gate that grants at once (pending false) or a robot without RNC/1 replies enabled.
        for reply in [
            json!({"applied":true,"pending":false,"mode_id":"m-9"}),
            json!({"applied":true}),
        ] {
            let mut backend = generic_leased();
            backend.transport.replies.insert(GENERIC_ENABLE, reply);
            backend
                .enable_teleop(TeleopMode::Named("arm_sdk".into()))
                .unwrap();
            assert_eq!(backend.state(), ArpState::TeleopEnabled);
            assert_eq!(backend.pending_enable(), None);
        }
        // A pending reply without an id cannot be checked.
        let mut backend = generic_leased();
        backend
            .transport
            .replies
            .insert(GENERIC_ENABLE, json!({"applied":true,"pending":true}));
        assert!(matches!(
            backend.enable_teleop(TeleopMode::Named("arm_sdk".into())),
            Err(ArpError::InvalidResponse)
        ));
        assert_eq!(backend.state(), ArpState::LeaseHeld);
    }

    #[test]
    fn enable_refusal_for_other_id_ignored() {
        let mut backend = generic_leased();
        pending_enable_reply(&mut backend, "m-1");
        backend
            .enable_teleop(TeleopMode::Named("arm_sdk".into()))
            .unwrap();
        let before = backend.transport.calls.len();
        backend.refuse_enable("m-2");
        assert_eq!(backend.pending_enable(), Some("m-1"));
        backend.refuse_enable("m-1");
        assert_eq!(backend.pending_enable(), None);
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        // The gate already cancelled it: nothing to send.
        assert_eq!(backend.transport.calls.len(), before);
        assert!(backend.confirm_enable("m-1").is_err());
        assert_eq!(backend.state(), ArpState::LeaseHeld);
    }

    #[test]
    fn enable_timeout_sends_disable_and_reverts() {
        let mut backend = generic_leased();
        pending_enable_reply(&mut backend, "m-1");
        backend
            .enable_teleop(TeleopMode::Named("arm_sdk".into()))
            .unwrap();
        let before = backend.transport.calls.len();
        backend.cancel_enable("m-1").unwrap();
        assert_eq!(ops(&backend, before), [GENERIC_DISABLE]);
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        assert_eq!(backend.pending_enable(), None);
        assert!(backend.confirm_enable("m-1").is_err());
        // A stop, Reset or Release also ends a pending Enable.
        for end in ["estop", "reset", "release"] {
            let mut backend = generic_leased();
            pending_enable_reply(&mut backend, "m-1");
            backend
                .enable_teleop(TeleopMode::Named("arm_sdk".into()))
                .unwrap();
            match end {
                "estop" => backend.emergency_stop().unwrap(),
                "reset" => backend.stand_up_reset().unwrap(),
                _ => backend.release_lease().unwrap(),
            }
            assert_eq!(backend.pending_enable(), None, "{end}");
        }
    }

    #[test]
    fn handback_arm_sends_confirm_and_reads_its_id() {
        let mut backend = generic_leased();
        backend.stand_up_reset().unwrap();
        backend.transport.replies.insert(
            GENERIC_HANDBACK,
            json!({"applied":true,"handback_id":"hb-1"}),
        );
        let started = backend.handback_arm().unwrap();
        assert_eq!(started.handback_id.as_deref(), Some("hb-1"));
        assert_eq!(
            backend.transport.calls.last().unwrap(),
            &(GENERIC_HANDBACK.to_string(), json!({"confirm":true}))
        );
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        backend.transport.replies.insert(
            GENERIC_HANDBACK,
            json!({"applied":true,"handback_id":null,"already":true}),
        );
        assert_eq!(backend.handback_arm().unwrap().handback_id, None);
        backend
            .transport
            .replies
            .insert(GENERIC_HANDBACK, json!({"applied":true}));
        assert!(matches!(
            backend.handback_arm(),
            Err(ArpError::InvalidResponse)
        ));
    }

    #[test]
    fn handback_arm_needs_the_lease_and_teleop_stopped() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        assert!(matches!(
            backend.handback_arm(),
            Err(ArpError::LeaseRequired)
        ));
        let mut backend = generic_leased();
        backend
            .enable_teleop(TeleopMode::Named("arm_sdk".into()))
            .unwrap();
        assert!(matches!(
            backend.handback_arm(),
            Err(ArpError::TeleopActive)
        ));
        let mut backend = generic_leased();
        pending_enable_reply(&mut backend, "m-1");
        backend
            .enable_teleop(TeleopMode::Named("arm_sdk".into()))
            .unwrap();
        assert!(matches!(
            backend.handback_arm(),
            Err(ArpError::TeleopActive)
        ));
        backend.emergency_stop().unwrap();
        assert!(matches!(backend.handback_arm(), Err(ArpError::Estopped)));
        assert!(!backend
            .transport
            .calls
            .iter()
            .any(|(op, _)| op == GENERIC_HANDBACK));
    }

    #[test]
    fn operator_stop_names_the_prompt_only_on_the_gateway_stop() {
        let mut backend = generic_leased();
        let before = backend.transport.calls.len();
        backend
            .operator_stop("click-1", Some("prompt-1".into()))
            .unwrap();
        assert_eq!(ops(&backend, before), ["robot.estop", "stop"]);
        assert_eq!(backend.transport.calls[before].1, json!({}));
        assert_eq!(
            stops(&backend),
            [json!({"resource":"base","recover_prompt":"prompt-1"})]
        );
        assert_eq!(backend.state(), ArpState::Estopped);
        // The epoch it confirmed rearms, as after any E-stop.
        backend.stand_up_reset().unwrap();
        assert_eq!(backend.state(), ArpState::LeaseHeld);
    }

    /// Every stop has an id of its own, which both of its requests carry and Studio can ask for.
    #[test]
    fn both_requests_of_a_stop_carry_its_id() {
        let mut backend = generic_leased();
        assert_eq!(backend.take_sent_stop(), None);
        backend.operator_stop("click-1", None).unwrap();
        assert_eq!(backend.take_sent_stop().as_deref(), Some("click-1"));
        assert_eq!(backend.take_sent_stop(), None);
        backend
            .operator_stop("click-2", Some("prompt-1".into()))
            .unwrap();
        assert_eq!(backend.take_sent_stop().as_deref(), Some("click-2"));
        let ids = &backend.transport.stop_ids;
        assert_eq!(*ids, ["click-1", "click-1", "click-2", "click-2"]);
        // Nobody clicked: a heartbeat that the gateway refuses, and the stop that Stand / Reset
        // reads the epoch with.
        backend.stand_up_reset().unwrap();
        assert_eq!(backend.take_sent_stop(), None, "it had the epoch");
        backend.transport.fail = Some(("heartbeat", ArpError::rejected("SESSION_EXPIRED")));
        assert!(backend.maintain_lease().is_err());
        let lost = backend.take_sent_stop().unwrap();
        backend.rearm_epoch = None;
        backend.stand_up_reset().unwrap();
        let reset = backend.take_sent_stop().unwrap();
        let ids = &backend.transport.stop_ids[4..];
        assert_eq!(ids, [lost.as_str(), lost.as_str(), reset.as_str()]);
        assert!(lost != reset && !lost.starts_with("click") && !reset.starts_with("click"));
    }

    #[test]
    fn a_stop_the_robot_did_not_confirm_reads_stop_unconfirmed() {
        // In FAULT the gate answers a reconfirm Stop STOP_UNCONFIRMED until the robot reports
        // ESTOPPED: the stop latched, and Stand / Reset reads the epoch back later.
        let mut backend = generic_leased();
        backend.transport.fail = Some(("stop", ArpError::rejected("STOP_UNCONFIRMED")));
        assert!(matches!(
            backend.operator_stop("click-1", Some("prompt-1".into())),
            Err(ArpError::StopUnconfirmed)
        ));
        assert_eq!(backend.state(), ArpState::Estopped);
        let before = backend.transport.calls.len();
        backend.stand_up_reset().unwrap();
        assert_eq!(
            ops(&backend, before),
            [
                "release_session",
                "stop",
                "rearm",
                "open_session",
                "claim",
                GENERIC_RESET
            ]
        );
    }

    /// A confirming click on E-Stop: the plain stop of its press, which a gate in FAULT leaves
    /// unconfirmed, then the one that names the prompt.
    #[test]
    fn a_stop_naming_the_prompt_follows_an_unconfirmed_plain_one() {
        let mut backend = generic_leased();
        let before = backend.transport.calls.len();
        backend.transport.fail = Some(("stop", ArpError::rejected("STOP_UNCONFIRMED")));
        assert!(matches!(
            backend.emergency_stop(),
            Err(ArpError::StopUnconfirmed)
        ));
        backend
            .operator_stop("click-1", Some("prompt-1".into()))
            .unwrap();
        assert_eq!(
            ops(&backend, before),
            ["robot.estop", "stop", "robot.estop", "stop"]
        );
        assert_eq!(
            stops(&backend),
            [
                json!({"resource":"base"}),
                json!({"resource":"base","recover_prompt":"prompt-1"})
            ]
        );
        assert_eq!(backend.state(), ArpState::Estopped);
        // The second one confirmed the epoch: Stand / Reset needs no stop of its own.
        let before = backend.transport.calls.len();
        backend.stand_up_reset().unwrap();
        assert!(!ops(&backend, before).contains(&"stop"));
    }

    #[test]
    fn a_stop_naming_the_prompt_is_sent_after_a_plain_one_that_got_no_answer() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        // It serves one connection at a time and never answers the plain stop.
        let gateway = thread::spawn(move || {
            let mut stops = Vec::new();
            while stops.len() < 2 {
                let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
                while let Ok(Message::Text(request)) = socket.read() {
                    let request: Value = serde_json::from_str(&request).unwrap();
                    let params = request["operation"]["params"].clone();
                    if request["operation"]["op"] == "stop" {
                        let is_plain = params["recover_prompt"].is_null();
                        let id = request["call_id"].as_str().unwrap().to_owned();
                        stops.push((params["recover_prompt"].clone(), Instant::now(), id));
                        if is_plain {
                            continue;
                        }
                    }
                    let reply = json!({
                        "schema":"robot-exec/1", "call_id":request["call_id"],
                        "outcome":{"status":"ok", "value":{
                            "session_id":"lease-1", "claimed":request["operation"]["op"] == "claim",
                            "heartbeat_interval_ns":"1000000000", "control_epoch":"7"
                        }}
                    });
                    socket.send(Message::Text(reply.to_string())).unwrap();
                }
            }
            stops
        });
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let zenoh = zenoh::open(config).wait().unwrap();
        let _robot = VendorResponder::start(&zenoh, "two-stops");
        let client = ArpWsClient::new(&endpoint, "sample-token", "two-stops", zenoh).unwrap();
        let mut backend = ArpRemoteBackend::new(client);
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        assert!(matches!(
            backend.emergency_stop(),
            Err(ArpError::Unavailable)
        ));
        backend
            .operator_stop("click-1", Some("prompt-1".into()))
            .unwrap();
        drop(backend);
        let stops = gateway.join().unwrap();
        assert_eq!(stops[0].0, Value::Null);
        assert_eq!(stops[1].0, "prompt-1");
        assert_eq!(stops[1].2, "click-1");
        assert_ne!(stops[0].2, "click-1");
        // Studio gives up on the first one after its own time-out and opens a new link at once.
        let between = stops[1].1 - stops[0].1;
        assert!(
            between >= RPC_TIMEOUT && between < RPC_TIMEOUT + Duration::from_secs(1),
            "{between:?}"
        );
    }

    #[test]
    fn heartbeat_failure_and_reset_stops_never_carry_prompt() {
        // A lease heartbeat the gateway refuses stops the robot without a prompt.
        let mut backend = generic_leased();
        backend.transport.fail = Some(("heartbeat", ArpError::rejected("SESSION_EXPIRED")));
        assert!(backend.maintain_lease().is_err());
        assert_eq!(backend.state(), ArpState::Estopped);
        // Stand / Reset after a stop without an epoch reads it back with its own stop.
        let mut reset = generic_leased();
        reset.transport.fail = Some(("stop", ArpError::Unavailable));
        assert!(reset.operator_stop("click-1", None).is_err());
        reset.stand_up_reset().unwrap();
        assert_eq!(reset.state(), ArpState::LeaseHeld);
        for backend in [&backend, &reset] {
            let stops = stops(backend);
            assert!(!stops.is_empty());
            assert!(
                stops.iter().all(|stop| stop == &json!({"resource":"base"})),
                "{stops:?}"
            );
        }
        // Without a prompt the operator's Stop is exactly the E-stop.
        let sent = |stop: &dyn Fn(&mut MockArpBackend) -> Result<(), ArpError>| {
            let mut backend = generic_leased();
            backend.stand_up_reset().unwrap();
            let before = backend.transport.calls.len();
            stop(&mut backend).unwrap();
            let mut calls = backend.transport.calls[before..].to_vec();
            for (_, params) in &mut calls {
                if let Some(params) = params.as_object_mut() {
                    params.remove("stop_request_id");
                }
            }
            (
                calls,
                backend.state(),
                backend.transport.heartbeat_stops.clone(),
            )
        };
        assert_eq!(
            sent(&|backend| backend.operator_stop("click-1", None)),
            sent(&|backend| backend.emergency_stop())
        );
    }

    #[test]
    fn release_never_sends_a_vendor_heartbeat_after_release_session() {
        // Ruling T7: on a mode_port gate a vendor heartbeat without a lease re-arms the vendor
        // watchdog, which only a new lease disarms: a deadman E-stop follows ~500 ms later.
        let flows: [(&str, fn(&mut MockArpBackend)); 4] = [
            ("enable_release", |backend| {
                backend
                    .enable_teleop(TeleopMode::Named("arm_sdk".into()))
                    .unwrap();
                backend.release_lease().unwrap();
            }),
            ("handback_release", |backend| {
                backend.stand_up_reset().unwrap();
                backend.transport.replies.insert(
                    GENERIC_HANDBACK,
                    json!({"applied":true,"handback_id":"hb-1"}),
                );
                backend.handback_arm().unwrap();
                backend.release_lease().unwrap();
            }),
            ("unconfirmed_release_retried", |backend| {
                backend.stand_up_reset().unwrap();
                backend.transport.fail = Some(("release_session", ArpError::Unavailable));
                assert!(backend.release_lease().is_err());
                backend.next_heartbeat = Instant::now();
                backend.maintain_lease().unwrap();
                backend.release_lease().unwrap();
            }),
            ("estop_reset_reclaim", |backend| {
                backend.stand_up_reset().unwrap();
                backend.emergency_stop().unwrap();
                backend.stand_up_reset().unwrap();
                backend.release_lease().unwrap();
            }),
        ];
        for (name, flow) in flows {
            let mut backend = generic_leased();
            flow(&mut backend);
            let transport = &backend.transport;
            assert!(!transport.beating, "{name}: still beating");
            assert!(
                !transport
                    .beating_calls
                    .iter()
                    .any(|op| op == "release_session"),
                "{name}: release_session while beating: {:?}",
                transport.beating_calls
            );
            // Every beat loop starts under a lease: the last claim or release before it is a claim.
            for &at in &transport.heartbeat_starts {
                let lease = transport.calls[..at]
                    .iter()
                    .rev()
                    .map(|(op, _)| op.as_str())
                    .find(|op| matches!(*op, "claim" | "release_session"));
                assert_eq!(
                    lease,
                    Some("claim"),
                    "{name}: heartbeat started at call {at} without a lease: {:?}",
                    transport.calls
                );
            }
            assert!(!transport.heartbeat_starts.is_empty(), "{name}");
        }
    }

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
    fn release_stops_the_vendor_heartbeat_before_release_control() {
        // A beat the robot accepts after release_control re-arms its deadman, which then latches.
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::ArmSdk).unwrap();
        backend.release_lease().unwrap();
        let transport = &backend.transport;
        let release_control = transport
            .calls
            .iter()
            .position(|(op, _)| op == "robot.release_control")
            .unwrap();
        assert!(
            transport.heartbeat_stops.contains(&release_control),
            "heartbeat stopped before calls {:?} of {:?}",
            transport.heartbeat_stops,
            transport.calls
        );
    }

    #[test]
    fn deadman_message_is_robot_neutral() {
        let message = ArpError::DeadmanTripped.to_string();
        assert!(
            message.contains("deadman") && !message.contains("damped"),
            "{message}"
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
    fn rearm_disarmed_sends_gateway_rearm_without_stand_up_or_teleop() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::LowcmdSim).unwrap();
        backend.operator_stop("stop-ext-1", None).unwrap();
        assert_eq!(backend.state(), ArpState::Estopped);

        backend.rearm_disarmed("Studio operator rearm").unwrap();
        assert_eq!(backend.state(), ArpState::Connected);
        assert!(!backend.teleop_enabled());
        assert!(backend.maintain_lease().is_ok());
        assert_eq!(backend.state(), ArpState::Connected);

        let calls = &backend.transport.calls;
        assert!(
            calls.iter().any(|(op, params)| {
                op == "rearm" && params["reason"] == "Studio operator rearm"
            }),
            "expected gateway rearm call in {calls:?}"
        );
        assert!(
            !calls.iter().any(|(op, _)| op.contains("stand_up")),
            "rearm_disarmed must not send stand_up: {calls:?}"
        );
        let enable_count = calls.iter().filter(|(op, _)| op.contains("enable")).count();
        assert_eq!(enable_count, 1, "rearm_disarmed must not re-enable teleop: {calls:?}");
    }

    #[test]
    fn rearm_disarmed_failure_keeps_estopped_state() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.emergency_stop().unwrap();
        assert_eq!(backend.state(), ArpState::Estopped);

        backend.transport.fail = Some(("rearm", ArpError::rejected("EPOCH_MISMATCH")));
        assert!(backend.rearm_disarmed("Studio operator rearm").is_err());
        assert_eq!(backend.state(), ArpState::Estopped);
    }

    #[test]
    fn mark_remote_estop_clears_vendor_state_and_stops_heartbeat() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.enable_teleop(TeleopMode::LowcmdSim).unwrap();
        assert_eq!(backend.state(), ArpState::TeleopEnabled);
        let stops_before = backend.transport.heartbeat_stops.len();

        backend.mark_remote_estop();
        assert_eq!(backend.state(), ArpState::Estopped);
        assert!(!backend.teleop_enabled());
        assert!(backend.transport.heartbeat_stops.len() > stops_before);
        assert!(backend.maintain_lease().is_ok());
        assert_eq!(backend.state(), ArpState::Estopped);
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

    #[test]
    fn reset_after_a_stop_without_an_epoch_reads_it_back_rearms_and_reclaims() {
        // The gate latched on its own (VR stop gesture) and took the lease back, so robot.estop
        // with the old session fails; or the gateway stop reply was lost. Either way Studio's
        // E-stop confirmed no control epoch, and Stand / Reset must still recover.
        for (failure, cleanup) in [
            (
                "robot.estop",
                &["vendor.unitree.g1.teleop.disable", "release_session"][..],
            ),
            ("stop", &["release_session"][..]),
        ] {
            let mut backend = MockArpBackend::default();
            backend.connect().unwrap();
            backend.open_and_claim_lease().unwrap();
            backend.enable_teleop(TeleopMode::ArmSdk).unwrap();
            let error = if failure == "stop" {
                ArpError::Unavailable
            } else {
                ArpError::rejected("SESSION_EXPIRED")
            };
            backend.transport.fail = Some((failure, error));
            assert!(backend.emergency_stop().is_err(), "{failure}");
            assert_eq!(backend.state(), ArpState::Estopped);
            let before = backend.transport.calls.len();
            backend.stand_up_reset().unwrap();
            assert_eq!(backend.state(), ArpState::LeaseHeld, "{failure}");
            let calls = &backend.transport.calls[before..];
            let ops = calls.iter().map(|(op, _)| op.as_str()).collect::<Vec<_>>();
            let recovery = [
                "stop",
                "rearm",
                "open_session",
                "claim",
                "vendor.unitree.g1.loco.stand_up",
            ];
            assert_eq!(ops, [cleanup, &recovery[..]].concat(), "{failure}");
            assert_eq!(
                calls[cleanup.len() + 1].1,
                json!({"resource":"base","expected_epoch":"9","reason":"Studio operator reset"})
            );
        }
    }

    #[test]
    fn a_failed_rearm_reads_the_epoch_again_on_the_next_reset() {
        // E.g. another tool rearmed the gate, which then latched again under a new epoch.
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.open_and_claim_lease().unwrap();
        backend.emergency_stop().unwrap();
        backend.transport.fail = Some(("rearm", ArpError::rejected("EPOCH_MISMATCH")));
        assert!(backend.stand_up_reset().is_err());
        assert_eq!(backend.state(), ArpState::Estopped);
        let before = backend.transport.calls.len();
        backend.stand_up_reset().unwrap();
        let ops = backend.transport.calls[before..]
            .iter()
            .map(|(op, _)| op.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ops,
            [
                "stop",
                "rearm",
                "open_session",
                "claim",
                "vendor.unitree.g1.loco.stand_up"
            ]
        );
    }

    #[test]
    fn a_closed_link_reads_disconnected_only_without_a_lease() {
        let mut backend = MockArpBackend::default();
        backend.connect().unwrap();
        backend.transport.link_closed = true;
        assert!(matches!(
            backend.maintain_lease(),
            Err(ArpError::GatewayClosed)
        ));
        assert_eq!(backend.state(), ArpState::Disconnected);
        backend.maintain_lease().unwrap();
        backend.open_and_claim_lease().unwrap();
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        assert_eq!(backend.transport.capability_requests, 2);
        // Under a lease or a stop, the next gateway call reconnects: nothing to show.
        backend.transport.link_closed = true;
        backend.maintain_lease().unwrap();
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        backend.emergency_stop().unwrap();
        backend.transport.link_closed = true;
        backend.maintain_lease().unwrap();
        assert_eq!(backend.state(), ArpState::Estopped);
    }

    /// Idle the way Studio's control worker does: `maintain_lease` every 25 ms.
    fn idle(backend: &mut impl ArpRemoteControl, duration: Duration) -> Vec<ArpError> {
        let until = Instant::now() + duration;
        let mut errors = Vec::new();
        while Instant::now() < until {
            if let Err(error) = backend.maintain_lease() {
                errors.push(error);
            }
            thread::sleep(Duration::from_millis(25));
        }
        errors
    }

    #[test]
    fn an_idle_link_answers_the_gateway_keepalive_while_connected_and_estopped() {
        // robot_gate's `websockets` server pings every 20 s and closes the link when a pong is
        // 20 s late; scaled down here. Neither state sends lease heartbeats.
        let gateway = KeepaliveGateway::start(ms(100), ms(400), None);
        let (mut backend, _robot) = gateway.backend("ws-keepalive");
        backend.connect().unwrap();
        assert!(idle(&mut backend, Duration::from_secs(1)).is_empty());
        assert_eq!(backend.state(), ArpState::Connected);
        backend.open_and_claim_lease().unwrap();
        backend.emergency_stop().unwrap();
        assert!(idle(&mut backend, Duration::from_secs(1)).is_empty());
        backend.stand_up_reset().unwrap();
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        assert_eq!(gateway.keepalive_closes.load(Ordering::Acquire), 0);
        assert_eq!(gateway.connections.load(Ordering::Acquire), 1);
    }

    #[test]
    fn a_link_the_gateway_closes_reads_disconnected_and_claim_reconnects() {
        let gateway = KeepaliveGateway::start(
            Duration::from_secs(20),
            Duration::from_secs(20),
            Some(ms(100)),
        );
        let (mut backend, _robot) = gateway.backend("ws-closed");
        backend.connect().unwrap();
        // Reported once and not shown as Connected, rather than a Connected link whose next
        // call times out.
        let errors = idle(&mut backend, ms(600));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].to_string().contains("closed the connection"),
            "{}",
            errors[0]
        );
        assert_eq!(backend.state(), ArpState::Disconnected);
        backend.open_and_claim_lease().unwrap();
        assert_eq!(backend.state(), ArpState::LeaseHeld);
        assert_eq!(gateway.connections.load(Ordering::Acquire), 2);
        assert_eq!(gateway.ops(), ["open_session", "claim"]);
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// A robot-exec/1 gateway with the keepalive of Python `websockets`, robot_gate's server: a
    /// ping every `ping_interval`, the link closed with 1011 when the pong is `ping_timeout` late.
    struct KeepaliveGateway {
        endpoint: String,
        ops: Arc<Mutex<Vec<String>>>,
        connections: Arc<std::sync::atomic::AtomicUsize>,
        keepalive_closes: Arc<std::sync::atomic::AtomicUsize>,
        stop: Arc<AtomicBool>,
    }

    impl Drop for KeepaliveGateway {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
        }
    }

    impl KeepaliveGateway {
        /// `close_first_after` also closes the first connection, as a restarted gateway does.
        fn start(
            ping_interval: Duration,
            ping_timeout: Duration,
            close_first_after: Option<Duration>,
        ) -> Self {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let gateway = Self {
                endpoint: format!("ws://{}", listener.local_addr().unwrap()),
                ops: Arc::default(),
                connections: Arc::default(),
                keepalive_closes: Arc::default(),
                stop: Arc::default(),
            };
            let ops = gateway.ops.clone();
            let connections = gateway.connections.clone();
            let closes = gateway.keepalive_closes.clone();
            let stop = gateway.stop.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let Ok((stream, _)) = listener.accept() else {
                        thread::sleep(ms(5));
                        continue;
                    };
                    let first = connections.fetch_add(1, Ordering::AcqRel) == 0;
                    let close_after = close_first_after.filter(|_| first);
                    let (ops, closes, stop) = (ops.clone(), closes.clone(), stop.clone());
                    thread::spawn(move || {
                        serve_with_keepalive(
                            stream,
                            (ping_interval, ping_timeout),
                            close_after,
                            &ops,
                            &closes,
                            &stop,
                        )
                    });
                }
            });
            gateway
        }

        fn ops(&self) -> Vec<String> {
            self.ops.lock().unwrap().clone()
        }

        /// A backend on this gateway; Zenoh vendor verbs go to the returned responder.
        fn backend(&self, robot_id: &str) -> (ArpRemoteBackend, VendorResponder) {
            let mut config = zenoh::Config::default();
            config
                .insert_json5("scouting/multicast/enabled", "false")
                .unwrap();
            let zenoh = zenoh::open(config).wait().unwrap();
            let robot = VendorResponder::start(&zenoh, robot_id);
            let client = ArpWsClient::new(&self.endpoint, "sample-token", robot_id, zenoh).unwrap();
            (ArpRemoteBackend::new(client), robot)
        }
    }

    fn serve_with_keepalive(
        stream: TcpStream,
        (ping_interval, ping_timeout): (Duration, Duration),
        close_after: Option<Duration>,
        ops: &Mutex<Vec<String>>,
        keepalive_closes: &std::sync::atomic::AtomicUsize,
        stop: &AtomicBool,
    ) {
        use tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};

        stream.set_nonblocking(false).unwrap();
        let Ok(mut socket) = tungstenite::accept(stream) else {
            return;
        };
        socket.get_ref().set_read_timeout(Some(ms(5))).unwrap();
        let close = |socket: &mut WebSocket<TcpStream>, reason: &'static str| {
            let frame = CloseFrame {
                code: CloseCode::Error,
                reason: reason.into(),
            };
            let _ = socket.close(Some(frame));
            let _ = socket.flush();
        };
        let opened = Instant::now();
        let mut next_ping = opened + ping_interval;
        let mut ping_sent = None;
        let mut sessions = 0;
        while !stop.load(Ordering::Acquire) {
            let now = Instant::now();
            if close_after.is_some_and(|after| now >= opened + after) {
                return close(&mut socket, "going away");
            }
            match ping_sent {
                Some(sent) if now >= sent + ping_timeout => {
                    keepalive_closes.fetch_add(1, Ordering::AcqRel);
                    return close(&mut socket, "keepalive ping timeout");
                }
                None if now >= next_ping => {
                    if socket.send(Message::Ping(b"keepalive".to_vec())).is_err() {
                        return;
                    }
                    ping_sent = Some(now);
                }
                _ => {}
            }
            let request = match socket.read() {
                Ok(Message::Text(request)) => request,
                Ok(Message::Pong(_)) => {
                    ping_sent = None;
                    next_ping = Instant::now() + ping_interval;
                    continue;
                }
                Ok(Message::Close(_)) => return,
                Ok(_) => continue,
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue
                }
                Err(_) => return,
            };
            let request: Value = serde_json::from_str(&request).unwrap();
            let op = request["operation"]["op"].as_str().unwrap().to_owned();
            let value = match op.as_str() {
                "open_session" => {
                    sessions += 1;
                    json!({"session_id":format!("lease-{sessions}"),"claimed":false,
                           "heartbeat_interval_ns":"200000000"})
                }
                "claim" => json!({"session_id":request["operation"]["params"]["session_id"],
                                  "claimed":true,"heartbeat_interval_ns":"200000000"}),
                "heartbeat" => json!({"released":false,"session":{"claimed":true}}),
                "stop" | "rearm" => json!({"control_epoch":"7"}),
                _ => json!({"released":true}),
            };
            ops.lock().unwrap().push(op);
            let reply = json!({
                "schema":"robot-exec/1","call_id":request["call_id"],
                "outcome":{"status":"ok","value":value}
            });
            if socket.send(Message::Text(reply.to_string())).is_err() {
                return;
            }
        }
    }

    /// Answers every Zenoh vendor verb: a generic advert, heartbeat deadlines, `{}` otherwise.
    struct VendorResponder {
        stop: Arc<AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl VendorResponder {
        fn start(zenoh: &zenoh::Session, robot_id: &str) -> Self {
            let requests = zenoh
                .declare_subscriber(format!("robot/{robot_id}/cmd/request"))
                .with(RingChannel::new(64))
                .wait()
                .unwrap();
            let zenoh = zenoh.clone();
            let responses = format!("robot/{robot_id}/cmd/response");
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = stop.clone();
            let worker = thread::spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    let Ok(Some(sample)) = requests.recv_deadline(Instant::now() + ms(20)) else {
                        continue;
                    };
                    let request: Value =
                        serde_json::from_slice(&sample.payload().to_bytes()).unwrap();
                    let data = match request["verb"].as_str().unwrap() {
                        GET_CAPABILITIES => json!({"model":"fake_robot",
                            "commands":[{"verb":GENERIC_ENABLE},{"verb":GENERIC_RESET}]}),
                        "robot.heartbeat" => json!({"deadline_ms":500}),
                        _ => json!({}),
                    };
                    let response =
                        json!({"request_id":request["request_id"],"ok":true,"data":data});
                    zenoh.put(&responses, response.to_string()).wait().unwrap();
                }
            });
            Self {
                stop,
                worker: Some(worker),
            }
        }
    }

    impl Drop for VendorResponder {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}
