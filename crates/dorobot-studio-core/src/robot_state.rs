//! The robot gate's `robot.state` stream: lease, teleop phase and robot state as the gate sees them.

use serde::Deserialize;

const STATE_STREAM: &str = "robot.state";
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

#[derive(Clone, Debug, PartialEq)]
pub struct RobotStateMsg {
    pub gate_state: GateState,
    pub phase: GatePhase,
    pub robot_state: Option<String>,
}

#[derive(Deserialize)]
struct Envelope {
    stream: String,
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    gate_state: GateState,
    phase: GatePhase,
    robot_state: Option<String>,
}

/// Read a `robot.state` stream envelope; anything else, or anything malformed, is `None`.
pub fn parse_robot_state(payload: &[u8]) -> Option<RobotStateMsg> {
    if payload.len() > MAX_STATE_BYTES {
        return None;
    }
    let envelope: Envelope = serde_json::from_slice(payload).ok()?;
    (envelope.stream == STATE_STREAM).then_some(RobotStateMsg {
        gate_state: envelope.payload.gate_state,
        phase: envelope.payload.phase,
        robot_state: envelope.payload.robot_state,
    })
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
            Some(RobotStateMsg {
                gate_state: GateState::Teleop,
                phase: GatePhase::Approach,
                robot_state: Some("RUNNING".into()),
            })
        );
        // Before the robot reports, the gate sends a null robot_state.
        let idle = json!({"gate_state": "IDLE", "phase": "NONE", "robot_state": null, "lease_holder": null});
        assert_eq!(
            parse_robot_state(&envelope("robot.state", &idle)),
            Some(RobotStateMsg {
                gate_state: GateState::Idle,
                phase: GatePhase::None,
                robot_state: None,
            })
        );

        assert_eq!(
            parse_robot_state(&envelope("robot.safety_event", &payload)),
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
}
