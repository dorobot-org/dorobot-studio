//! The robot gate's `robot.state` stream: lease, teleop phase and robot state as the gate sees them.

use serde::Deserialize;
use serde_json::Value;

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

/// The gate's Enable bookkeeping (`mode`, RNC/1 profiles only): the mode request waiting for the
/// robot's receipt, and the one whose receipt started forwarding.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GateMode {
    pub pending: Option<String>,
    pub granted: Option<String>,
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

/// What the gate relays of the robot driver (`robot`, RNC/1 profiles only). It is the driver's last
/// report, however old: `status_age` says whether the driver still reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RobotReport {
    /// `confirmed`, `unconfirmed` or none.
    pub freeze: Option<String>,
    /// The driver's fault reason; none without a fault.
    pub fault: Option<String>,
    pub recoverable: bool,
    /// The id of the gate's open recovery prompt: a Stop that carries it re-confirms the fault.
    pub recover_prompt: Option<String>,
    pub status_age: StatusAge,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RobotStateMsg {
    pub gate_state: GateState,
    pub phase: GatePhase,
    pub robot_state: Option<String>,
    /// The driver's arm overlay (`arm_sdk`, `releasing`, …); none when handed back or unknown.
    pub arm_mode: Option<String>,
    pub mode: GateMode,
    pub handback: Option<HandbackReport>,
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
            arm_mode: None,
            mode: GateMode::default(),
            handback: None,
            robot: None,
        }
    }

    /// The open recovery prompt's id, if the gate publishes one.
    pub fn recover_prompt(&self) -> Option<&str> {
        self.robot.as_ref()?.recover_prompt.as_deref()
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
    // The RNC/1 additions are read leniently: a malformed one is dropped, not the message.
    #[serde(default)]
    arm_mode: Value,
    #[serde(default)]
    mode: Value,
    #[serde(default)]
    handback: Value,
    #[serde(default)]
    robot: Value,
}

/// A non-empty string.
fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

impl Payload {
    fn handback(&self) -> Option<HandbackReport> {
        Some(HandbackReport {
            id: text(&self.handback["id"])?,
            status: text(&self.handback["status"])?,
            reason: text(&self.handback["reason"]),
        })
    }

    fn robot(&self) -> Option<RobotReport> {
        let robot = self.robot.as_object()?;
        let field = |key: &str| robot.get(key).unwrap_or(&Value::Null);
        // Any other truthy fault value still names a fault.
        let fault = match field("fault") {
            Value::Null | Value::Bool(false) => None,
            Value::String(reason) => (!reason.is_empty()).then(|| reason.clone()),
            other => Some(other.to_string()),
        };
        Some(RobotReport {
            freeze: text(field("freeze")),
            fault,
            recoverable: field("recoverable") == &Value::Bool(true),
            recover_prompt: text(&field("recover_prompt")["id"]),
            status_age: match robot.get("status_age_ms") {
                Some(Value::Null) => StatusAge::Never,
                age => age
                    .and_then(Value::as_f64)
                    .filter(|ms| *ms >= 0.0)
                    .map_or(StatusAge::Unknown, |ms| StatusAge::Ms(ms as u64)),
            },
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
        arm_mode: text(&payload.arm_mode),
        mode: GateMode {
            pending: text(&payload.mode["pending"]),
            granted: text(&payload.mode["granted"]),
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
        assert_eq!(msg.arm_mode.as_deref(), Some("arm_sdk"));
        assert_eq!(
            msg.mode,
            GateMode {
                pending: Some("m-2".into()),
                granted: None
            }
        );
        assert_eq!(
            msg.handback,
            Some(HandbackReport {
                id: "hb-1".into(),
                status: "pending".into(),
                reason: None
            })
        );
        assert_eq!(
            msg.robot,
            Some(RobotReport {
                freeze: Some("unconfirmed".into()),
                fault: Some("telemetry_lost".into()),
                recoverable: true,
                recover_prompt: Some("prompt-1".into()),
                status_age: StatusAge::Unknown,
            })
        );
        assert_eq!(msg.recover_prompt(), Some("prompt-1"));

        // Consumed or no window: the gate sends null; the hand-back block is absent until used.
        let mut quiet = rnc1_payload();
        quiet["robot"]["recover_prompt"] = Value::Null;
        quiet["robot"]["fault"] = Value::Null;
        quiet["robot"]["freeze"] = Value::Null;
        quiet["handback"] = Value::Null;
        quiet["mode"] = json!({"pending": null, "granted": "m-2"});
        let msg = parse_robot_state(&envelope("robot.state", &quiet)).unwrap();
        assert_eq!(msg.recover_prompt(), None);
        assert_eq!(msg.handback, None);
        assert_eq!(msg.mode.granted.as_deref(), Some("m-2"));
        let robot = msg.robot.unwrap();
        assert_eq!((robot.fault, robot.freeze), (None, None));

        // A malformed addition drops only itself, never the gate state.
        let mut odd = rnc1_payload();
        odd["handback"] = json!({"id": 5, "status": "done"});
        odd["mode"] = json!("granted");
        odd["robot"]["recover_prompt"] = json!("prompt-1");
        odd["robot"]["fault"] = json!({"code": 3});
        let msg = parse_robot_state(&envelope("robot.state", &odd)).unwrap();
        assert_eq!(msg.gate_state, GateState::Leased);
        assert_eq!(msg.handback, None);
        assert_eq!(msg.mode, GateMode::default());
        assert_eq!(msg.recover_prompt(), None);
        assert_eq!(msg.robot.unwrap().fault.as_deref(), Some(r#"{"code":3}"#));

        // A gate without mode_port sends none of them.
        let legacy = json!({"gate_state": "TELEOP", "phase": "FOLLOW", "robot_state": "RUNNING"});
        let msg = parse_robot_state(&envelope("robot.state", &legacy)).unwrap();
        assert_eq!(
            msg,
            RobotStateMsg::new(GateState::Teleop, GatePhase::Follow, Some("RUNNING".into()))
        );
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
}
