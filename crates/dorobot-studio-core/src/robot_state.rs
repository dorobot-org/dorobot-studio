//! The robot gate's `robot.state` stream: lease, teleop phase and robot state as the gate sees them.

use serde::Deserialize;
use serde_json::Value;
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

const STATE_STREAM: &str = "robot.state";
const SAFETY_STREAM: &str = "robot.safety_event";
// The gate's schema; the G1 node's lowstate shares the stream name on the same port.
const STATE_SCHEMA: &str = "robot.state.v1";
const MAX_STATE_BYTES: usize = 4 * 1024;

pub fn robot_state_topic(robot_id: &str) -> String {
    format!("robot/{robot_id}/state")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GateState {
    Idle,
    Leased,
    Teleop,
    Estopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GatePhase {
    None,
    Approach,
    Follow,
}

/// What a message says of one field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Said<T = String> {
    Value(T),
    /// An explicit null.
    Null,
    /// The field is missing, or nothing that Studio can read: evidence of nothing.
    #[default]
    Unknown,
}

impl<T> Said<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Value(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }
}

impl Said {
    pub fn text(&self) -> Option<&str> {
        self.value().map(String::as_str)
    }

    /// A non-empty string or null.
    fn read(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            value => text(value).map_or(Self::Unknown, Self::Value),
        }
    }
}

impl<T: Into<String>> From<Option<T>> for Said {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, |value| Self::Value(value.into()))
    }
}

/// The gate's Enable bookkeeping (`mode`, RNC/1 profiles only): the mode request waiting for the
/// robot's receipt, and the one whose receipt started forwarding. Both gates add their verdict on
/// the stop on Grip release; the Isaac gate's `mode` has only that.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GateMode {
    pub pending: Said,
    pub granted: Said,
    /// `on`, `legacy`, `unsupported`, or null: no grant or scope, a session not decided yet, or
    /// a driver status that is stale or another session's.
    pub release_stop: Said,
    /// Why the session is `legacy` or still pending; only from a status of the current session.
    pub release_mode_reason: Said,
}

impl GateMode {
    /// The gate says that it neither starts an Enable nor forwards under one.
    pub fn is_off(&self) -> bool {
        self.pending.is_null() && self.granted.is_null()
    }
}

/// The gate's latest arm hand-back (`handback`): `status` is `pending`, `done`, `failed` or
/// `interrupted`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandbackReport {
    pub id: String,
    pub status: String,
    pub reason: Option<String>,
}

/// How old the driver's last `robot_status` was when the gate sent the message
/// (`robot.status_age_ms`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusAge {
    /// The gate does not say.
    #[default]
    Unknown,
    /// The driver never reported to this gate.
    Never,
    Ms(u64),
}

/// When the gate made a message (`robot.sent`): `mono_ns` on the `CLOCK_MONOTONIC` of the computer
/// that was started as `boot`. Messages of one start can be compared, the wall clock never counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub boot: Option<String>,
    pub mono_ns: u64,
}

impl Sent {
    fn read(value: &Value) -> Option<Self> {
        let sent = value.as_object()?;
        let boot = match Said::read(sent.get("boot").unwrap_or(&Value::Null)) {
            Said::Unknown => return None,
            boot => boot.value().cloned(),
        };
        let mono_ns = sent.get("mono_ns")?.as_u64()?;
        Some(Self { boot, mono_ns })
    }

    /// By this computer's clock.
    pub fn is_here(&self) -> bool {
        is_same_boot(self.boot.as_deref(), host_boot_id())
    }
}

/// Without an id, two starts are not known to be the same.
fn is_same_boot(one: Option<&str>, other: Option<&str>) -> bool {
    one.is_some() && one == other
}

/// Which start of which computer this is; none where the system does not say.
pub fn host_boot_id() -> Option<&'static str> {
    static ID: OnceLock<Option<String>> = OnceLock::new();
    let read = || {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(id.trim().to_owned()).filter(|id| !id.is_empty())
    };
    ID.get_or_init(read).as_deref()
}

/// What the gate relays of the robot driver (`robot`, RNC/1 profiles only). It is the driver's last
/// report, however old: `status_age` says whether the driver still reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RobotReport {
    /// `confirmed`, `unconfirmed` or null.
    pub freeze: Said,
    /// The driver's fault reason; null without a fault.
    pub fault: Said,
    pub recoverable: bool,
    /// The id of the gate's open recovery prompt: a Stop that carries it re-confirms the fault.
    pub recover_prompt: Said,
    pub status_age: StatusAge,
    /// The robot took the newest stop that the gate knows of, whoever asked for it.
    pub stop_confirmed: bool,
    /// The id of the newest stop that a client asked for.
    pub stop_request: Said,
    /// When the gate made this message; none if it does not say, or not readably.
    pub sent: Option<Sent>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RobotStateMsg {
    pub gate_state: GateState,
    pub phase: GatePhase,
    pub robot_state: Option<String>,
    /// The driver's arm overlay (`arm_sdk`, `releasing`, …); null when handed back, or before the
    /// driver's first report.
    pub arm_mode: Said,
    pub mode: GateMode,
    pub handback: Said<HandbackReport>,
    /// `None` for a gate without the RNC/1 additions.
    pub robot: Option<RobotReport>,
}

impl RobotStateMsg {
    /// A message with only the fields every gate sends.
    pub fn new(gate_state: GateState, phase: GatePhase, robot_state: Option<String>) -> Self {
        Self {
            gate_state,
            phase,
            robot_state,
            arm_mode: Said::Unknown,
            mode: GateMode::default(),
            handback: Said::Unknown,
            robot: None,
        }
    }

    /// The open recovery prompt's id, if the gate publishes one.
    pub fn recover_prompt(&self) -> Option<&str> {
        self.robot.as_ref()?.recover_prompt.text()
    }

    /// When the gate made the message.
    pub fn sent(&self) -> Option<&Sent> {
        self.robot.as_ref()?.sent.as_ref()
    }

    /// Everything that a message of an RNC/1 gate says is there, and can be read.
    pub fn is_whole(&self) -> bool {
        self.robot.as_ref().is_some_and(|report| {
            let is_missing = [
                &self.arm_mode,
                &self.mode.pending,
                &self.mode.granted,
                &report.freeze,
                &report.fault,
                &report.recover_prompt,
            ];
            !is_missing.into_iter().any(Said::is_unknown) && !self.handback.is_unknown()
        })
    }

    /// The moment from which the message's age counts: when it was made, or, if only another
    /// computer's clock knows that, when it reached Studio at `received` (`received_ns` by
    /// `CLOCK_MONOTONIC`, read after it). None for one that is made later than it arrived.
    pub fn counts_from(&self, received: Instant, received_ns: Option<u64>) -> Option<Instant> {
        match self.sent() {
            Some(sent) if sent.is_here() => {
                let under_way = received_ns?.checked_sub(sent.mono_ns)?;
                received.checked_sub(Duration::from_nanos(under_way))
            }
            _ => Some(received),
        }
    }
}

/// The newest message of one gate, by when it was made.
#[derive(Debug, Default)]
pub struct NewestSent(Option<Sent>);

impl NewestSent {
    /// Whether this message was not made before that one, which it then replaces.
    pub fn admits(&mut self, state: &RobotStateMsg) -> bool {
        let Some(sent) = state.sent() else {
            return true;
        };
        let is_older = self.0.as_ref().is_some_and(|newest| {
            is_same_boot(sent.boot.as_deref(), newest.boot.as_deref())
                && sent.mono_ns < newest.mono_ns
        });
        // One without a boot id can't be compared with the next one.
        if !is_older && sent.boot.is_some() {
            self.0 = Some(sent.clone());
        }
        !is_older
    }
}

#[derive(Deserialize)]
struct Envelope {
    stream: String,
    #[serde(default)]
    schema: String,
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    gate_state: GateState,
    phase: GatePhase,
    robot_state: Option<String>,
    // The RNC/1 additions are read leniently: a malformed one is unknown, the message stays.
    #[serde(default = "missing")]
    arm_mode: Value,
    #[serde(default)]
    mode: Value,
    #[serde(default = "missing")]
    handback: Value,
    #[serde(default)]
    robot: Value,
}

/// Nothing that any of these fields may be.
fn missing() -> Value {
    Value::Bool(false)
}

/// A non-empty string.
fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// A field of an object, if it is one.
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Bool(false))
}

impl Payload {
    /// The gate says `unknown` if the driver's report has no readable mode.
    fn arm_mode(&self) -> Said {
        match Said::read(&self.arm_mode) {
            Said::Value(mode) if mode == "unknown" => Said::Unknown,
            mode => mode,
        }
    }

    fn handback(&self) -> Said<HandbackReport> {
        if self.handback.is_null() {
            return Said::Null;
        }
        let read = || {
            Some(HandbackReport {
                id: text(&self.handback["id"])?,
                status: text(&self.handback["status"])?,
                reason: text(&self.handback["reason"]),
            })
        };
        read().map_or(Said::Unknown, Said::Value)
    }

    fn robot(&self) -> Option<RobotReport> {
        let robot = &self.robot;
        robot.as_object()?;
        let fault = match field(robot, "fault") {
            // Any other truthy value still names a fault.
            fault @ (Value::Number(_) | Value::Array(_) | Value::Object(_) | Value::Bool(true)) => {
                Said::Value(fault.to_string())
            }
            fault => Said::read(fault),
        };
        let recover_prompt = match field(robot, "recover_prompt") {
            Value::Null => Said::Null,
            prompt => text(&prompt["id"]).map_or(Said::Unknown, Said::Value),
        };
        Some(RobotReport {
            freeze: Said::read(field(robot, "freeze")),
            fault,
            recoverable: field(robot, "recoverable") == true,
            recover_prompt,
            status_age: match field(robot, "status_age_ms") {
                Value::Null => StatusAge::Never,
                age => age
                    .as_f64()
                    .filter(|ms| *ms >= 0.0)
                    .map_or(StatusAge::Unknown, |ms| StatusAge::Ms(ms as u64)),
            },
            stop_confirmed: field(robot, "stop_confirmed") == true,
            stop_request: Said::read(field(robot, "stop_request")),
            sent: Sent::read(field(robot, "sent")),
        })
    }
}

/// Read the gate's `robot.state` stream envelope (schema `robot.state.v1`); anything else, or
/// anything malformed, is `None`.
pub fn parse_robot_state(payload: &[u8]) -> Option<RobotStateMsg> {
    if payload.len() > MAX_STATE_BYTES {
        return None;
    }
    let envelope: Envelope = serde_json::from_slice(payload).ok()?;
    if envelope.stream != STATE_STREAM || envelope.schema != STATE_SCHEMA {
        return None;
    }
    let payload = envelope.payload;
    Some(RobotStateMsg {
        arm_mode: payload.arm_mode(),
        mode: GateMode {
            pending: Said::read(field(&payload.mode, "pending")),
            granted: Said::read(field(&payload.mode, "granted")),
            release_stop: Said::read(field(&payload.mode, "release_stop")),
            release_mode_reason: Said::read(field(&payload.mode, "release_mode_reason")),
        },
        handback: payload.handback(),
        robot: payload.robot(),
        gate_state: payload.gate_state,
        phase: payload.phase,
        robot_state: payload.robot_state,
    })
}

pub fn robot_safety_event_topic(robot_id: &str) -> String {
    format!("robot/{robot_id}/safety_event")
}

/// The gate's `enable_refused` safety event: it cancelled the pending Enable `mode_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnableRefused {
    pub mode_id: String,
    pub reason: String,
}

/// Read an `enable_refused` event from the gate's `robot.safety_event` stream; any other event,
/// or anything malformed, is `None`.
pub fn parse_enable_refused(payload: &[u8]) -> Option<EnableRefused> {
    let details = safety_event_details(payload, "enable_refused")?;
    Some(EnableRefused {
        mode_id: text(&details["mode_id"])?,
        reason: text(&details["reason"]).unwrap_or_else(|| "unknown".into()),
    })
}

/// The gate's `mode_lost` safety event: it stopped forwarding under the grant `mode_id`, without
/// latching. `robot.state` then shows no grant, but not why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeLost {
    pub mode_id: String,
    pub reason: Option<String>,
}

/// Read a `mode_lost` event like [`parse_enable_refused`].
pub fn parse_mode_lost(payload: &[u8]) -> Option<ModeLost> {
    let details = safety_event_details(payload, "mode_lost")?;
    Some(ModeLost {
        mode_id: text(&details["mode_id"])?,
        reason: text(&details["reason"]),
    })
}

/// The `details` of the safety event named `event`.
fn safety_event_details(payload: &[u8], event: &str) -> Option<Value> {
    if payload.len() > MAX_STATE_BYTES {
        return None;
    }
    let mut envelope: Value = serde_json::from_slice(payload).ok()?;
    (envelope["stream"] == SAFETY_STREAM && envelope["payload"]["event"] == event)
        .then(|| envelope["payload"]["details"].take())
}

const PLAIN_TEXT_CHARS: usize = 120;

/// What a robot or recorder wrote, as one plain line of at most 120 characters: no control
/// characters and no marks that hide or reorder text. `None` when nothing is left.
pub fn plain_text(text: &str) -> Option<String> {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c,
                '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}')
    };
    let words: Vec<String> = text
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !hidden(*c)).collect())
        .filter(|word: &String| !word.is_empty())
        .collect();
    let mut line = words.join(" ");
    if let Some((cut, _)) = line.char_indices().nth(PLAIN_TEXT_CHARS) {
        line.truncate(cut);
        line.pop();
        line.push('\u{2026}');
    }
    (!line.is_empty()).then_some(line)
}

/// An RFC 3339 time as date and minute in this computer's time zone; `None` if it is not one.
pub fn local_time(rfc3339: &str) -> Option<String> {
    time_in(rfc3339, &chrono::Local)
}

fn time_in<Tz: chrono::TimeZone>(rfc3339: &str, zone: &Tz) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let time = chrono::DateTime::parse_from_rfc3339(rfc3339).ok()?;
    Some(
        time.with_timezone(zone)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn envelope(stream: &str, payload: &Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "envelope_version": "1.0",
            "spec_version": "1.0.0",
            "source": "g1-shelf-sim",
            "stream": stream,
            "schema": "robot.state.v1",
            "seq": 7,
            "ts": "2026-12-14T10:00:00.000Z",
            "payload": payload,
        }))
        .unwrap()
    }

    #[test]
    fn parses_gate_state_envelope() {
        let payload = json!({
            "gate_state": "TELEOP", "phase": "APPROACH",
            "robot_state": "RUNNING", "lease_holder": "studio",
        });
        assert_eq!(
            parse_robot_state(&envelope("robot.state", &payload)),
            Some(RobotStateMsg::new(
                GateState::Teleop,
                GatePhase::Approach,
                Some("RUNNING".into())
            ))
        );
        // Before the robot reports, the gate sends a null robot_state.
        let idle = json!({"gate_state": "IDLE", "phase": "NONE", "robot_state": null, "lease_holder": null});
        assert_eq!(
            parse_robot_state(&envelope("robot.state", &idle)),
            Some(RobotStateMsg::new(GateState::Idle, GatePhase::None, None))
        );

        assert_eq!(
            parse_robot_state(&envelope("robot.safety_event", &payload)),
            None
        );
        // The G1 node's lowstate shares the stream name and port; only the gate's schema counts.
        let mut lowstate: Value =
            serde_json::from_slice(&envelope("robot.state", &payload)).unwrap();
        lowstate["schema"] = json!("vendor.unitree.g1.lowstate.v1");
        assert_eq!(
            parse_robot_state(&serde_json::to_vec(&lowstate).unwrap()),
            None
        );
        lowstate.as_object_mut().unwrap().remove("schema").unwrap();
        assert_eq!(
            parse_robot_state(&serde_json::to_vec(&lowstate).unwrap()),
            None
        );
        assert_eq!(
            parse_robot_state(&serde_json::to_vec(&payload).unwrap()),
            None
        );
        let mut unknown = payload.clone();
        unknown["gate_state"] = json!("ARMED");
        assert_eq!(parse_robot_state(&envelope("robot.state", &unknown)), None);
        let mut oversized = payload;
        oversized["lease_holder"] = json!("x".repeat(4096));
        assert_eq!(
            parse_robot_state(&envelope("robot.state", &oversized)),
            None
        );
        assert_eq!(
            robot_state_topic("g1-shelf-sim"),
            "robot/g1-shelf-sim/state"
        );
    }

    /// A `robot.state` payload as the gate sends it with `gate.mode_port` (rnc1.py `_rnc1_state`).
    fn rnc1_payload() -> Value {
        json!({
            "gate_state": "LEASED", "phase": "NONE", "robot_state": "FAULT", "lease_holder": "studio",
            "arm_mode": "arm_sdk",
            "handback": {"id": "hb-1", "status": "pending", "reason": null},
            "mode": {"pending": "m-2", "granted": null},
            "robot": {
                "backend": "arm_sdk", "device_id": "g1-mac:aa:bb:cc:dd:ee:ff", "device_age_ms": 12,
                "boot_id": "boot-1", "epoch": 7,
                "limits": {"max_delta_rad": 0.08, "fsm_allowlist": [], "clamp_ticks": 0},
                "freeze": "unconfirmed", "fault": "telemetry_lost", "recoverable": true,
                "claimed": true, "recover_prompt": {"id": "prompt-1"},
            },
        })
    }

    #[test]
    fn parses_rnc1_mode_handback_and_robot_blocks() {
        let msg = parse_robot_state(&envelope("robot.state", &rnc1_payload())).unwrap();
        assert_eq!(msg.gate_state, GateState::Leased);
        assert_eq!(msg.arm_mode.text(), Some("arm_sdk"));
        assert_eq!(
            msg.mode,
            GateMode {
                pending: Said::Value("m-2".into()),
                granted: Said::Null,
                ..GateMode::default()
            }
        );
        assert_eq!(
            msg.handback,
            Said::Value(HandbackReport {
                id: "hb-1".into(),
                status: "pending".into(),
                reason: None
            })
        );
        assert_eq!(
            msg.robot,
            Some(RobotReport {
                freeze: Said::Value("unconfirmed".into()),
                fault: Said::Value("telemetry_lost".into()),
                recoverable: true,
                recover_prompt: Said::Value("prompt-1".into()),
                status_age: StatusAge::Unknown,
                stop_confirmed: false,
                stop_request: Said::Unknown,
                sent: None,
            })
        );
        assert_eq!(msg.recover_prompt(), Some("prompt-1"));

        // Consumed or no window: the gate sends null, as for a hand-back before the first.
        let mut quiet = rnc1_payload();
        quiet["robot"]["recover_prompt"] = Value::Null;
        quiet["robot"]["fault"] = Value::Null;
        quiet["robot"]["freeze"] = Value::Null;
        quiet["handback"] = Value::Null;
        quiet["mode"] = json!({"pending": null, "granted": "m-2"});
        let msg = parse_robot_state(&envelope("robot.state", &quiet)).unwrap();
        assert_eq!(msg.recover_prompt(), None);
        assert_eq!(msg.handback, Said::Null);
        assert_eq!(msg.mode.granted.text(), Some("m-2"));
        let robot = msg.robot.unwrap();
        assert_eq!((robot.fault, robot.freeze), (Said::Null, Said::Null));

        // A malformed addition drops only itself, never the gate state.
        let mut odd = rnc1_payload();
        odd["handback"] = json!({"id": 5, "status": "done"});
        odd["mode"] = json!("granted");
        odd["robot"]["recover_prompt"] = json!("prompt-1");
        odd["robot"]["fault"] = json!({"code": 3});
        let msg = parse_robot_state(&envelope("robot.state", &odd)).unwrap();
        assert_eq!(msg.gate_state, GateState::Leased);
        assert_eq!(msg.handback, Said::Unknown);
        assert_eq!(msg.mode, GateMode::default());
        assert_eq!(msg.recover_prompt(), None);
        assert_eq!(msg.robot.unwrap().fault.text(), Some(r#"{"code":3}"#));

        // A gate without mode_port sends none of them.
        let legacy = json!({"gate_state": "TELEOP", "phase": "FOLLOW", "robot_state": "RUNNING"});
        let msg = parse_robot_state(&envelope("robot.state", &legacy)).unwrap();
        assert_eq!(
            msg,
            RobotStateMsg::new(GateState::Teleop, GatePhase::Follow, Some("RUNNING".into()))
        );
    }

    /// `rnc1_payload` with the field at this pointer changed, or taken away.
    fn changed(at: &str, value: Option<Value>) -> RobotStateMsg {
        let mut payload = rnc1_payload();
        let (parent, key) = at.rsplit_once('/').unwrap();
        let parent = payload.pointer_mut(parent).unwrap();
        match value {
            Some(value) => parent[key] = value,
            None => _ = parent.as_object_mut().unwrap().remove(key),
        }
        parse_robot_state(&envelope("robot.state", &payload)).unwrap()
    }

    #[test]
    fn a_value_null_and_nothing_readable_are_kept_apart() {
        type Field = fn(&RobotStateMsg) -> Said;
        let fields: [(&str, Field); 7] = [
            ("/arm_mode", |msg| msg.arm_mode.clone()),
            ("/mode/pending", |msg| msg.mode.pending.clone()),
            ("/mode/granted", |msg| msg.mode.granted.clone()),
            ("/robot/freeze", |msg| msg.robot.clone().unwrap().freeze),
            ("/robot/fault", |msg| msg.robot.clone().unwrap().fault),
            ("/robot/stop_request", |msg| {
                msg.robot.clone().unwrap().stop_request
            }),
            ("/robot/recover_prompt/id", |msg| {
                msg.robot.clone().unwrap().recover_prompt
            }),
        ];
        for (at, field) in fields {
            let read = |value: Option<Value>| field(&changed(at, value));
            assert_eq!(read(Some(json!("x"))), Said::Value("x".into()), "{at}");
            for wrong in [None, Some(json!(false)), Some(json!(""))] {
                assert_eq!(read(wrong.clone()), Said::Unknown, "{at}: {wrong:?}");
            }
            if !at.ends_with("/id") {
                assert_eq!(read(Some(Value::Null)), Said::Null, "{at}");
            }
            // Whatever it is, a fault is one.
            let number = match at {
                "/robot/fault" => Said::Value("3".into()),
                _ => Said::Unknown,
            };
            assert_eq!(read(Some(json!(3))), number, "{at}");
        }
        // The driver's report had no readable mode.
        let unknown = changed("/arm_mode", Some(json!("unknown")));
        assert_eq!(unknown.arm_mode, Said::Unknown);
        for (wrong, at) in [
            (json!({"id": null}), "/robot/recover_prompt"),
            (json!("prompt-1"), "/robot/recover_prompt"),
        ] {
            let msg = changed(at, Some(wrong));
            assert_eq!(msg.robot.unwrap().recover_prompt, Said::Unknown);
        }
        let gone = changed("/robot/recover_prompt", Some(Value::Null));
        assert_eq!(gone.robot.unwrap().recover_prompt, Said::Null);
        let handback = |value| changed("/handback", value).handback;
        assert_eq!(handback(Some(Value::Null)), Said::Null);
        for wrong in [None, Some(json!({"id": "hb-1"})), Some(json!("done"))] {
            assert_eq!(handback(wrong), Said::Unknown);
        }
        for (value, is_confirmed) in [
            (Some(json!(true)), true),
            (Some(json!("true")), false),
            (Some(json!(1)), false),
            (None, false),
        ] {
            let report = changed("/robot/stop_confirmed", value).robot.unwrap();
            assert_eq!(report.stop_confirmed, is_confirmed);
        }
    }

    #[test]
    fn a_message_is_whole_if_every_field_says_something() {
        assert!(parse_robot_state(&envelope("robot.state", &rnc1_payload()))
            .unwrap()
            .is_whole());
        for at in [
            "/arm_mode",
            "/mode",
            "/mode/pending",
            "/mode/granted",
            "/handback",
            "/robot",
            "/robot/freeze",
            "/robot/fault",
            "/robot/recover_prompt",
        ] {
            assert!(!changed(at, None).is_whole(), "{at}");
        }
    }

    #[test]
    fn a_message_counts_from_when_it_was_made_if_this_computer_knows() {
        let here = host_boot_id().unwrap();
        let (now, now_ns) = (Instant::now(), 10_000_000_000);
        let from = |sent: Value| {
            let msg = changed("/robot/sent", Some(sent));
            msg.counts_from(now, Some(now_ns))
        };
        let ago = |ns: u64| now.checked_sub(Duration::from_nanos(ns));
        let made = |mono_ns: u64| from(json!({"boot": here, "mono_ns": mono_ns}));
        assert_eq!(made(now_ns), ago(0));
        assert_eq!(made(now_ns - 3_100_000_000), ago(3_100_000_000));
        // Later than it arrived: it is no evidence of anything.
        assert_eq!(made(now_ns + 1), None);
        // Another clock's, or none.
        for sent in [
            json!({"boot": "another", "mono_ns": 1}),
            json!({"boot": null, "mono_ns": now_ns + 1}),
            json!({"mono_ns": 1}),
            json!({"boot": here, "mono_ns": -1}),
            json!({"boot": here}),
            json!({"boot": 5, "mono_ns": 1}),
            json!({"boot": "", "mono_ns": 1}),
            Value::Null,
        ] {
            assert_eq!(from(sent.clone()), ago(0), "{sent}");
        }
        let read = |sent: Value| changed("/robot/sent", Some(sent)).sent().cloned();
        for boot in [Some("another".to_owned()), None] {
            let sent = Sent { boot, mono_ns: 1 };
            assert_eq!(
                read(json!({"boot": sent.boot, "mono_ns": 1})),
                Some(sent.clone())
            );
            assert!(!sent.is_here());
        }
        for wrong in [
            json!({"boot": here, "mono_ns": -1}),
            json!({"boot": here, "mono_ns": 1.5}),
            json!({"boot": here, "mono_ns": "1"}),
            json!({"boot": here}),
            json!({"boot": 5, "mono_ns": 1}),
            json!({"boot": "", "mono_ns": 1}),
            json!([here, 1]),
        ] {
            assert_eq!(read(wrong.clone()), None, "{wrong}");
        }
        // A computer that does not say which start it is compares with none.
        assert!(is_same_boot(Some("a"), Some("a")));
        assert!(!is_same_boot(Some("a"), Some("b")));
        assert!(!is_same_boot(None, None));
    }

    #[test]
    fn a_message_made_before_the_newest_one_is_not_admitted() {
        let msg = |boot: Option<&str>, mono_ns: u64| {
            changed(
                "/robot/sent",
                Some(json!({"boot": boot, "mono_ns": mono_ns})),
            )
        };
        let mut newest = NewestSent::default();
        for (boot, mono_ns, admitted) in [
            (Some("a"), 5, true),
            (Some("a"), 4, false),
            (Some("a"), 5, true),
            (Some("a"), 7, true),
            (Some("a"), 6, false),
            // Another start of the computer: its clock began anew.
            (Some("b"), 1, true),
            (Some("b"), 0, false),
            // Nobody can tell.
            (None, 9, true),
            (None, 1, true),
            (Some("b"), 0, false),
        ] {
            assert_eq!(
                newest.admits(&msg(boot, mono_ns)),
                admitted,
                "{boot:?} {mono_ns}"
            );
        }
        let mut newest = NewestSent::default();
        assert!(newest.admits(&msg(Some("a"), 5)));
        assert!(newest.admits(&changed("/robot/sent", None)));
        assert!(!newest.admits(&msg(Some("a"), 4)), "it forgot the newest");
    }

    #[test]
    fn reads_only_enable_refused_safety_events() {
        let event = |payload: Value| {
            serde_json::to_vec(&json!({
                "stream": "robot.safety_event", "schema": "robot.safety_event.v1",
                "seq": 3, "payload": payload,
            }))
            .unwrap()
        };
        assert_eq!(
            parse_enable_refused(&event(json!({
                "event": "enable_refused", "details": {"reason": "mode_timeout", "mode_id": "m-1"}
            }))),
            Some(EnableRefused {
                mode_id: "m-1".into(),
                reason: "mode_timeout".into()
            })
        );
        assert_eq!(
            parse_enable_refused(&event(json!({
                "event": "mode_lost", "details": {"reason": "x", "mode_id": "m-1"}
            }))),
            None
        );
        assert_eq!(
            parse_enable_refused(&event(json!({
                "event": "enable_refused", "details": {"reason": "mode_timeout"}
            }))),
            None
        );
        assert_eq!(
            robot_safety_event_topic("g1-shelf-sim"),
            "robot/g1-shelf-sim/safety_event"
        );
    }

    #[test]
    fn reads_the_age_of_the_drivers_last_status() {
        let age = |value: Value| {
            let mut payload = rnc1_payload();
            payload["robot"]["status_age_ms"] = value;
            parse_robot_state(&envelope("robot.state", &payload))
                .unwrap()
                .robot
                .unwrap()
                .status_age
        };
        assert_eq!(age(json!(0)), StatusAge::Ms(0));
        assert_eq!(age(json!(1001)), StatusAge::Ms(1001));
        assert_eq!(age(json!(250.6)), StatusAge::Ms(250));
        // The gate runs, but the driver never reported to it.
        assert_eq!(age(Value::Null), StatusAge::Never);
        // Not an age: nothing is known about the driver, the rest of the block still counts.
        for odd in [json!("12"), json!(-1), json!(true)] {
            assert_eq!(age(odd), StatusAge::Unknown);
        }
        // A gate that does not send the field yet.
        let msg = parse_robot_state(&envelope("robot.state", &rnc1_payload())).unwrap();
        assert_eq!(msg.robot.unwrap().status_age, StatusAge::Unknown);
    }

    #[test]
    fn reads_why_teleop_stopped() {
        let event = |payload: Value| {
            serde_json::to_vec(&json!({
                "stream": "robot.safety_event", "schema": "robot.safety_event.v1",
                "seq": 3, "payload": payload,
            }))
            .unwrap()
        };
        assert_eq!(
            parse_mode_lost(&event(json!({
                "event": "mode_lost", "details": {"reason": "stream_lost", "mode_id": "m-1"}
            }))),
            Some(ModeLost {
                mode_id: "m-1".into(),
                reason: Some("stream_lost".into())
            })
        );
        assert_eq!(
            parse_mode_lost(&event(json!({
                "event": "mode_lost", "details": {"reason": "", "mode_id": "m-1"}
            })))
            .unwrap()
            .reason,
            None
        );
        for other in [
            json!({"event": "enable_refused", "details": {"reason": "x", "mode_id": "m-1"}}),
            json!({"event": "mode_lost", "details": {"reason": "x"}}),
            json!({"event": "deadman_timeout", "controller": "s-1"}),
        ] {
            assert_eq!(parse_mode_lost(&event(other)), None);
        }
    }

    #[test]
    fn shows_a_robot_side_time_in_the_testers_zone() {
        let shanghai = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
        assert_eq!(
            time_in("2026-12-22T10:00:00+00:00", &shanghai).as_deref(),
            Some("2026-12-22 18:00")
        );
        // The date changes with the zone, and any offset is read.
        assert_eq!(
            time_in("2026-12-22T20:30:59-01:00", &shanghai).as_deref(),
            Some("2026-12-23 05:30")
        );
        for odd in ["", "tomorrow", "2026-12-22", "2026-12-22T10:00:00"] {
            assert_eq!(time_in(odd, &shanghai), None, "{odd}");
        }
        assert_eq!(
            local_time("2026-12-22T10:00:00+00:00"),
            time_in("2026-12-22T10:00:00+00:00", &chrono::Local)
        );
    }

    #[test]
    fn plain_text_is_one_short_line() {
        assert_eq!(
            plain_text("source_missing").as_deref(),
            Some("source_missing")
        );
        assert_eq!(
            plain_text(" gate is\n e-stopped;\t\u{1b}[31mrearm\u{7} first\r\n").as_deref(),
            Some("gate is e-stopped; [31mrearm first")
        );
        // Marks that reorder or hide text are control characters too.
        assert_eq!(
            plain_text("a\u{202e}b\u{2028}c\u{200b}d\u{feff}").as_deref(),
            Some("ab cd")
        );
        assert_eq!(plain_text("\u{0}\n\t "), None);
        assert_eq!(plain_text(&"x".repeat(120)), Some("x".repeat(120)));
        let long = plain_text(&"\u{4f4d}".repeat(121)).unwrap();
        assert_eq!(long.chars().count(), 120);
        assert!(long.ends_with('\u{2026}'));
    }

    /// The gate's verdict on the stop on Grip release (`mode.release_stop`) and why it is still
    /// pending (`mode.release_mode_reason`): both gates send them, the Isaac gate without `robot`.
    #[test]
    fn parses_release_stop_and_reason() {
        let mut rnc1 = rnc1_payload();
        rnc1["mode"] = json!({
            "pending": null, "granted": "m-2",
            "release_stop": "on", "release_mode_reason": null, "release_arms": ["held", null],
        });
        let msg = parse_robot_state(&envelope("robot.state", &rnc1)).unwrap();
        assert_eq!(msg.mode.release_stop, Said::Value("on".into()));
        assert_eq!(msg.mode.release_mode_reason, Said::Null);
        // The Enable bookkeeping reads as before.
        assert_eq!(msg.mode.pending, Said::Null);
        assert_eq!(msg.mode.granted.text(), Some("m-2"));
        assert!(msg.is_whole());

        // The Isaac gate: a `mode` block of only the release fields, and no `robot`.
        let isaac = json!({
            "gate_state": "TELEOP", "phase": "FOLLOW", "robot_state": "RUNNING",
            "lease_holder": "studio",
            "mode": {
                "release_stop": null, "release_mode_reason": "partial_clutch_keys",
                "release_arms": [null, null],
            },
        });
        let msg = parse_robot_state(&envelope("robot.state", &isaac)).unwrap();
        assert_eq!(msg.robot, None);
        assert_eq!(msg.mode.release_stop, Said::Null);
        assert_eq!(
            msg.mode.release_mode_reason,
            Said::Value("partial_clutch_keys".into())
        );
        // Neither an Enable nor its absence is said.
        assert!(msg.mode.pending.is_unknown() && msg.mode.granted.is_unknown());
        assert!(!msg.mode.is_off());
        for value in ["legacy", "unsupported"] {
            let msg = changed("/mode/release_stop", Some(json!(value)));
            assert_eq!(msg.mode.release_stop, Said::Value(value.into()));
        }

        // A gate before the stop on release says nothing of it, and its message stays whole.
        let msg = parse_robot_state(&envelope("robot.state", &rnc1_payload())).unwrap();
        assert!(msg.mode.release_stop.is_unknown());
        assert!(msg.mode.release_mode_reason.is_unknown());
        assert!(msg.is_whole());
        let legacy = json!({"gate_state": "TELEOP", "phase": "FOLLOW", "robot_state": "RUNNING"});
        let msg = parse_robot_state(&envelope("robot.state", &legacy)).unwrap();
        assert_eq!(msg.mode, GateMode::default());

        // Anything else is nothing Studio can read, never a verdict; the message stays.
        type Field = fn(&RobotStateMsg) -> Said;
        let fields: [(&str, Field); 2] = [
            ("/mode/release_stop", |msg| msg.mode.release_stop.clone()),
            ("/mode/release_mode_reason", |msg| {
                msg.mode.release_mode_reason.clone()
            }),
        ];
        for (at, field) in fields {
            let read = |value: Option<Value>| field(&changed(at, value));
            assert_eq!(read(Some(Value::Null)), Said::Null, "{at}");
            for wrong in [
                None,
                Some(json!("")),
                Some(json!(true)),
                Some(json!(1)),
                Some(json!(["on"])),
                Some(json!({"value": "on"})),
            ] {
                assert_eq!(read(wrong.clone()), Said::Unknown, "{at}: {wrong:?}");
            }
        }
        let mut odd = rnc1_payload();
        odd["mode"] = json!("on");
        let msg = parse_robot_state(&envelope("robot.state", &odd)).unwrap();
        assert_eq!(msg.gate_state, GateState::Leased);
        assert_eq!(msg.mode, GateMode::default());
    }
}
