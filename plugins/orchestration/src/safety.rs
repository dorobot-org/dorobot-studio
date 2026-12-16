//! What a tester must know about the robot: one state, the most urgent, from the gate's
//! `robot.state` and what Studio remembers of its own requests. No widgets here.

use crate::screen::ROBOT_STATE_FRESH;
use dorobot_studio_core::{
    i18n::Language,
    robot_state::{plain_text, GateMode, GateState, RobotReport, RobotStateMsg, StatusAge},
};
use std::time::{Duration, Instant};

/// The driver reports every 200 ms; the gate itself stops forwarding after a second without it.
const DRIVER_SILENT: Duration = Duration::from_secs(1);
/// The driver's fault when the robot leaves the motion modes that allow arm commands; the mode's
/// number may follow.
const LEFT_ALLOWED_MODE: &str = "fsm_left_allowlist";

/// The state of the robot that a tester must act on, the most urgent first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Safety {
    /// The robot's driver does not report: nothing Studio sends may reach the arm.
    DriverSilent,
    /// The robot was told to stop and has not confirmed it.
    StopUnconfirmed,
    Fault(String),
    LeftAllowedMode,
    /// A fault whose recovery prompt is open: a confirming click on E-Stop ends it.
    Recoverable {
        keep_clear: bool,
    },
    /// Studio enabled teleop, but the gate forwards nothing any more.
    TeleopStopped {
        reason: Option<String>,
    },
}

impl Safety {
    /// Like an active E-stop; the others are warnings.
    pub fn is_alarm(&self) -> bool {
        matches!(self, Self::DriverSilent | Self::StopUnconfirmed)
    }

    /// The remote is the right answer only while the driver may hold the arm.
    pub fn text(&self, language: Language, arm_may_be_held: bool) -> String {
        let english = language == Language::English;
        let act = match (english, arm_may_be_held) {
            (true, true) => "use the robot's remote",
            (true, false) => "call the engineer",
            (false, true) => "请用机器人遥控器",
            (false, false) => "请叫工程人员",
        };
        match self {
            Self::DriverSilent if english => format!("Robot driver not responding — {act}"),
            Self::DriverSilent => format!("机器人驱动没有响应——{act}"),
            Self::StopUnconfirmed if english => format!("Stop NOT confirmed — {act}"),
            Self::StopUnconfirmed => format!("停止未确认——{act}"),
            Self::Fault(code) if english => format!("Robot fault: {code}"),
            Self::Fault(code) => format!("机器人故障：{code}"),
            Self::LeftAllowedMode if english => {
                "Robot left the allowed motion mode — the software no longer commands the arms; \
                 they may still move. Keep clear, call the engineer"
                    .into()
            }
            Self::LeftAllowedMode => "机器人离开了允许的运动模式——软件不再向手臂发命令，\
                                      但手臂可能还会动。请远离手臂，并叫工程人员"
                .into(),
            Self::Recoverable { keep_clear } if english => format!(
                "Feedback recovered — {}click E-Stop (press and let go) to re-confirm, \
                 then Stand / Reset",
                if *keep_clear {
                    "keep clear of the arms, "
                } else {
                    ""
                }
            ),
            Self::Recoverable { keep_clear } => format!(
                "反馈已恢复——请{}点击 E-Stop（按下再松开）重新确认，然后点 Stand / Reset",
                if *keep_clear { "远离手臂，" } else { "" }
            ),
            Self::TeleopStopped { reason } if english => format!(
                "Teleop stopped{} — recalibrate if the headset reconnected, \
                 then Stand / Reset and Enable Teleop again",
                reason
                    .as_ref()
                    .map(|reason| format!(" ({reason})"))
                    .unwrap_or_default()
            ),
            Self::TeleopStopped { reason } => format!(
                "遥操作已停止{}——头显重连过就先重新标定，再点 Stand / Reset 和 Enable Teleop",
                reason
                    .as_ref()
                    .map(|reason| format!("（{reason}）"))
                    .unwrap_or_default()
            ),
        }
    }
}

/// What the state is decided from.
pub struct Facts<'a> {
    /// The robot's gate sends the driver's report (`robot` in `robot.state`). No other robot
    /// ever gets a line.
    pub is_rnc1: bool,
    /// For how long the robot link is up; none while it is not.
    pub connected: Option<Duration>,
    /// The newest `robot.state` and the time since it arrived; none if none came since Connect.
    pub state: Option<(&'a RobotStateMsg, Duration)>,
    pub arm_may_be_held: bool,
    /// An E-Stop of Studio's ended without a confirmation, and none came since.
    pub stop_unconfirmed: bool,
    /// An E-Stop was confirmed after the newest `robot.state` arrived, which then cannot say yet.
    pub confirmed_since: bool,
    /// A confirming click on E-Stop is under way. Its first, plain stop is never confirmed by a
    /// robot in a fault: only its second one counts.
    pub confirming: bool,
    /// Studio believes that teleop is enabled.
    pub teleop_enabled: bool,
    /// Studio waits for the robot to grant an Enable.
    pub enable_pending: bool,
    /// Why the gate stopped forwarding under Studio's Enable, if it said so.
    pub lost_because: Option<&'a str>,
}

impl Facts<'_> {
    /// The newest `robot.state`, unless it is too old to say anything.
    fn fresh(&self) -> Option<&RobotStateMsg> {
        let (state, since) = self.state?;
        (since <= ROBOT_STATE_FRESH).then_some(state)
    }

    fn report(&self) -> Option<&RobotReport> {
        self.fresh()?.robot.as_ref()
    }
}

/// The most urgent state of the robot, if the tester must know any.
pub fn safety(facts: &Facts) -> Option<Safety> {
    if !facts.is_rnc1 {
        return None;
    }
    if driver_silent(facts) {
        return Some(Safety::DriverSilent);
    }
    let state = facts.fresh();
    let report = facts.report();
    let freeze_unconfirmed = !facts.confirmed_since
        && state.is_some_and(is_latched)
        && report.is_some_and(|report| report.freeze.as_deref() == Some("unconfirmed"));
    if (freeze_unconfirmed || facts.stop_unconfirmed) && !facts.confirming {
        return Some(Safety::StopUnconfirmed);
    }
    if let Some(ask) = recoverable(facts) {
        return Some(ask);
    }
    if let Some(fault) = report.and_then(|report| report.fault.as_deref()) {
        return Some(if fault.starts_with(LEFT_ALLOWED_MODE) {
            Safety::LeftAllowedMode
        } else {
            Safety::Fault(plain_text(fault).unwrap_or_else(|| "?".into()))
        });
    }
    teleop_stopped(facts).then(|| Safety::TeleopStopped {
        reason: facts.lost_because.and_then(plain_text),
    })
}

/// The gate holds a recovery prompt open and the driver answers: the operator is asked for a
/// confirming click, also while a more urgent state shows.
pub fn recoverable(facts: &Facts) -> Option<Safety> {
    if !facts.is_rnc1 || driver_silent(facts) {
        return None;
    }
    let report = facts.report()?;
    report.recover_prompt.as_ref()?;
    let left = |fault: &String| fault.starts_with(LEFT_ALLOWED_MODE);
    Some(Safety::Recoverable {
        keep_clear: report.fault.as_ref().is_some_and(left),
    })
}

/// The gate measured the driver's age when it sent the message; the time since it arrived adds up.
/// A gate that says nothing for two seconds knows nothing of the driver either.
pub fn driver_silent(facts: &Facts) -> bool {
    if !facts.is_rnc1 {
        return false;
    }
    let Some((state, since)) = facts.state else {
        return facts
            .connected
            .is_some_and(|connected| connected > ROBOT_STATE_FRESH);
    };
    let age = state.robot.as_ref().map(|report| report.status_age);
    let silent = since > ROBOT_STATE_FRESH
        || match age {
            Some(StatusAge::Ms(ms)) => {
                Duration::from_millis(ms).saturating_add(since) > DRIVER_SILENT
            }
            Some(StatusAge::Never) => true,
            Some(StatusAge::Unknown) | None => false,
        };
    // After the last hand-back the gate may be shut down while the page is still open.
    silent && (facts.connected.is_some() || facts.arm_may_be_held)
}

/// Studio believes that teleop is enabled, but the gate forwards nothing and no Enable is starting.
pub fn teleop_stopped(facts: &Facts) -> bool {
    facts.is_rnc1
        && facts.teleop_enabled
        && !facts.enable_pending
        && facts.fresh().is_some_and(|state| {
            state.mode.pending.is_none()
                && (state.gate_state != GateState::Teleop || state.mode.granted.is_none())
        })
}

fn is_latched(state: &RobotStateMsg) -> bool {
    state.gate_state == GateState::Estopped || state.robot_state.as_deref() == Some("ESTOPPED")
}

/// What Studio remembers of one robot, also while it is not connected to it.
#[derive(Debug, Default)]
pub struct RobotMemory {
    arm_held: bool,
    /// `arm_held` from before the Enable that the robot has not answered yet.
    before_enable: Option<bool>,
    /// The last hand-back seen to be done: the gate repeats it in every later message.
    handed_back: Option<String>,
    /// The result of an E-Stop is still to come.
    stop_awaited: bool,
    /// When an E-Stop ended without a confirmation.
    unconfirmed_since: Option<Instant>,
    /// When one last ended with it.
    confirmed_at: Option<Instant>,
}

impl RobotMemory {
    /// The driver may hold the arm. In doubt it does: only a completed hand-back says otherwise.
    pub fn arm_may_be_held(&self) -> bool {
        self.arm_held
    }

    pub fn stop_unconfirmed(&self) -> bool {
        self.unconfirmed_since.is_some()
    }

    /// An E-Stop was confirmed after `received`.
    pub fn confirmed_since(&self, received: Instant) -> bool {
        self.confirmed_at.is_some_and(|at| at >= received)
    }

    /// An Enable is on its way to the robot, which may accept it from now on.
    pub fn enable_sent(&mut self) {
        self.before_enable = Some(self.arm_held);
        self.arm_held = true;
    }

    /// Without this, or unless it certainly `refused`, the Enable may have been accepted.
    pub fn enable_answered(&mut self, refused: bool) {
        if let Some(before) = self.before_enable.take() {
            self.arm_held = before || !refused;
        }
    }

    /// An E-Stop is on its way. It overtakes an Enable, whose answer is then never read.
    pub fn stop_sent(&mut self) {
        self.enable_answered(false);
        self.stop_awaited = true;
    }

    /// The link to the robot is gone, and with it the answer to whatever was on its way.
    pub fn lost_touch(&mut self, now: Instant) {
        self.enable_answered(false);
        if self.stop_awaited {
            self.stop_ended(false, now);
        }
    }

    /// An E-Stop of Studio's ended, `confirmed` by the robot or not.
    pub fn stop_ended(&mut self, confirmed: bool, now: Instant) {
        self.stop_awaited = false;
        if confirmed {
            self.unconfirmed_since = None;
            self.confirmed_at = Some(now);
        } else {
            self.unconfirmed_since = Some(now);
        }
    }

    /// Learn from a `robot.state` that arrived at `received`.
    pub fn see(&mut self, state: &RobotStateMsg, received: Instant) {
        if let Some(done) = state
            .handback
            .as_ref()
            .filter(|handback| handback.status == "done")
        {
            let is_new = self.handed_back.as_ref() != Some(&done.id);
            if is_new {
                self.handed_back = Some(done.id.clone());
            }
            // Else it is from before an Enable.
            if is_new && self.before_enable.is_none() && state.mode == GateMode::default() {
                self.arm_held = false;
            }
        }
        self.arm_held |= state.arm_mode.is_some();
        if self
            .unconfirmed_since
            .is_some_and(|since| confirms_stop(state, received, since))
        {
            self.unconfirmed_since = None;
        }
    }
}

/// The driver itself, after `since`, reported that it stopped.
fn confirms_stop(state: &RobotStateMsg, received: Instant, since: Instant) -> bool {
    let Some(RobotReport {
        status_age: StatusAge::Ms(age),
        fault: None,
        freeze,
        ..
    }) = &state.robot
    else {
        return false;
    };
    let age = Duration::from_millis(*age);
    state.gate_state == GateState::Estopped
        && state.robot_state.as_deref() == Some("ESTOPPED")
        && freeze.as_deref() != Some("unconfirmed")
        && age <= DRIVER_SILENT
        && received.checked_sub(age).is_some_and(|at| at > since)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::robot_state::{GatePhase, HandbackReport};

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// A gate that forwards to a healthy robot, its driver's status 100 ms old.
    fn healthy() -> RobotStateMsg {
        RobotStateMsg {
            arm_mode: Some("arm_sdk".into()),
            mode: GateMode {
                pending: None,
                granted: Some("m-1".into()),
            },
            robot: Some(RobotReport {
                status_age: StatusAge::Ms(100),
                ..RobotReport::default()
            }),
            ..RobotStateMsg::new(GateState::Teleop, GatePhase::Follow, Some("RUNNING".into()))
        }
    }

    fn facts(state: &RobotStateMsg) -> Facts<'_> {
        Facts {
            is_rnc1: true,
            connected: Some(ms(60_000)),
            state: Some((state, ms(300))),
            arm_may_be_held: true,
            stop_unconfirmed: false,
            confirmed_since: false,
            confirming: false,
            teleop_enabled: true,
            enable_pending: false,
            lost_because: None,
        }
    }

    fn report(state: &mut RobotStateMsg) -> &mut RobotReport {
        state.robot.as_mut().unwrap()
    }

    /// The gate latched an E-stop; the driver stopped as `freeze` says.
    fn stopped(freeze: Option<&str>) -> RobotStateMsg {
        let mut state = healthy();
        state.gate_state = GateState::Estopped;
        state.phase = GatePhase::None;
        state.mode.granted = None;
        state.robot_state = Some("ESTOPPED".into());
        report(&mut state).freeze = freeze.map(Into::into);
        state
    }

    fn faulted(fault: &str, prompt: Option<&str>) -> RobotStateMsg {
        let mut state = healthy();
        state.gate_state = GateState::Leased;
        state.phase = GatePhase::None;
        state.mode.granted = None;
        state.robot_state = Some("FAULT".into());
        let robot = report(&mut state);
        robot.fault = Some(fault.into());
        robot.freeze = Some("unconfirmed".into());
        robot.recover_prompt = prompt.map(Into::into);
        state
    }

    #[test]
    fn a_healthy_robot_needs_no_line() {
        assert_eq!(safety(&facts(&healthy())), None);
        let mut leased = healthy();
        leased.gate_state = GateState::Leased;
        leased.mode.granted = None;
        let idle = Facts {
            teleop_enabled: false,
            ..facts(&leased)
        };
        assert_eq!(safety(&idle), None);
        // A stop the robot confirmed, also one with nothing to freeze.
        for freeze in [Some("confirmed"), None] {
            let state = stopped(freeze);
            let facts = Facts {
                teleop_enabled: false,
                ..facts(&state)
            };
            assert_eq!(safety(&facts), None);
        }
    }

    // Row 1.
    #[test]
    fn the_drivers_age_and_the_messages_age_add_up() {
        let mut state = healthy();
        let mut at = |age: u64, since: u64| {
            report(&mut state).status_age = StatusAge::Ms(age);
            safety(&Facts {
                state: Some((&state, ms(since))),
                ..facts(&state)
            })
        };
        assert_eq!(at(1000, 0), None);
        assert_eq!(at(1001, 0), Some(Safety::DriverSilent));
        assert_eq!(at(0, 1000), None);
        assert_eq!(at(0, 1001), Some(Safety::DriverSilent));
        // Neither is old by itself.
        assert_eq!(at(600, 400), None);
        assert_eq!(at(600, 401), Some(Safety::DriverSilent));
        assert_eq!(at(u64::MAX, 2000), Some(Safety::DriverSilent));
    }

    #[test]
    fn a_driver_that_never_reported_is_silent() {
        let mut state = healthy();
        report(&mut state).status_age = StatusAge::Never;
        assert_eq!(safety(&facts(&state)), Some(Safety::DriverSilent));
        // Nothing is known of its age: only the gate's own silence counts.
        report(&mut state).status_age = StatusAge::Unknown;
        assert_eq!(safety(&facts(&state)), None);
    }

    #[test]
    fn a_robot_state_that_stops_coming_reads_as_a_silent_driver() {
        let mut state = healthy();
        report(&mut state).status_age = StatusAge::Unknown;
        let since = |since: u64| {
            safety(&Facts {
                state: Some((&state, ms(since))),
                ..facts(&state)
            })
        };
        assert_eq!(since(2000), None);
        assert_eq!(since(2001), Some(Safety::DriverSilent));
        // One that never came, counted from the connection.
        let never = |connected: Option<u64>, is_rnc1: bool, held: bool| {
            safety(&Facts {
                is_rnc1,
                connected: connected.map(ms),
                state: None,
                arm_may_be_held: held,
                teleop_enabled: false,
                ..facts(&healthy())
            })
        };
        assert_eq!(never(Some(2000), true, false), None);
        assert_eq!(never(Some(2001), true, false), Some(Safety::DriverSilent));
        assert_eq!(never(Some(60_000), false, false), None);
        assert_eq!(never(None, true, false), None);
    }

    /// The end of a session: the dataflow is stopped while the page is still open.
    #[test]
    fn without_a_connection_silence_matters_only_while_the_arm_may_be_held() {
        let state = healthy();
        let gone = |held: bool| {
            safety(&Facts {
                connected: None,
                state: Some((&state, ms(5000))),
                arm_may_be_held: held,
                teleop_enabled: false,
                ..facts(&state)
            })
        };
        assert_eq!(gone(false), None);
        assert_eq!(gone(true), Some(Safety::DriverSilent));
    }

    // Row 2.
    #[test]
    fn a_latched_stop_without_a_confirmed_freeze_is_not_confirmed() {
        let mut state = stopped(Some("unconfirmed"));
        assert_eq!(safety(&facts(&state)), Some(Safety::StopUnconfirmed));
        // The driver latched it, and the gate does not say so yet.
        state.gate_state = GateState::Leased;
        assert_eq!(safety(&facts(&state)), Some(Safety::StopUnconfirmed));
        // Unconfirmed without a stop: a fault, or nothing.
        state.robot_state = Some("HOLDING".into());
        let idle = Facts {
            teleop_enabled: false,
            ..facts(&state)
        };
        assert_eq!(safety(&idle), None);
        // The message is from before the confirmation of a later stop.
        let state = stopped(Some("unconfirmed"));
        let outdated = Facts {
            confirmed_since: true,
            ..facts(&state)
        };
        assert_ne!(safety(&outdated), Some(Safety::StopUnconfirmed));
    }

    #[test]
    fn an_estop_that_ended_unconfirmed_counts_whatever_the_gate_shows() {
        for state in [healthy(), stopped(Some("confirmed")), faulted("x", None)] {
            let facts = Facts {
                stop_unconfirmed: true,
                ..facts(&state)
            };
            assert_eq!(safety(&facts), Some(Safety::StopUnconfirmed));
        }
    }

    #[test]
    fn a_confirming_click_under_way_raises_no_unconfirmed_stop() {
        // Between its press and its release the gate is latched, and the fault unconfirmed.
        let mut state = faulted("telemetry_lost", Some("p-1"));
        state.gate_state = GateState::Estopped;
        let mut facts = Facts {
            confirming: true,
            stop_unconfirmed: true,
            teleop_enabled: false,
            ..facts(&state)
        };
        assert_eq!(
            safety(&facts),
            Some(Safety::Recoverable { keep_clear: false })
        );
        facts.confirming = false;
        assert_eq!(safety(&facts), Some(Safety::StopUnconfirmed));
        // It hides nothing else.
        report(&mut state).status_age = StatusAge::Ms(5000);
        let facts = Facts {
            confirming: true,
            ..self::facts(&state)
        };
        assert_eq!(safety(&facts), Some(Safety::DriverSilent));
    }

    // Rows 3, 3b and 4.
    #[test]
    fn a_fault_shows_its_code_until_a_prompt_is_open() {
        let of = |fault: &str, prompt: Option<&str>| {
            let state = faulted(fault, prompt);
            safety(&Facts {
                teleop_enabled: false,
                ..facts(&state)
            })
        };
        assert_eq!(
            of("telemetry_lost", None),
            Some(Safety::Fault("telemetry_lost".into()))
        );
        assert_eq!(
            of("telemetry_lost", Some("p-1")),
            Some(Safety::Recoverable { keep_clear: false })
        );
        for code in ["fsm_left_allowlist:801", "fsm_left_allowlist"] {
            assert_eq!(of(code, None), Some(Safety::LeftAllowedMode));
            assert_eq!(
                of(code, Some("p-1")),
                Some(Safety::Recoverable { keep_clear: true })
            );
        }
        assert_eq!(
            of("fsm_not_allowed", None),
            Some(Safety::Fault("fsm_not_allowed".into()))
        );
    }

    // Row 5.
    #[test]
    fn teleop_that_the_gate_stopped_forwarding_is_not_enabled() {
        let mut lost = healthy();
        lost.gate_state = GateState::Leased;
        lost.phase = GatePhase::None;
        lost.mode.granted = None;
        assert_eq!(
            safety(&facts(&lost)),
            Some(Safety::TeleopStopped { reason: None })
        );
        let because = Facts {
            lost_because: Some("stream_lost"),
            ..facts(&lost)
        };
        assert_eq!(
            safety(&because),
            Some(Safety::TeleopStopped {
                reason: Some("stream_lost".into())
            })
        );
        // Either is enough.
        let mut ungranted = healthy();
        ungranted.mode.granted = None;
        assert!(teleop_stopped(&facts(&ungranted)));
        let mut idle = healthy();
        idle.gate_state = GateState::Idle;
        assert!(teleop_stopped(&facts(&idle)));
        // An Enable that is still starting, at the gate or in Studio, or granted and not following
        // yet; and a Studio that does not believe teleop is on.
        let mut starting = lost.clone();
        starting.mode.pending = Some("m-2".into());
        assert_eq!(safety(&facts(&starting)), None);
        let mut phase = healthy();
        phase.phase = GatePhase::None;
        assert_eq!(safety(&facts(&phase)), None);
        for facts in [
            Facts {
                enable_pending: true,
                ..facts(&lost)
            },
            Facts {
                teleop_enabled: false,
                ..facts(&lost)
            },
            // Too old to say anything of teleop.
            Facts {
                state: Some((&lost, ms(2001))),
                ..facts(&lost)
            },
        ] {
            assert!(!teleop_stopped(&facts));
        }
    }

    /// Everything at once, then the most urgent one taken away each time.
    #[test]
    fn the_most_urgent_state_is_shown() {
        let mut state = faulted("fsm_left_allowlist:801", Some("p-1"));
        state.gate_state = GateState::Estopped;
        report(&mut state).status_age = StatusAge::Ms(5000);
        let of = |state: &RobotStateMsg| {
            safety(&Facts {
                lost_because: Some("stream_lost"),
                ..facts(state)
            })
        };
        assert_eq!(of(&state), Some(Safety::DriverSilent));
        report(&mut state).status_age = StatusAge::Ms(0);
        assert_eq!(of(&state), Some(Safety::StopUnconfirmed));
        report(&mut state).freeze = Some("confirmed".into());
        assert_eq!(of(&state), Some(Safety::Recoverable { keep_clear: true }));
        report(&mut state).recover_prompt = None;
        assert_eq!(of(&state), Some(Safety::LeftAllowedMode));
        report(&mut state).fault = Some("write_failed".into());
        assert_eq!(of(&state), Some(Safety::Fault("write_failed".into())));
        report(&mut state).fault = None;
        assert_eq!(
            of(&state),
            Some(Safety::TeleopStopped {
                reason: Some("stream_lost".into())
            })
        );
        state.gate_state = GateState::Teleop;
        state.mode.granted = Some("m-1".into());
        assert_eq!(of(&state), None);
    }

    #[test]
    fn a_robot_without_the_drivers_report_never_gets_a_line() {
        let mut state = stopped(Some("unconfirmed"));
        state.robot = None;
        for since in [0, 60_000] {
            let facts = Facts {
                is_rnc1: false,
                state: Some((&state, ms(since))),
                stop_unconfirmed: true,
                lost_because: Some("x"),
                ..facts(&state)
            };
            assert_eq!(safety(&facts), None);
            assert!(!teleop_stopped(&facts));
        }
    }

    // Rule 6, and the exact texts.
    #[test]
    fn every_state_reads_in_both_languages() {
        let cases = [
            (
                Safety::DriverSilent,
                true,
                "Robot driver not responding — use the robot's remote",
                "机器人驱动没有响应——请用机器人遥控器",
            ),
            (
                Safety::DriverSilent,
                false,
                "Robot driver not responding — call the engineer",
                "机器人驱动没有响应——请叫工程人员",
            ),
            (
                Safety::StopUnconfirmed,
                true,
                "Stop NOT confirmed — use the robot's remote",
                "停止未确认——请用机器人遥控器",
            ),
            (
                Safety::StopUnconfirmed,
                false,
                "Stop NOT confirmed — call the engineer",
                "停止未确认——请叫工程人员",
            ),
            (
                Safety::Fault("telemetry_lost".into()),
                true,
                "Robot fault: telemetry_lost",
                "机器人故障：telemetry_lost",
            ),
            (
                Safety::LeftAllowedMode,
                true,
                "Robot left the allowed motion mode — the software no longer commands the arms; \
                 they may still move. Keep clear, call the engineer",
                "机器人离开了允许的运动模式——软件不再向手臂发命令，但手臂可能还会动。\
                 请远离手臂，并叫工程人员",
            ),
            (
                Safety::Recoverable { keep_clear: false },
                true,
                "Feedback recovered — click E-Stop (press and let go) to re-confirm, \
                 then Stand / Reset",
                "反馈已恢复——请点击 E-Stop（按下再松开）重新确认，然后点 Stand / Reset",
            ),
            (
                Safety::Recoverable { keep_clear: true },
                true,
                "Feedback recovered — keep clear of the arms, click E-Stop (press and let go) to \
                 re-confirm, then Stand / Reset",
                "反馈已恢复——请远离手臂，点击 E-Stop（按下再松开）重新确认，然后点 Stand / Reset",
            ),
            (
                Safety::TeleopStopped { reason: None },
                true,
                "Teleop stopped — recalibrate if the headset reconnected, \
                 then Stand / Reset and Enable Teleop again",
                "遥操作已停止——头显重连过就先重新标定，再点 Stand / Reset 和 Enable Teleop",
            ),
            (
                Safety::TeleopStopped {
                    reason: Some("stream_lost".into()),
                },
                true,
                "Teleop stopped (stream_lost) — recalibrate if the headset reconnected, \
                 then Stand / Reset and Enable Teleop again",
                "遥操作已停止（stream_lost）——头显重连过就先重新标定，再点 Stand / Reset 和 Enable Teleop",
            ),
        ];
        for (state, held, english, chinese) in cases {
            assert_eq!(state.text(Language::English, held), english);
            assert_eq!(state.text(Language::Chinese, held), chinese);
            let alarms = matches!(state, Safety::DriverSilent | Safety::StopUnconfirmed);
            assert_eq!(state.is_alarm(), alarms, "{english}");
        }
    }

    #[test]
    fn what_the_robot_wrote_is_shown_as_plain_text() {
        let mut state = faulted("telemetry\n\u{1b}lost\u{202e}", None);
        let fault = safety(&Facts {
            teleop_enabled: false,
            ..facts(&state)
        });
        assert_eq!(fault, Some(Safety::Fault("telemetry lost".into())));
        // Nothing readable is still a fault.
        report(&mut state).fault = Some("\u{7}".into());
        let fault = safety(&Facts {
            teleop_enabled: false,
            ..facts(&state)
        });
        assert_eq!(fault, Some(Safety::Fault("?".into())));
        let lost = RobotStateMsg {
            mode: GateMode::default(),
            ..healthy()
        };
        let stopped = safety(&Facts {
            lost_because: Some("a\tb"),
            ..facts(&lost)
        });
        assert_eq!(
            stopped,
            Some(Safety::TeleopStopped {
                reason: Some("a b".into())
            })
        );
    }

    // ---- what Studio remembers of a robot ----

    fn handed_back(id: &str, arm_mode: Option<&str>) -> RobotStateMsg {
        RobotStateMsg {
            arm_mode: arm_mode.map(Into::into),
            handback: Some(HandbackReport {
                id: id.into(),
                status: "done".into(),
                reason: None,
            }),
            mode: GateMode::default(),
            ..healthy()
        }
    }

    #[test]
    fn the_arm_may_be_held_from_a_possibly_accepted_enable_to_a_completed_handback() {
        let now = Instant::now();
        let mut memory = RobotMemory::default();
        assert!(!memory.arm_may_be_held());
        // The robot said no: nothing changed.
        memory.enable_sent();
        assert!(memory.arm_may_be_held(), "it may be accepted any moment");
        memory.enable_answered(true);
        assert!(!memory.arm_may_be_held());
        // Accepted, or no answer.
        memory.enable_sent();
        memory.enable_answered(false);
        assert!(memory.arm_may_be_held());
        // Later ones that are refused do not let go of the arm.
        memory.enable_sent();
        memory.enable_answered(true);
        assert!(memory.arm_may_be_held());
        memory.see(&handed_back("h-1", None), now);
        assert!(!memory.arm_may_be_held());
        // The gate repeats the same hand-back in every later message.
        memory.enable_sent();
        memory.enable_answered(false);
        memory.see(&handed_back("h-1", None), now);
        assert!(memory.arm_may_be_held());
        memory.see(&handed_back("h-2", None), now);
        assert!(!memory.arm_may_be_held());
        // No answer to an Enable ever comes when an E-Stop overtakes it.
        memory.enable_sent();
        memory.see(&handed_back("h-2", None), now);
        assert!(memory.arm_may_be_held());
    }

    #[test]
    fn only_a_completed_handback_lets_go_of_the_arm() {
        let now = Instant::now();
        // Studio was restarted: the robot itself says that it holds the arm.
        let mut memory = RobotMemory::default();
        memory.see(&healthy(), now);
        assert!(memory.arm_may_be_held());
        // It says so no more, e.g. after a restart of the driver: not a hand-back.
        let mut without = healthy();
        without.arm_mode = None;
        memory.see(&without, now);
        assert!(memory.arm_may_be_held());
        for status in ["pending", "failed", "interrupted"] {
            let mut state = handed_back("h-1", None);
            state.handback.as_mut().unwrap().status = status.into();
            memory.see(&state, now);
            assert!(memory.arm_may_be_held(), "{status}");
        }
        // That one becomes done.
        memory.see(&handed_back("h-1", None), now);
        assert!(!memory.arm_may_be_held());
        // One from before the arm was taken again, seen only now.
        let mut memory = RobotMemory::default();
        memory.see(&handed_back("h-0", Some("arm_sdk")), now);
        assert!(memory.arm_may_be_held());
        memory.see(&handed_back("h-0", None), now);
        assert!(memory.arm_may_be_held());
        // An Enable is on its way.
        let mut memory = RobotMemory::default();
        memory.enable_sent();
        memory.see(&handed_back("h-3", None), now);
        assert!(memory.arm_may_be_held());
    }

    /// The robot link went away: no answer to what was on its way is ever read.
    #[test]
    fn what_was_on_its_way_when_the_link_went_counts_as_done_and_unconfirmed() {
        let now = Instant::now();
        let mut memory = RobotMemory::default();
        memory.lost_touch(now);
        assert!(!memory.arm_may_be_held());
        assert!(!memory.stop_unconfirmed());
        memory.enable_sent();
        memory.stop_sent();
        memory.lost_touch(now);
        assert!(memory.arm_may_be_held());
        assert!(memory.stop_unconfirmed());
        // Nothing of it is left over.
        memory.see(&handed_back("h-1", None), now);
        assert!(!memory.arm_may_be_held());
        memory.stop_ended(true, now);
        memory.lost_touch(now);
        assert!(!memory.stop_unconfirmed());
        // A stop that overtakes an Enable: that one's answer is not read either.
        memory.enable_sent();
        memory.stop_sent();
        memory.see(&handed_back("h-2", None), now);
        assert!(!memory.arm_may_be_held());
    }

    #[test]
    fn an_unconfirmed_stop_ends_only_with_a_confirmation_from_after_it() {
        let t0 = Instant::now();
        let at = |after: u64| t0 + ms(after);
        let unconfirmed = || {
            let mut memory = RobotMemory::default();
            memory.stop_ended(false, t0);
            assert!(memory.stop_unconfirmed());
            memory
        };
        // Another stop that is confirmed.
        let mut memory = unconfirmed();
        memory.stop_ended(true, at(10));
        assert!(!memory.stop_unconfirmed());
        // The robot's own report, measured after the stop ended (it is 100 ms old here).
        for freeze in [Some("confirmed"), None] {
            let mut memory = unconfirmed();
            memory.see(&stopped(freeze), at(100));
            assert!(memory.stop_unconfirmed(), "from before");
            memory.see(&stopped(freeze), at(101));
            assert!(!memory.stop_unconfirmed());
        }
        let confirmed = stopped(Some("confirmed"));
        let broken = [
            stopped(Some("unconfirmed")),
            faulted("telemetry_lost", None),
            healthy(),
            RobotStateMsg {
                gate_state: GateState::Leased,
                ..confirmed.clone()
            },
            RobotStateMsg {
                robot_state: Some("HOLDING".into()),
                ..confirmed.clone()
            },
            RobotStateMsg {
                robot: None,
                ..confirmed.clone()
            },
        ];
        let aged = [StatusAge::Ms(1001), StatusAge::Never, StatusAge::Unknown].map(|age| {
            let mut state = confirmed.clone();
            report(&mut state).status_age = age;
            state
        });
        for state in broken.iter().chain(&aged) {
            let mut memory = unconfirmed();
            memory.see(state, at(5000));
            assert!(memory.stop_unconfirmed(), "{state:?}");
        }
    }
}
