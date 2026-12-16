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

/// What Studio knows about who carries the arm. The remote is the right answer only while the
/// driver holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Arm {
    /// No evidence, e.g. after a restart of Studio with a driver that is silent from the start.
    /// Someone who looks at the robot can tell.
    #[default]
    Unknown,
    /// An Enable was or may have been accepted, or the driver said so.
    Held,
    /// Only on evidence: a fresh report of the driver, or a completed hand-back.
    NotHeld,
}

/// The state of the robot that a tester must act on, the most urgent first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Safety {
    /// The robot's driver does not report: nothing Studio sends may reach the arm.
    DriverSilent,
    /// The robot was told to stop and has not confirmed it.
    StopUnconfirmed {
        /// It is out of the allowed motion mode: the usual emergency, where the spotter damped it
        /// with the remote before someone clicked E-Stop.
        left_allowed_mode: bool,
    },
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
    /// The robot says itself that it stopped. Nothing else means that, no text least of all.
    StopConfirmed {
        /// Its driver had nothing to freeze, and Studio knows that it does not hold the arm.
        nothing_held: bool,
    },
}

/// How a text looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Like an active E-stop.
    Alarm,
    Warning,
    /// Like the page's ordinary details.
    Detail,
}

impl Safety {
    pub fn tone(&self) -> Tone {
        match self {
            Self::DriverSilent | Self::StopUnconfirmed { .. } => Tone::Alarm,
            Self::StopConfirmed { .. } => Tone::Detail,
            _ => Tone::Warning,
        }
    }

    pub fn text(&self, language: Language, arm: Arm) -> String {
        let english = language == Language::English;
        let act = match (english, arm) {
            (true, Arm::Held) => "use the robot's remote",
            (true, Arm::NotHeld) => "call the engineer",
            (true, Arm::Unknown) => {
                "if the arms are held up, use the robot's remote; if not, call the engineer"
            }
            (false, Arm::Held) => "请用机器人遥控器",
            (false, Arm::NotHeld) => "请叫工程人员",
            (false, Arm::Unknown) => "手臂还被托着就用机器人遥控器，否则请叫工程人员",
        };
        match self {
            Self::DriverSilent if english => format!("Robot driver not responding — {act}"),
            Self::DriverSilent => format!("机器人驱动没有响应——{act}"),
            Self::StopUnconfirmed {
                left_allowed_mode: true,
            } if english => "Stop NOT confirmed — the software no longer commands the arms; \
                 they may still move. Keep clear; if the robot moves, use its remote, \
                 and call the engineer"
                .into(),
            Self::StopUnconfirmed {
                left_allowed_mode: true,
            } => "停止未确认——软件不再向手臂发命令，但手臂可能还会动。请远离手臂；\
                  机器人还在动就用遥控器，并叫工程人员"
                .into(),
            Self::StopUnconfirmed { .. } if english => format!("Stop NOT confirmed — {act}"),
            Self::StopUnconfirmed { .. } => format!("停止未确认——{act}"),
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
            Self::StopConfirmed {
                nothing_held: false,
            } if english => "Stop confirmed by the robot".into(),
            Self::StopConfirmed {
                nothing_held: false,
            } => "机器人已确认停止".into(),
            Self::StopConfirmed { nothing_held: true } if english => {
                "Stop confirmed by the robot — it isn't holding the arms".into()
            }
            Self::StopConfirmed { nothing_held: true } => {
                "机器人已确认停止（手臂没有被托着）".into()
            }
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
    /// What the last message before that said of the driver's age, and the time since it arrived.
    pub heard_before: Option<(StatusAge, Duration)>,
    /// That message said that the robot had left the allowed motion mode.
    pub left_mode_before: bool,
    pub arm: Arm,
    /// An E-Stop of Studio's ended without a confirmation, and none came since.
    pub stop_unconfirmed: bool,
    /// An E-Stop was confirmed after the newest `robot.state` arrived, which then cannot say yet.
    pub confirmed_since: bool,
    /// An E-Stop was sent or a Stand / Reset got through after the driver's report in the newest
    /// `robot.state`: it may still say that the robot stopped, but not that it stopped this time.
    pub stop_changed: bool,
    /// A confirming click on E-Stop is under way. Its first, plain stop is never confirmed by a
    /// robot in a fault: only its second one counts.
    pub confirming: bool,
    /// Studio believes that teleop is enabled.
    pub teleop_enabled: bool,
    /// Studio waits for the robot to grant an Enable.
    pub enable_pending: bool,
    /// Studio waits for the answer to its own Stand / Reset or Release Control, which end teleop.
    pub ending_teleop: bool,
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
    let stopped = facts
        .state
        .filter(|_| !facts.stop_changed)
        .and_then(|(state, since)| reported_stop(state, since));
    let proves = stopped.map(|stopped| stopped.proves(facts.arm));
    let is_unconfirmed = freeze_unconfirmed || facts.stop_unconfirmed || proves == Some(false);
    let left_allowed_mode = match facts.state {
        Some(_) => report.is_some_and(left_allowed_mode),
        // Keep clear, also just after Studio dropped the message that said so.
        None => {
            facts.left_mode_before && facts.heard_before.is_some_and(|(age, at)| !is_old(age, at))
        }
    };
    if is_unconfirmed && !facts.confirming {
        return Some(Safety::StopUnconfirmed { left_allowed_mode });
    }
    if let Some(ask) = recoverable(facts) {
        return Some(ask);
    }
    if left_allowed_mode {
        return Some(Safety::LeftAllowedMode);
    }
    if let Some(fault) = report.and_then(|report| report.fault.as_deref()) {
        let code = plain_text(fault).unwrap_or_else(|| "?".into());
        return Some(Safety::Fault(code));
    }
    if teleop_stopped(facts) {
        return Some(Safety::TeleopStopped {
            reason: facts.lost_because.and_then(plain_text),
        });
    }
    stopped
        .filter(|_| !is_unconfirmed)
        .map(|stopped| Safety::StopConfirmed {
            nothing_held: stopped == ReportedStop::NothingFrozen,
        })
}

/// The robot itself says that it stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReportedStop {
    /// Its driver froze the arm, and the robot took that.
    Frozen,
    /// Its driver commanded nothing, so there was nothing to freeze.
    NothingFrozen,
}

impl ReportedStop {
    /// A driver that has nothing to freeze although the `arm` was held is most likely a new one,
    /// and the robot may still follow the last message of the one before.
    fn proves(self, arm: Arm) -> bool {
        self == Self::Frozen || arm == Arm::NotHeld
    }
}

/// What a message that arrived `since` then says of a stop. A fault or an open prompt is another
/// row's. Whatever is missing or not certain, the tester must not count on a stop.
fn reported_stop(state: &RobotStateMsg, since: Duration) -> Option<ReportedStop> {
    let report = state.robot.as_ref()?;
    let is_fresh = report.status_age != StatusAge::Unknown && !is_old(report.status_age, since);
    let says_so = is_fresh
        && state.gate_state == GateState::Estopped
        && state.robot_state.as_deref() == Some("ESTOPPED")
        && report.fault.is_none()
        && report.recover_prompt.is_none();
    match report.freeze.as_deref() {
        Some("confirmed") if says_so => Some(ReportedStop::Frozen),
        None if says_so => Some(ReportedStop::NothingFrozen),
        _ => None,
    }
}

/// The driver's report in this message, which arrived at `received`, is from after `event`, if there
/// was one. A new message is not enough: the gate repeats the last report of a dead driver.
fn is_reported_after(state: &RobotStateMsg, received: Instant, event: Option<Instant>) -> bool {
    let Some(event) = event else {
        return true;
    };
    let Some(StatusAge::Ms(age)) = state.robot.as_ref().map(|report| report.status_age) else {
        return false;
    };
    let reported = received.checked_sub(Duration::from_millis(age));
    reported.is_some_and(|reported| reported > event)
}

/// The gate holds a recovery prompt open and the driver answers: the operator is asked for a
/// confirming click, also while a more urgent state shows.
pub fn recoverable(facts: &Facts) -> Option<Safety> {
    if !facts.is_rnc1 || driver_silent(facts) {
        return None;
    }
    let report = facts.report()?;
    report.recover_prompt.as_ref()?;
    Some(Safety::Recoverable {
        keep_clear: left_allowed_mode(report),
    })
}

fn left_allowed_mode(report: &RobotReport) -> bool {
    let fault = report.fault.as_deref();
    fault.is_some_and(|fault| fault.starts_with(LEFT_ALLOWED_MODE))
}

/// The gate measured the driver's age when it sent the message; the time since it arrived adds up.
/// A gate that says nothing for two seconds knows nothing of the driver either. Nothing that
/// Studio does itself ends that, only a message.
pub fn driver_silent(facts: &Facts) -> bool {
    if !facts.is_rnc1 {
        return false;
    }
    let (heard, waited) = match facts.state {
        Some((state, since)) => (
            state
                .robot
                .as_ref()
                .map(|report| (report.status_age, since)),
            facts.connected.is_some(),
        ),
        // A new connection gets its first message in a moment.
        None => (
            facts.heard_before,
            facts
                .connected
                .is_some_and(|connected| connected > ROBOT_STATE_FRESH),
        ),
    };
    let Some((age, since)) = heard else {
        let matters = facts.arm == Arm::Held || facts.stop_unconfirmed;
        return waited || (facts.connected.is_none() && matters);
    };
    // After the last hand-back the gate may be shut down while the page is still open: the messages
    // of a healthy robot stop, and that is no silence. While they come, they say how the driver is.
    let was_healthy = !is_old(age, Duration::ZERO);
    let shut_down = (was_healthy || since > ROBOT_STATE_FRESH)
        && !waited
        && facts.arm == Arm::NotHeld
        && !facts.stop_unconfirmed;
    is_old(age, since) && !shut_down
}

/// `since` the message arrived, the driver's report, of this `age` then, is too old to say what
/// the driver does now.
fn is_old(age: StatusAge, since: Duration) -> bool {
    since > ROBOT_STATE_FRESH
        || match age {
            StatusAge::Ms(ms) => Duration::from_millis(ms).saturating_add(since) > DRIVER_SILENT,
            StatusAge::Never => true,
            StatusAge::Unknown => false,
        }
}

/// Studio believes that teleop is enabled and does not end it, but the gate forwards nothing and no
/// Enable is starting.
pub fn teleop_stopped(facts: &Facts) -> bool {
    facts.is_rnc1
        && facts.teleop_enabled
        && !facts.enable_pending
        && !facts.ending_teleop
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
    /// Without regard to an Enable that the robot has not answered yet.
    arm: Arm,
    enable_awaited: bool,
    /// What `arm` is if the driver never took it for the last Enable; none once that is settled.
    arm_without_enable: Option<Arm>,
    /// Its gate sends the driver's report; none until it or its advert said so.
    sends_report: Option<bool>,
    /// The driver's age in the last message with a report, and when that arrived.
    heard: Option<(StatusAge, Instant)>,
    /// The last message said that the robot had left the allowed motion mode.
    left_mode: bool,
    seen: Seen,
    /// The last hand-back seen to be done: the gate repeats it in every later message.
    handed_back: Option<String>,
    /// The result of an E-Stop is still to come.
    stop_awaited: bool,
    /// What the last message said of a stop, unless a Stand / Reset got through since.
    reported_stop: Option<ReportedStop>,
    /// When an E-Stop ended without a confirmation.
    unconfirmed_since: Option<Instant>,
    /// When one last ended with it.
    confirmed_at: Option<Instant>,
    /// When the last E-Stop was sent or Stand / Reset got through.
    stop_changed_at: Option<Instant>,
}

/// Whether Studio had a message of the robot before the one that shows a new hand-back as done:
/// else that hand-back may be older than what Studio knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Seen {
    /// None, or none since an Enable of this connection.
    #[default]
    Never,
    /// Only before Connect. Another program may have moved the arm since.
    BeforeConnect,
    SinceConnect,
}

/// The driver gives these reasons, and only the driver does, before it touches the arm: the robot
/// is not in an allowed motion mode. All others can come after it has accepted the Enable.
fn is_refused_before_the_arm(reason: &str) -> bool {
    let is_mode = |id: &str| id.parse::<i64>().is_ok();
    matches!(reason, "fsm_allowlist_empty" | "fsm_unavailable")
        || reason.strip_prefix("fsm_not_allowed:").is_some_and(is_mode)
}

impl RobotMemory {
    pub fn sends_report(&self) -> Option<bool> {
        self.sends_report
    }

    pub fn left_mode(&self) -> bool {
        self.left_mode
    }

    pub fn heard(&self) -> Option<(StatusAge, Instant)> {
        self.heard
    }

    /// The robot's advert has what only a gate with the driver's report has. Its messages know
    /// better.
    pub fn advertises_report(&mut self) {
        self.sends_report.get_or_insert(true);
    }

    /// The robot may accept an Enable from the moment it is sent.
    pub fn arm(&self) -> Arm {
        if self.enable_awaited {
            Arm::Held
        } else {
            self.arm
        }
    }

    pub fn stop_unconfirmed(&self) -> bool {
        self.unconfirmed_since.is_some()
    }

    /// An E-Stop was confirmed after `received`.
    pub fn confirmed_since(&self, received: Instant) -> bool {
        self.confirmed_at.is_some_and(|at| at >= received)
    }

    pub fn enable_sent(&mut self) {
        self.arm_without_enable = Some(self.arm());
        self.enable_awaited = true;
        if self.seen == Seen::BeforeConnect {
            self.seen = Seen::Never;
        }
    }

    /// Without this, or unless it certainly `refused`, the Enable may have been accepted.
    pub fn enable_answered(&mut self, refused: bool) {
        if std::mem::take(&mut self.enable_awaited) && !refused {
            self.arm = Arm::Held;
        }
    }

    /// The Enable that Studio waits for was refused after the gateway had accepted it.
    pub fn enable_refused(&mut self, reason: &str) {
        let without = self.arm_without_enable.take();
        if let Some(arm) = without.filter(|_| is_refused_before_the_arm(reason)) {
            self.arm = arm;
        }
    }

    /// Nobody will know whether the robot accepted the last Enable.
    fn enable_overtaken(&mut self) {
        self.enable_answered(false);
        self.arm_without_enable = None;
    }

    /// An E-Stop is on its way. It overtakes an Enable, whose answer is then never read.
    pub fn stop_sent(&mut self, now: Instant) {
        self.stop_changed_at = Some(now);
        self.enable_overtaken();
        self.stop_awaited = true;
        // The alarm that the last message raised stays until something ends it.
        if self.stop_is_proven() == Some(false) {
            self.keep_alarm(now);
        }
    }

    /// Whether the stop that the robot reports proves that it stopped; none if it reports none.
    fn stop_is_proven(&self) -> Option<bool> {
        let stopped = self.reported_stop?;
        Some(stopped.proves(self.arm()))
    }

    /// Stand / Reset got through.
    pub fn was_reset(&mut self, now: Instant) {
        self.stop_changed_at = Some(now);
        self.reported_stop = None;
        self.stop_ended(true, now);
    }

    /// An E-Stop was sent or a Stand / Reset got through, and the driver's report in this message,
    /// which arrived at `received`, is not from after it.
    pub fn stop_changed(&self, state: &RobotStateMsg, received: Instant) -> bool {
        !is_reported_after(state, received, self.stop_changed_at)
    }

    /// The page shows an unconfirmed stop, and drops the message that may have raised it.
    pub fn keep_alarm(&mut self, now: Instant) {
        self.unconfirmed_since.get_or_insert(now);
    }

    /// Another connection follows this robot from now on.
    pub fn connects(&mut self) {
        if self.seen == Seen::SinceConnect {
            self.seen = Seen::BeforeConnect;
        }
    }

    /// The link to the robot is gone, and with it the answer to whatever was on its way.
    pub fn lost_touch(&mut self, now: Instant) {
        self.enable_overtaken();
        if self.stop_awaited {
            self.stop_ended(false, now);
        }
    }

    /// An E-Stop of Studio's ended, `confirmed` by the robot or not. The gate takes the report of
    /// any driver that stopped for a confirmation.
    pub fn stop_ended(&mut self, confirmed: bool, now: Instant) {
        self.stop_awaited = false;
        if !confirmed {
            self.unconfirmed_since = Some(now);
        } else if self.stop_is_proven() != Some(false) {
            self.unconfirmed_since = None;
            self.confirmed_at = Some(now);
        }
    }

    /// Learn from a `robot.state` that arrived at `received`.
    pub fn see(&mut self, state: &RobotStateMsg, received: Instant) {
        // The gate neither starts an Enable nor forwards under one.
        let no_enable = state.mode == GateMode::default();
        let report = state.robot.as_ref();
        self.sends_report = Some(report.is_some());
        self.heard = report.map(|report| (report.status_age, received));
        self.left_mode = report.is_some_and(left_allowed_mode);
        let is_fresh = report.is_some_and(|report| !is_old(report.status_age, Duration::ZERO));
        let saw_it = match std::mem::replace(&mut self.seen, Seen::SinceConnect) {
            Seen::SinceConnect => true,
            Seen::BeforeConnect => is_fresh,
            Seen::Never => false,
        };
        if let Some(done) = state
            .handback
            .as_ref()
            .filter(|handback| handback.status == "done")
        {
            let is_new = self.handed_back.as_ref() != Some(&done.id);
            if is_new {
                self.handed_back = Some(done.id.clone());
            }
            // Else it may be from before an Enable.
            if is_new && saw_it && no_enable {
                self.arm = Arm::NotHeld;
                self.arm_without_enable = self.arm_without_enable.map(|_| Arm::NotHeld);
            }
        }
        if state.arm_mode.is_some() {
            self.arm = Arm::Held;
            self.arm_without_enable = None;
        } else if self.arm == Arm::Unknown && no_enable && is_fresh {
            // Once it is held only a hand-back counts: this may be from before the Enable.
            self.arm = Arm::NotHeld;
        }
        self.reported_stop = reported_stop(state, Duration::ZERO);
        let is_news = is_reported_after(state, received, self.unconfirmed_since);
        if self.stop_is_proven() == Some(true) && is_news {
            self.unconfirmed_since = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::robot_state::{GatePhase, HandbackReport};

    const UNCONFIRMED: Safety = Safety::StopUnconfirmed {
        left_allowed_mode: false,
    };
    const CONFIRMED: Safety = Safety::StopConfirmed {
        nothing_held: false,
    };
    const CONFIRMED_FREE: Safety = Safety::StopConfirmed { nothing_held: true };
    const UNCONFIRMED_OUT_OF_MODE: Safety = Safety::StopUnconfirmed {
        left_allowed_mode: true,
    };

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
            heard_before: None,
            left_mode_before: false,
            arm: Arm::Held,
            stop_unconfirmed: false,
            confirmed_since: false,
            stop_changed: false,
            confirming: false,
            teleop_enabled: true,
            enable_pending: false,
            ending_teleop: false,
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
        let never = |connected: Option<u64>, is_rnc1: bool, arm: Arm| {
            safety(&Facts {
                is_rnc1,
                connected: connected.map(ms),
                state: None,
                arm,
                teleop_enabled: false,
                ..facts(&healthy())
            })
        };
        for arm in [Arm::Unknown, Arm::Held, Arm::NotHeld] {
            assert_eq!(never(Some(2000), true, arm), None);
            assert_eq!(never(Some(2001), true, arm), Some(Safety::DriverSilent));
            assert_eq!(never(Some(60_000), false, arm), None);
            let held = (arm == Arm::Held).then_some(Safety::DriverSilent);
            assert_eq!(never(None, true, arm), held);
        }
    }

    /// The end of a session: the dataflow is stopped while the page is still open.
    #[test]
    fn without_a_connection_silence_matters_unless_the_arm_is_not_held() {
        let state = healthy();
        let gone = |arm: Arm| {
            safety(&Facts {
                connected: None,
                state: Some((&state, ms(5000))),
                arm,
                teleop_enabled: false,
                ..facts(&state)
            })
        };
        assert_eq!(gone(Arm::NotHeld), None);
        assert_eq!(gone(Arm::Held), Some(Safety::DriverSilent));
        assert_eq!(gone(Arm::Unknown), Some(Safety::DriverSilent));
        // From the first moment on: the last message had a fresh report. Else the gate said itself
        // that the driver is silent, until it says nothing any more. With the message or, after
        // Disconnect, only what is remembered of it.
        let silent = Some(Safety::DriverSilent);
        for (age, since, shown) in [
            (StatusAge::Ms(0), 1001, None),
            (StatusAge::Ms(1000), 0, None),
            (StatusAge::Ms(1000), 1, None),
            (StatusAge::Ms(1000), 2000, None),
            (StatusAge::Ms(1001), 0, silent.clone()),
            (StatusAge::Ms(1001), 2000, silent.clone()),
            (StatusAge::Ms(1001), 2001, None),
            (StatusAge::Never, 0, silent.clone()),
            (StatusAge::Never, 2001, None),
        ] {
            let mut state = healthy();
            report(&mut state).status_age = age;
            let gone = |arm: Arm, stop_unconfirmed: bool, linked: bool, dropped: bool| {
                safety(&Facts {
                    connected: linked.then_some(ms(60_000)),
                    state: (!dropped).then_some((&state, ms(since))),
                    heard_before: dropped.then_some((age, ms(since))),
                    arm,
                    stop_unconfirmed,
                    teleop_enabled: false,
                    ..facts(&state)
                })
            };
            for dropped in [false, true] {
                let case = format!("{age:?} {since} {dropped}");
                assert_eq!(gone(Arm::NotHeld, false, false, dropped), shown, "{case}");
                // It matters all the same: the arm, a stop that nobody confirmed, or a link.
                let is_old = is_old(age, ms(since)).then_some(Safety::DriverSilent);
                assert_eq!(gone(Arm::Held, false, false, dropped), is_old, "{case}");
                let stop = is_old.clone().or(Some(UNCONFIRMED));
                assert_eq!(gone(Arm::NotHeld, true, false, dropped), stop, "{case}");
                assert_eq!(gone(Arm::NotHeld, false, true, dropped), is_old, "{case}");
            }
        }
    }

    /// The warning to keep clear does not end because Studio drops the message that gave it.
    #[test]
    fn keep_clear_outlives_the_message_until_it_is_too_old() {
        let of = |age: StatusAge, since: u64, arm: Arm, stop_unconfirmed: bool, said: bool| {
            safety(&Facts {
                connected: None,
                state: None,
                heard_before: Some((age, ms(since))),
                left_mode_before: said,
                arm,
                stop_unconfirmed,
                teleop_enabled: false,
                ..facts(&healthy())
            })
        };
        let silent = Some(Safety::DriverSilent);
        for arm in [Arm::Held, Arm::Unknown, Arm::NotHeld] {
            let fresh =
                |stop_unconfirmed, said| of(StatusAge::Ms(100), 900, arm, stop_unconfirmed, said);
            assert_eq!(fresh(false, true), Some(Safety::LeftAllowedMode));
            assert_eq!(fresh(true, true), Some(UNCONFIRMED_OUT_OF_MODE));
            assert_eq!(fresh(true, false), Some(UNCONFIRMED));
            assert_eq!(fresh(false, false), None);
            let old = |stop_unconfirmed| of(StatusAge::Ms(100), 901, arm, stop_unconfirmed, true);
            assert_eq!(old(true), silent);
            assert_eq!(old(false), silent.clone().filter(|_| arm != Arm::NotHeld));
        }
        // A new message speaks for itself.
        let state = healthy();
        let back = Facts {
            left_mode_before: true,
            teleop_enabled: false,
            ..facts(&state)
        };
        assert_eq!(safety(&back), None);
    }

    /// Without a message, a click or a change of the link, no text comes and goes again within
    /// 1.5 s, whatever the last message said.
    #[test]
    fn nothing_flashes_while_only_time_passes() {
        let mut lost = healthy();
        lost.gate_state = GateState::Leased;
        lost.mode = GateMode::default();
        let states = [
            healthy(),
            lost,
            stopped(None),
            stopped(Some("confirmed")),
            stopped(Some("unconfirmed")),
            faulted("write_failed", None),
            faulted("write_failed", Some("p-1")),
            faulted("fsm_left_allowlist:1", None),
        ];
        let ages = [0, 100, 600, 1000, 1001, 60_000].map(StatusAge::Ms);
        let ages = ages
            .into_iter()
            .chain([StatusAge::Never, StatusAge::Unknown]);
        let mut cases = 0;
        for (age, state) in ages.flat_map(|age| states.iter().map(move |state| (age, state))) {
            let mut state = state.clone();
            report(&mut state).status_age = age;
            // No link, an old one, or one that came up with or after the last message.
            for link in [None, Some(60_000), Some(0), Some(-700), Some(-1600)] {
                for arm in [Arm::Unknown, Arm::Held, Arm::NotHeld] {
                    for flags in 0..8 {
                        let [dropped, stop_unconfirmed, teleop_enabled] =
                            [1, 2, 4].map(|flag| flags & flag != 0);
                        let at = |since: i64| {
                            let since = since as u64;
                            safety(&Facts {
                                connected: link.map(|link| ms((link + since as i64) as u64)),
                                state: (!dropped).then_some((&state, ms(since))),
                                heard_before: dropped.then_some((age, ms(since))),
                                left_mode_before: dropped
                                    && left_allowed_mode(state.robot.as_ref().unwrap()),
                                arm,
                                stop_unconfirmed,
                                teleop_enabled,
                                ..facts(&state)
                            })
                        };
                        let start = link.map_or(0, |link: i64| (-link).max(0));
                        let mut changes = vec![(start, at(start))];
                        for since in (start..8000).step_by(50).map(|since| since + 1) {
                            let shown = at(since);
                            if shown != changes.last().unwrap().1 {
                                changes.push((since, shown));
                            }
                        }
                        cases += 1;
                        // What shows first was raised by the message or the click.
                        for pair in changes[1..].windows(2) {
                            assert!(
                                pair[0].1.is_none() || pair[1].0 - pair[0].0 >= 1500,
                                "{link:?} {arm:?} {flags} {state:?}: {changes:?}"
                            );
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 8 * 8 * 5 * 3 * 8);
    }

    /// Connect and Disconnect drop the newest message: the one before it goes on counting.
    #[test]
    fn without_a_message_the_last_one_before_counts() {
        let of =
            |connected: Option<u64>, heard: Option<(StatusAge, u64)>, arm, stop_unconfirmed| {
                safety(&Facts {
                    connected: connected.map(ms),
                    state: None,
                    heard_before: heard.map(|(age, since)| (age, ms(since))),
                    arm,
                    stop_unconfirmed,
                    teleop_enabled: false,
                    ..facts(&healthy())
                })
            };
        let silent = Some(Safety::DriverSilent);
        let gone = Some((StatusAge::Ms(0), 60_000));
        for heard in [None, gone] {
            // Held, or with a stop that nobody confirmed.
            assert_eq!(of(None, heard, Arm::Held, false), silent);
            assert_eq!(of(None, heard, Arm::Held, true), silent);
            assert_eq!(of(None, heard, Arm::NotHeld, true), silent);
            assert_eq!(of(None, heard, Arm::Unknown, true), silent);
            assert_eq!(of(None, heard, Arm::NotHeld, false), None);
            // With a new link, whoever carries the arm.
            for arm in [Arm::Unknown, Arm::Held, Arm::NotHeld] {
                assert_eq!(of(Some(2001), heard, arm, false), silent);
            }
            // A robot that is only being connected again says so itself in a moment.
            assert_eq!(of(Some(2000), heard, Arm::NotHeld, false), None);
        }
        // Nothing was ever heard of a robot that nobody enabled; or it was silent before.
        assert_eq!(of(None, None, Arm::Unknown, false), None);
        assert_eq!(of(None, gone, Arm::Unknown, false), silent);
        // The new link does not end what was true before it.
        assert_eq!(of(Some(0), gone, Arm::Held, false), silent);
        // A healthy robot, connected again at once.
        let healthy = |since| Some((StatusAge::Ms(100), since));
        assert_eq!(of(None, healthy(900), Arm::Held, false), None);
        assert_eq!(of(Some(0), healthy(900), Arm::Held, false), None);
        assert_eq!(of(Some(0), healthy(901), Arm::Held, false), silent);
        // The gate said that the driver is silent.
        let dead = Some((StatusAge::Never, 100));
        assert_eq!(of(Some(0), dead, Arm::NotHeld, false), silent);
    }

    // Row 6, T19-f.
    #[test]
    fn only_the_robots_own_fresh_word_confirms_a_stop() {
        let confirmed = stopped(Some("confirmed"));
        let of = |change: fn(&mut RobotStateMsg), facts: fn(Facts) -> Facts| {
            let mut state = confirmed.clone();
            change(&mut state);
            safety(&facts(Facts {
                teleop_enabled: false,
                ..self::facts(&state)
            }))
        };
        let same = |_: &mut RobotStateMsg| {};
        let says = Some(CONFIRMED);
        assert_eq!(of(same, |facts| facts), says);
        // Whoever carries the arm, and without the gateway: the robot says it by itself.
        assert_eq!(
            of(same, |facts| Facts {
                connected: None,
                arm: Arm::NotHeld,
                ..facts
            }),
            says
        );
        // Anything missing, and nothing is said.
        let changes: [fn(&mut RobotStateMsg); 6] = [
            |state| state.gate_state = GateState::Leased,
            |state| state.gate_state = GateState::Idle,
            |state| state.robot_state = Some("HOLDING".into()),
            |state| state.robot_state = None,
            |state| report(state).freeze = Some("pending".into()),
            |state| report(state).status_age = StatusAge::Unknown,
        ];
        for (index, change) in changes.into_iter().enumerate() {
            assert_eq!(of(change, |facts| facts), None, "{index}");
        }
        let outdated: [fn(Facts) -> Facts; 2] = [
            |facts| Facts {
                stop_changed: true,
                ..facts
            },
            // Row 2 waits for the end of the click.
            |facts| Facts {
                stop_unconfirmed: true,
                confirming: true,
                ..facts
            },
        ];
        for (index, change) in outdated.into_iter().enumerate() {
            assert_eq!(of(same, change), None, "{index}");
        }
        // Every other row comes first.
        let silent = Some(Safety::DriverSilent);
        let old: [fn(&mut RobotStateMsg); 2] = [
            |state| report(state).status_age = StatusAge::Ms(701),
            |state| report(state).status_age = StatusAge::Never,
        ];
        for change in old {
            assert_eq!(of(change, |facts| facts), silent);
        }
        assert_eq!(
            of(
                |state| report(state).fault = Some("write_failed".into()),
                |facts| facts
            ),
            Some(Safety::Fault("write_failed".into()))
        );
        assert_eq!(
            of(
                |state| report(state).recover_prompt = Some("p-1".into()),
                |facts| facts
            ),
            Some(Safety::Recoverable { keep_clear: false })
        );
        assert_eq!(
            of(same, |facts| Facts {
                stop_unconfirmed: true,
                ..facts
            }),
            Some(UNCONFIRMED)
        );
        assert_eq!(
            of(same, |facts| Facts {
                teleop_enabled: true,
                ..facts
            }),
            Some(Safety::TeleopStopped { reason: None })
        );
        // Nor an old message where silence is nothing to report, as the arm is not held.
        for (since, shown) in [(900, says.clone()), (901, None), (2001, None)] {
            let shut_down = safety(&Facts {
                connected: None,
                state: Some((&confirmed, ms(since))),
                arm: Arm::NotHeld,
                teleop_enabled: false,
                ..facts(&confirmed)
            });
            assert_eq!(shut_down, shown, "{since}");
        }
        // Nothing that is only remembered: no message came since Connect.
        for since in [0, 5000] {
            let remembered = safety(&Facts {
                state: None,
                heard_before: Some((StatusAge::Ms(0), ms(since))),
                arm: Arm::NotHeld,
                teleop_enabled: false,
                ..facts(&confirmed)
            });
            assert_ne!(remembered, says);
        }
    }

    // T19-g.
    #[test]
    fn a_stop_with_nothing_to_freeze_is_confirmed_only_if_the_arm_is_not_held() {
        let nothing_frozen = stopped(None);
        let of = |change: fn(&mut RobotStateMsg), arm: Arm, facts: fn(Facts) -> Facts| {
            let mut state = nothing_frozen.clone();
            change(&mut state);
            safety(&facts(Facts {
                arm,
                teleop_enabled: false,
                ..self::facts(&state)
            }))
        };
        let same = |_: &mut RobotStateMsg| {};
        let arms = [
            (Arm::NotHeld, Some(CONFIRMED_FREE)),
            (Arm::Held, Some(UNCONFIRMED)),
            (Arm::Unknown, Some(UNCONFIRMED)),
        ];
        for (arm, says) in arms.clone() {
            assert_eq!(of(same, arm, |facts| facts), says, "{arm:?}");
            // A freeze that the robot confirms counts whoever carries the arm.
            let frozen =
                |state: &mut RobotStateMsg| report(state).freeze = Some("confirmed".into());
            assert_eq!(of(frozen, arm, |facts| facts), Some(CONFIRMED), "{arm:?}");
            // What is missing here says nothing in either case, and raises nothing.
            let changes: [fn(&mut RobotStateMsg); 5] = [
                |state| state.gate_state = GateState::Leased,
                |state| state.robot_state = Some("HOLDING".into()),
                |state| state.robot_state = None,
                |state| report(state).freeze = Some("pending".into()),
                |state| report(state).status_age = StatusAge::Unknown,
            ];
            for (index, change) in changes.into_iter().enumerate() {
                assert_eq!(of(change, arm, |facts| facts), None, "{arm:?} {index}");
            }
            // From before the newest E-Stop or Stand / Reset.
            let before = of(same, arm, |facts| Facts {
                stop_changed: true,
                ..facts
            });
            assert_eq!(before, None, "{arm:?}");
            // A confirming click is under way.
            let confirming = of(same, arm, |facts| Facts {
                confirming: true,
                ..facts
            });
            assert_eq!(confirming, says.filter(|says| *says == CONFIRMED_FREE));
            // The rows with a state of their own.
            let old = |state: &mut RobotStateMsg| report(state).status_age = StatusAge::Ms(701);
            assert_eq!(of(old, arm, |facts| facts), Some(Safety::DriverSilent));
            let fault = |state: &mut RobotStateMsg| report(state).fault = Some("x".into());
            assert_eq!(
                of(fault, arm, |facts| facts),
                Some(Safety::Fault("x".into()))
            );
            let prompt = |state: &mut RobotStateMsg| {
                report(state).recover_prompt = Some("p-1".into());
            };
            assert_eq!(
                of(prompt, arm, |facts| facts),
                Some(Safety::Recoverable { keep_clear: false })
            );
        }
        // The rank of row 2: above a lost teleop; that of row 6: below it.
        for (arm, says) in [
            (Arm::Held, UNCONFIRMED),
            (Arm::NotHeld, Safety::TeleopStopped { reason: None }),
        ] {
            let lost = of(same, arm, |facts| Facts {
                teleop_enabled: true,
                ..facts
            });
            assert_eq!(lost, Some(says));
        }
    }

    /// A driver that was restarted while it held the arm reports a stop, and the gate takes that
    /// for an answer. It proves nothing about the arm.
    #[test]
    fn a_stop_with_nothing_to_freeze_ends_no_alarm_while_the_arm_may_be_held() {
        let t0 = Instant::now();
        let at = |after: u64| t0 + ms(after);
        let mut nothing_frozen = stopped(None);
        nothing_frozen.arm_mode = None;
        // The first E-Stop failed, then the driver is back.
        let alarmed = || {
            let mut memory = RobotMemory::default();
            memory.see(&healthy(), at(0));
            memory.stop_sent(at(10));
            memory.stop_ended(false, at(20));
            memory.see(&nothing_frozen, at(1000));
            assert!(memory.stop_unconfirmed(), "its report");
            memory
        };
        let mut memory = alarmed();
        memory.stop_sent(at(1100));
        memory.stop_ended(true, at(1110));
        assert!(memory.stop_unconfirmed(), "the answer to another one");
        memory.see(&nothing_frozen, at(1600));
        assert!(memory.stop_unconfirmed(), "its next report");
        // A hand-back seen to be done, with the stop still latched.
        let mut done = nothing_frozen.clone();
        done.handback = handed_back("h-1", None).handback;
        memory.see(&done, at(2100));
        assert!(!memory.stop_unconfirmed());
        assert_eq!(memory.arm(), Arm::NotHeld);
        // Stand / Reset.
        let mut memory = alarmed();
        memory.was_reset(at(1100));
        assert!(!memory.stop_unconfirmed());
        // A new stop before the next message: that one is from before the reset.
        memory.stop_sent(at(1110));
        memory.stop_ended(true, at(1120));
        assert!(!memory.stop_unconfirmed());
        // The driver does freeze the arm.
        let mut memory = alarmed();
        memory.see(&stopped(Some("confirmed")), at(2000));
        assert!(!memory.stop_unconfirmed());

        // No E-Stop of Studio's failed, e.g. the gate stopped the robot by itself. Clicking E-Stop
        // does not end the alarm that this raised either, whatever the gate answers.
        let mut memory = RobotMemory::default();
        memory.see(&healthy(), at(0));
        memory.see(&nothing_frozen, at(1000));
        assert!(!memory.stop_unconfirmed(), "the message says it by itself");
        memory.stop_sent(at(1100));
        assert!(memory.stop_unconfirmed());
        memory.stop_ended(true, at(1110));
        assert!(memory.stop_unconfirmed());
        // But a first E-Stop raises nothing while the next message is on its way, nor one with the
        // arm not held.
        let mut memory = RobotMemory::default();
        memory.see(&healthy(), at(0));
        memory.stop_sent(at(100));
        memory.stop_ended(true, at(110));
        assert!(!memory.stop_unconfirmed());
        let mut memory = RobotMemory::default();
        for after in [0, 1000] {
            memory.see(&nothing_frozen, at(after));
            memory.stop_sent(at(after + 100));
            assert!(!memory.stop_unconfirmed());
            memory.stop_ended(false, at(after + 110));
            assert!(memory.stop_unconfirmed());
            memory.stop_ended(true, at(after + 120));
            assert!(!memory.stop_unconfirmed());
        }
        // An Enable that is waiting may hold the arm by now; one that was refused does not.
        memory.enable_sent();
        memory.stop_sent(at(3000));
        assert!(memory.stop_unconfirmed());
        let mut memory = RobotMemory::default();
        memory.see(&nothing_frozen, at(0));
        memory.enable_sent();
        memory.enable_answered(true);
        memory.stop_sent(at(3000));
        assert!(!memory.stop_unconfirmed());
    }

    #[test]
    fn a_message_from_before_a_stop_or_a_reset_confirms_nothing() {
        let before = Instant::now();
        let at = |ms: u64| before + self::ms(ms);
        let mut memory = RobotMemory::default();
        // The driver's report in these is 100 ms old when they arrive.
        let state = stopped(Some("confirmed"));
        assert!(!memory.stop_changed(&state, before));
        memory.stop_sent(at(10));
        assert!(memory.stop_changed(&state, at(9)));
        assert!(memory.stop_changed(&state, at(110)), "a report from before");
        assert!(!memory.stop_changed(&state, at(111)));
        // Its answer changes nothing: the robot's own message may be here before.
        memory.stop_ended(true, at(120));
        assert!(!memory.stop_changed(&state, at(111)));
        memory.was_reset(at(130));
        assert!(memory.stop_changed(&state, at(230)));
        assert!(!memory.stop_changed(&state, at(231)));
        // Without an age it can be from any time.
        for age in [StatusAge::Unknown, StatusAge::Never] {
            let mut state = state.clone();
            report(&mut state).status_age = age;
            assert!(memory.stop_changed(&state, at(5000)), "{age:?}");
        }
    }

    // Row 2.
    #[test]
    fn a_latched_stop_without_a_confirmed_freeze_is_not_confirmed() {
        let mut state = stopped(Some("unconfirmed"));
        assert_eq!(safety(&facts(&state)), Some(UNCONFIRMED));
        // The driver latched it, and the gate does not say so yet.
        state.gate_state = GateState::Leased;
        assert_eq!(safety(&facts(&state)), Some(UNCONFIRMED));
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
        assert_ne!(safety(&outdated), Some(UNCONFIRMED));
    }

    // Row 2b.
    #[test]
    fn an_unconfirmed_stop_out_of_the_allowed_mode_has_its_own_text() {
        const LEFT: &str = "fsm_left_allowlist:801";
        let latched = |fault: &str, prompt: Option<&str>| {
            let mut state = faulted(fault, prompt);
            state.gate_state = GateState::Estopped;
            state
        };
        for prompt in [None, Some("prompt-1")] {
            let state = latched(LEFT, prompt);
            assert_eq!(safety(&facts(&state)), Some(UNCONFIRMED_OUT_OF_MODE));
            // The hint of this fault stays beside it.
            let hint = prompt.map(|_| Safety::Recoverable { keep_clear: true });
            assert_eq!(recoverable(&facts(&state)), hint);
            // The gate does not show the latch, but Studio's own E-Stop ended unconfirmed.
            let mut state = faulted(LEFT, prompt);
            let remembered = Facts {
                stop_unconfirmed: true,
                ..facts(&state)
            };
            assert_eq!(safety(&remembered), Some(UNCONFIRMED_OUT_OF_MODE));
            // Any other fault, and none.
            let other = latched("telemetry_lost", prompt);
            assert_eq!(safety(&facts(&other)), Some(UNCONFIRMED));
            report(&mut state).fault = None;
            let no_fault = Facts {
                stop_unconfirmed: true,
                ..facts(&state)
            };
            assert_eq!(safety(&no_fault), Some(UNCONFIRMED));
            // A silent driver comes first.
            let mut state = latched(LEFT, prompt);
            report(&mut state).status_age = StatusAge::Ms(1001);
            assert_eq!(safety(&facts(&state)), Some(Safety::DriverSilent));
            assert_eq!(recoverable(&facts(&state)), None);
        }
    }

    #[test]
    fn an_estop_that_ended_unconfirmed_counts_whatever_the_gate_shows() {
        for state in [healthy(), stopped(Some("confirmed")), faulted("x", None)] {
            let facts = Facts {
                stop_unconfirmed: true,
                ..facts(&state)
            };
            assert_eq!(safety(&facts), Some(UNCONFIRMED));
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
        assert_eq!(safety(&facts), Some(UNCONFIRMED));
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
            // Studio ends it itself: nothing was lost.
            Facts {
                ending_teleop: true,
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
        assert_eq!(of(&state), Some(UNCONFIRMED_OUT_OF_MODE));
        let mut other = state.clone();
        report(&mut other).fault = Some("write_failed".into());
        assert_eq!(of(&other), Some(UNCONFIRMED));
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
        let out_of_mode = (
            "Stop NOT confirmed — the software no longer commands the arms; they may still move. \
             Keep clear; if the robot moves, use its remote, and call the engineer",
            "停止未确认——软件不再向手臂发命令，但手臂可能还会动。请远离手臂；\
             机器人还在动就用遥控器，并叫工程人员",
        );
        let cases = [
            (
                Safety::DriverSilent,
                Arm::Held,
                "Robot driver not responding — use the robot's remote",
                "机器人驱动没有响应——请用机器人遥控器",
            ),
            (
                Safety::DriverSilent,
                Arm::NotHeld,
                "Robot driver not responding — call the engineer",
                "机器人驱动没有响应——请叫工程人员",
            ),
            (
                Safety::DriverSilent,
                Arm::Unknown,
                "Robot driver not responding — if the arms are held up, use the robot's remote; \
                 if not, call the engineer",
                "机器人驱动没有响应——手臂还被托着就用机器人遥控器，否则请叫工程人员",
            ),
            (
                UNCONFIRMED,
                Arm::Held,
                "Stop NOT confirmed — use the robot's remote",
                "停止未确认——请用机器人遥控器",
            ),
            (
                UNCONFIRMED,
                Arm::NotHeld,
                "Stop NOT confirmed — call the engineer",
                "停止未确认——请叫工程人员",
            ),
            (
                UNCONFIRMED,
                Arm::Unknown,
                "Stop NOT confirmed — if the arms are held up, use the robot's remote; \
                 if not, call the engineer",
                "停止未确认——手臂还被托着就用机器人遥控器，否则请叫工程人员",
            ),
            // Whoever carries the arm.
            (
                UNCONFIRMED_OUT_OF_MODE,
                Arm::Held,
                out_of_mode.0,
                out_of_mode.1,
            ),
            (
                UNCONFIRMED_OUT_OF_MODE,
                Arm::NotHeld,
                out_of_mode.0,
                out_of_mode.1,
            ),
            (
                UNCONFIRMED_OUT_OF_MODE,
                Arm::Unknown,
                out_of_mode.0,
                out_of_mode.1,
            ),
            (
                Safety::Fault("telemetry_lost".into()),
                Arm::Held,
                "Robot fault: telemetry_lost",
                "机器人故障：telemetry_lost",
            ),
            (
                Safety::LeftAllowedMode,
                Arm::Held,
                "Robot left the allowed motion mode — the software no longer commands the arms; \
                 they may still move. Keep clear, call the engineer",
                "机器人离开了允许的运动模式——软件不再向手臂发命令，但手臂可能还会动。\
                 请远离手臂，并叫工程人员",
            ),
            (
                Safety::Recoverable { keep_clear: false },
                Arm::Held,
                "Feedback recovered — click E-Stop (press and let go) to re-confirm, \
                 then Stand / Reset",
                "反馈已恢复——请点击 E-Stop（按下再松开）重新确认，然后点 Stand / Reset",
            ),
            (
                Safety::Recoverable { keep_clear: true },
                Arm::Held,
                "Feedback recovered — keep clear of the arms, click E-Stop (press and let go) to \
                 re-confirm, then Stand / Reset",
                "反馈已恢复——请远离手臂，点击 E-Stop（按下再松开）重新确认，然后点 Stand / Reset",
            ),
            (
                Safety::TeleopStopped { reason: None },
                Arm::Held,
                "Teleop stopped — recalibrate if the headset reconnected, \
                 then Stand / Reset and Enable Teleop again",
                "遥操作已停止——头显重连过就先重新标定，再点 Stand / Reset 和 Enable Teleop",
            ),
            (
                Safety::TeleopStopped {
                    reason: Some("stream_lost".into()),
                },
                Arm::Held,
                "Teleop stopped (stream_lost) — recalibrate if the headset reconnected, \
                 then Stand / Reset and Enable Teleop again",
                "遥操作已停止（stream_lost）——头显重连过就先重新标定，再点 Stand / Reset 和 Enable Teleop",
            ),
            (
                CONFIRMED,
                Arm::Held,
                "Stop confirmed by the robot",
                "机器人已确认停止",
            ),
            (
                CONFIRMED_FREE,
                Arm::NotHeld,
                "Stop confirmed by the robot — it isn't holding the arms",
                "机器人已确认停止（手臂没有被托着）",
            ),
        ];
        for (state, arm, english, chinese) in cases {
            assert_eq!(state.text(Language::English, arm), english);
            assert_eq!(state.text(Language::Chinese, arm), chinese);
            let tone = match state {
                Safety::DriverSilent | UNCONFIRMED | UNCONFIRMED_OUT_OF_MODE => Tone::Alarm,
                Safety::StopConfirmed { .. } => Tone::Detail,
                _ => Tone::Warning,
            };
            assert_eq!(state.tone(), tone, "{english}");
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
    fn the_arm_is_held_from_a_possibly_accepted_enable_to_a_completed_handback() {
        let now = Instant::now();
        let mut memory = RobotMemory::default();
        assert_eq!(memory.arm(), Arm::Unknown);
        // The robot said no: nothing changed.
        memory.enable_sent();
        assert_eq!(memory.arm(), Arm::Held, "it may be accepted any moment");
        memory.enable_answered(true);
        assert_eq!(memory.arm(), Arm::Unknown);
        // Accepted, or no answer.
        memory.enable_sent();
        memory.enable_answered(false);
        assert_eq!(memory.arm(), Arm::Held);
        // Later ones that are refused do not let go of the arm.
        memory.enable_sent();
        memory.enable_answered(true);
        assert_eq!(memory.arm(), Arm::Held);
        memory.see(&healthy(), now);
        memory.see(&handed_back("h-1", None), now);
        assert_eq!(memory.arm(), Arm::NotHeld);
        // The gate repeats the same hand-back in every later message.
        memory.enable_sent();
        memory.enable_answered(false);
        memory.see(&handed_back("h-1", None), now);
        assert_eq!(memory.arm(), Arm::Held);
        memory.see(&handed_back("h-2", None), now);
        assert_eq!(memory.arm(), Arm::NotHeld);
        // No answer to an Enable ever comes when an E-Stop overtakes it.
        memory.enable_sent();
        memory.see(&handed_back("h-2", None), now);
        assert_eq!(memory.arm(), Arm::Held);
    }

    // T19-h.
    #[test]
    fn an_enable_refused_for_the_motion_mode_leaves_the_arm_as_it_was() {
        let now = Instant::now();
        let mut idle = healthy();
        idle.gate_state = GateState::Leased;
        idle.arm_mode = None;
        idle.mode = GateMode::default();
        let remembers = |arm: Arm| {
            let mut memory = RobotMemory::default();
            match arm {
                Arm::Unknown => {}
                Arm::NotHeld => memory.see(&idle, now),
                Arm::Held => memory.see(&healthy(), now),
            }
            assert_eq!(memory.arm(), arm);
            memory
        };
        // The gateway accepted it, and the gate asks the driver.
        let enable = |memory: &mut RobotMemory| {
            memory.enable_sent();
            assert_eq!(memory.arm(), Arm::Held);
            memory.enable_answered(false);
            assert_eq!(memory.arm(), Arm::Held);
        };
        let reasons = [
            "fsm_allowlist_empty",
            "fsm_unavailable",
            "fsm_not_allowed:801",
        ];
        for reason in reasons {
            for arm in [Arm::NotHeld, Arm::Held, Arm::Unknown] {
                let mut memory = remembers(arm);
                for time in 1..=2 {
                    enable(&mut memory);
                    memory.enable_refused(reason);
                    assert_eq!(memory.arm(), arm, "{reason}, time {time}");
                }
            }
            // Messages without an arm mode came in between: they may be from before the Enable.
            let mut memory = remembers(Arm::Held);
            enable(&mut memory);
            memory.see(&idle, now);
            memory.enable_refused(reason);
            assert_eq!(memory.arm(), Arm::Held);
            // One with an arm mode wins, also before the answer and if a later one has none.
            for answered_first in [true, false] {
                let mut memory = remembers(Arm::NotHeld);
                memory.enable_sent();
                if answered_first {
                    memory.enable_answered(false);
                }
                memory.see(&healthy(), now);
                memory.enable_answered(false);
                memory.see(&idle, now);
                memory.enable_refused(reason);
                assert_eq!(memory.arm(), Arm::Held, "{reason} {answered_first}");
            }
            // A hand-back that ended in between let go of the arm, whatever the Enable did.
            for answered_first in [true, false] {
                let mut memory = remembers(Arm::Held);
                memory.enable_sent();
                if answered_first {
                    memory.enable_answered(false);
                }
                memory.see(&handed_back("h-1", None), now);
                memory.enable_answered(false);
                memory.enable_refused(reason);
                assert_eq!(memory.arm(), Arm::NotHeld, "{reason} {answered_first}");
            }
            // An E-Stop overtook it, or the link went: what came of it is never known.
            let ends: [fn(&mut RobotMemory, Instant); 2] =
                [RobotMemory::stop_sent, RobotMemory::lost_touch];
            for (index, end) in ends.into_iter().enumerate() {
                for answered in [true, false] {
                    let mut memory = remembers(Arm::NotHeld);
                    memory.enable_sent();
                    if answered {
                        memory.enable_answered(false);
                    }
                    end(&mut memory, now);
                    memory.enable_refused(reason);
                    assert_eq!(memory.arm(), Arm::Held, "{index} {answered}");
                }
            }
            // An earlier one may have been accepted: the gate took it back, or Studio did.
            for earlier in [Some("mode_timeout"), None] {
                let mut memory = remembers(Arm::NotHeld);
                enable(&mut memory);
                if let Some(earlier) = earlier {
                    memory.enable_refused(earlier);
                }
                enable(&mut memory);
                memory.enable_refused(reason);
                assert_eq!(memory.arm(), Arm::Held, "{reason} after {earlier:?}");
            }
        }
        // The gate's own reasons, those that both give, the driver's others, and no known ones.
        for reason in [
            "mode_timeout",
            "lease_lost",
            "lease_timeout",
            "boot_changed",
            "robot_not_ready",
            "robot_status_stale",
            "device_mismatch",
            "source_changed",
            "takeover_lost",
            "estopped",
            "fault",
            "telemetry_unavailable",
            "stale_epoch",
            "expired",
            "unknown",
            "",
            "fsm_",
            "fsm_left_allowlist:801",
            "fsm_not_allowed",
            "fsm_not_allowed:",
            "fsm_not_allowed:left",
            "fsm_unavailable:801",
            "fsm_allowlist_empty:801",
            "not_fsm_unavailable",
        ] {
            let mut memory = remembers(Arm::NotHeld);
            enable(&mut memory);
            memory.enable_refused(reason);
            assert_eq!(memory.arm(), Arm::Held, "{reason}");
        }
    }

    #[test]
    fn only_a_completed_handback_lets_go_of_the_arm() {
        let now = Instant::now();
        // Studio was restarted: the robot itself says that it holds the arm.
        let mut memory = RobotMemory::default();
        memory.see(&healthy(), now);
        assert_eq!(memory.arm(), Arm::Held);
        // It says so no more, e.g. after a restart of the driver: not a hand-back.
        let mut without = healthy();
        without.arm_mode = None;
        memory.see(&without, now);
        assert_eq!(memory.arm(), Arm::Held);
        for status in ["pending", "failed", "interrupted"] {
            let mut state = handed_back("h-1", None);
            state.handback.as_mut().unwrap().status = status.into();
            memory.see(&state, now);
            assert_eq!(memory.arm(), Arm::Held, "{status}");
        }
        // That one becomes done.
        memory.see(&handed_back("h-1", None), now);
        assert_eq!(memory.arm(), Arm::NotHeld);
        // One from before the arm was taken again, seen only now.
        let mut memory = RobotMemory::default();
        memory.see(&handed_back("h-0", Some("arm_sdk")), now);
        assert_eq!(memory.arm(), Arm::Held);
        memory.see(&handed_back("h-0", None), now);
        assert_eq!(memory.arm(), Arm::Held);
        // An Enable is on its way.
        let mut memory = RobotMemory::default();
        memory.enable_sent();
        memory.see(&handed_back("h-3", None), now);
        assert_eq!(memory.arm(), Arm::Held);
    }

    /// The driver's own word, but only while it is fresh.
    #[test]
    fn a_fresh_report_without_an_arm_mode_shows_that_the_arm_is_not_held() {
        let now = Instant::now();
        let idle = |age: StatusAge| {
            let mut state = RobotStateMsg {
                gate_state: GateState::Idle,
                arm_mode: None,
                mode: GateMode::default(),
                ..healthy()
            };
            report(&mut state).status_age = age;
            state
        };
        let fresh = idle(StatusAge::Ms(1000));
        let after = |state: &RobotStateMsg| {
            let mut memory = RobotMemory::default();
            memory.see(state, now);
            memory
        };
        let mut memory = after(&fresh);
        assert_eq!(memory.arm(), Arm::NotHeld);
        // It goes silent later: the gate relays its last word, and nothing has changed.
        memory.see(&idle(StatusAge::Ms(60_000)), now);
        assert_eq!(memory.arm(), Arm::NotHeld);
        // Then someone takes the arm, or Studio tries to.
        memory.see(&healthy(), now);
        assert_eq!(memory.arm(), Arm::Held);
        let mut memory = after(&fresh);
        memory.enable_sent();
        memory.enable_answered(false);
        memory.see(&fresh, now);
        assert_eq!(memory.arm(), Arm::Held, "the report may be from before");

        // No evidence: the last word of a driver that was silent before Studio looked, a driver
        // that never reported, an Enable that the gate is still starting, another robot's gate.
        let mut starting = fresh.clone();
        starting.mode.pending = Some("m-9".into());
        let mut other = fresh.clone();
        other.robot = None;
        for state in [
            idle(StatusAge::Ms(1001)),
            idle(StatusAge::Never),
            starting,
            other,
        ] {
            let mut memory = after(&state);
            assert_eq!(memory.arm(), Arm::Unknown, "{state:?}");
            memory.see(&fresh, now);
            assert_eq!(memory.arm(), Arm::NotHeld);
        }
        // A silent driver's last word is enough the other way round.
        let mut held = healthy();
        report(&mut held).status_age = StatusAge::Ms(60_000);
        assert_eq!(after(&held).arm(), Arm::Held);

        // Seen while an Enable is on its way, which is then refused.
        let mut memory = RobotMemory::default();
        memory.enable_sent();
        memory.see(&fresh, now);
        assert_eq!(memory.arm(), Arm::Held);
        memory.enable_answered(true);
        assert_eq!(memory.arm(), Arm::NotHeld);
    }

    /// It is done already in the first message: the arm may have been taken again since (T19-d).
    #[test]
    fn a_handback_from_before_studio_looked_needs_a_fresh_report() {
        let now = Instant::now();
        let done = |id: &str, age: StatusAge| {
            let mut state = handed_back(id, None);
            report(&mut state).status_age = age;
            state
        };
        for silent in [StatusAge::Ms(60_000), StatusAge::Never] {
            let mut memory = RobotMemory::default();
            memory.see(&done("h-1", silent), now);
            assert_eq!(memory.arm(), Arm::Unknown);
            // The gate repeats it.
            memory.see(&done("h-1", silent), now);
            assert_eq!(memory.arm(), Arm::Unknown);
            let mut later = RobotMemory::default();
            later.see(&done("h-1", silent), now);
            // One that Studio sees become done counts, even if the driver is silent by then.
            memory.see(&done("h-2", silent), now);
            assert_eq!(memory.arm(), Arm::NotHeld);
            // The driver speaks up.
            later.see(&done("h-1", StatusAge::Ms(100)), now);
            assert_eq!(later.arm(), Arm::NotHeld);
        }
        let mut memory = RobotMemory::default();
        memory.see(&done("h-1", StatusAge::Ms(100)), now);
        assert_eq!(memory.arm(), Arm::NotHeld);
        // Studio's own Enable went out before the first message: nothing says which was first.
        let mut memory = RobotMemory::default();
        memory.enable_sent();
        memory.enable_answered(false);
        memory.see(&done("h-1", StatusAge::Ms(100)), now);
        assert_eq!(memory.arm(), Arm::Held);
    }

    /// The robot's own messages decide whether it sends the driver's report, its advert only until
    /// the first one.
    #[test]
    fn the_messages_know_better_than_the_advert() {
        let now = Instant::now();
        let mut memory = RobotMemory::default();
        assert_eq!(memory.sends_report(), None);
        memory.advertises_report();
        assert_eq!(memory.sends_report(), Some(true));
        assert_eq!(memory.heard(), None);
        memory.see(&healthy(), now);
        assert_eq!(memory.heard(), Some((StatusAge::Ms(100), now)));
        let mut legacy = healthy();
        legacy.robot = None;
        memory.see(&legacy, now);
        memory.advertises_report();
        assert_eq!(memory.sends_report(), Some(false));
        assert_eq!(memory.heard(), None);
        memory.see(&healthy(), now);
        memory.connects();
        assert_eq!(memory.sends_report(), Some(true));
        assert_eq!(memory.heard(), Some((StatusAge::Ms(100), now)));
    }

    /// Studio did not listen between two connections, e.g. while another robot was connected.
    #[test]
    fn a_handback_while_studio_did_not_listen_needs_a_fresh_report_too() {
        let now = Instant::now();
        let done = |age: StatusAge| {
            let mut state = handed_back("h-1", None);
            report(&mut state).status_age = age;
            state
        };
        for (age, enabled, arm) in [
            (StatusAge::Ms(60_000), false, Arm::Held),
            (StatusAge::Never, false, Arm::Held),
            // E.g. Studio's own, which ended while it connected again.
            (StatusAge::Ms(100), false, Arm::NotHeld),
            // An Enable after Connect: nothing says which was first.
            (StatusAge::Ms(100), true, Arm::Held),
        ] {
            let mut memory = RobotMemory::default();
            memory.see(&healthy(), now);
            memory.connects();
            if enabled {
                memory.enable_sent();
                memory.enable_answered(false);
            }
            for _ in 0..2 {
                memory.see(&done(age), now);
                assert_eq!(memory.arm(), arm, "{age:?} {enabled}");
            }
            // From then on Studio listens again.
            let mut next = handed_back("h-2", None);
            report(&mut next).status_age = age;
            memory.see(&next, now);
            assert_eq!(memory.arm(), Arm::NotHeld);
        }
    }

    /// The robot link went away: no answer to what was on its way is ever read.
    #[test]
    fn what_was_on_its_way_when_the_link_went_counts_as_done_and_unconfirmed() {
        let now = Instant::now();
        let mut memory = RobotMemory::default();
        memory.lost_touch(now);
        assert_eq!(memory.arm(), Arm::Unknown);
        assert!(!memory.stop_unconfirmed());
        memory.enable_sent();
        memory.stop_sent(now);
        memory.lost_touch(now);
        assert_eq!(memory.arm(), Arm::Held);
        assert!(memory.stop_unconfirmed());
        // Nothing of it is left over.
        memory.see(&healthy(), now);
        memory.see(&handed_back("h-1", None), now);
        assert_eq!(memory.arm(), Arm::NotHeld);
        memory.stop_ended(true, now);
        memory.lost_touch(now);
        assert!(!memory.stop_unconfirmed());
        // A stop that overtakes an Enable: that one's answer is not read either.
        memory.enable_sent();
        memory.stop_sent(now);
        memory.see(&handed_back("h-2", None), now);
        assert_eq!(memory.arm(), Arm::NotHeld);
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
        let mut nothing_held = stopped(None);
        nothing_held.arm_mode = None;
        for state in [stopped(Some("confirmed")), nothing_held] {
            let mut memory = unconfirmed();
            memory.see(&state, at(100));
            assert!(memory.stop_unconfirmed(), "from before");
            memory.see(&state, at(101));
            assert!(!memory.stop_unconfirmed());
            // An alarm that is kept when the page drops a message is no newer for it.
            let mut memory = unconfirmed();
            memory.keep_alarm(at(50));
            memory.see(&state, at(101));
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
