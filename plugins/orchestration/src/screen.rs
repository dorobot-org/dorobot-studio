use crate::connection::{
    background, poll, ArrivedGesture, ControlAction, ControlLink, ControlUpdate, RecorderLink,
};
use crate::live_preview::{LiveThumbnails, THUMB_SLOTS};
use crate::live_view::{LiveView, LiveViewConfig, LiveViewStatus};
use dorobot_studio_core::{
    api::Backend,
    arp_backend::{ArpState, ArpWsClient, RobotCapabilities, TeleopMode, VerbSet},
    collection_task_client::{build_reviewer_url, CloudTaskClient, CollectionTask, TaskFilters},
    guided_session::{
        GestureContext, GuidedCollectionSession, GuidedState, RecorderCmd, RecorderState,
        RecorderStatus, SafetyState, TrackingState, TrackingStatus, XrGestureEvent,
    },
    robot_state::{EnableRefused, GatePhase, GateState, HandbackReport, RobotStateMsg},
};
use dorobot_studio_plugin::{
    makepad_draw::event::{DigitId, TouchState, TAP_COUNT_DISTANCE, TAP_COUNT_TIME},
    *,
};
use std::{
    collections::VecDeque,
    process::Command,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const RECORDER_ACK_TIMEOUT: Duration = Duration::from_secs(5);
const ROBOT_STATE_FRESH: Duration = Duration::from_secs(2);
// A gesture that waited longer (e.g. while another page was shown) is dropped, not applied late.
const GESTURE_MAX_AGE: Duration = Duration::from_secs(1);
// Ignore an ESTOPPED sent before a Reset or rearm that only arrives after it.
const GATE_STATE_SETTLE: Duration = Duration::from_secs(1);
const GATE_LATCH_MESSAGE: &str = "The robot gate latched an E-stop (lease, deadman or VR stop). \
     Confirm the robot is safe, then use Stand / Reset";
// The gate's own mode receipt timeout is 2 s; Studio withdraws an Enable still pending after 3 s.
const ENABLE_GRANT_TIMEOUT: Duration = Duration::from_secs(3);
// A withdraw the gate did not answer is sent again this much later, at most this often.
const ENABLE_WITHDRAW_RETRY: Duration = Duration::from_secs(1);
const ENABLE_WITHDRAW_TRIES: u32 = 3;
// Return arm sends only when Confirm return arm follows within this window.
const HANDBACK_CONFIRM_WINDOW: Duration = Duration::from_secs(5);
// xr_teleop fires a DISCARD_EPISODE on the same laptop; an older one is not acted on.
const DISCARD_MAX_AGE_NS: u64 = 2_000_000_000;
// A VR gesture is checked against the recorder's latest status only while that is this recent.
const RECORDER_STATUS_FRESH: Duration = Duration::from_secs(2);
// How long the reason of a refused VR gesture stays on screen.
const GESTURE_REFUSAL_SHOWN: Duration = Duration::from_secs(5);
const RECOVER_HINT: &str = "Feedback recovered — press Stop to re-confirm, then Rearm";

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Section = Label{draw_text +:{text_style:mod.widgets.ux.TEXT_TITLE{}}}
    let Detail = Label{width:Fill max_lines:0 draw_text +:{text_style:mod.widgets.ux.TEXT_META{}}}
    let Row = View{width:Fill height:Fit flow:Right spacing:8.0 align:Align{y:0.5}}
    let Action = mod.widgets.ux.ToolButton{}
    let Field = TextInput{width:Fill height:32.0}
    // `OrchestrationPage` limits the height, so an open list stays clear of the E-Stop bar.
    let Choice = DropDown{height:32.0 popup_menu_position:PopupMenuPosition.BelowInput}
    let Lamp = View{width:10.0 height:10.0 show_bg:true
        draw_bg +:{
            color:instance(#x82828B)
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.circle(5.0, 5.0, 4.0)
                sdf.fill(self.color)
                return sdf.result
            }
        }
    }

    mod.widgets.OrchestrationRecoverHint = #(RecoverHint::register_widget(vm)) {
        width:Fill height:Fit flow:Down
    }

    mod.widgets.OrchestrationEstop = #(EstopButton::register_widget(vm)) {
        width:Fit height:Fit
        estop := ButtonDanger{text:"E-Stop"}
    }

    // E-Stop and its recovery hint are outside the scroll view: never scrolled away, and no fling
    // takes their press. E-Stop comes first, so the hint beside it never moves it.
    // It also sees each event first, so a list opened in the same touch update cannot lock it out.
    mod.widgets.OrchestrationPage = #(OrchestrationPage::register_widget(vm)) {
        width:Fill height:Fill flow:Down event_order:EventOrder.Down
        estop_bar := View{
            width:Fill height:Fit flow:Right spacing:8.0
            padding:Inset{left:18.0 right:18.0 top:11.0 bottom:11.0}
            estop_press := mod.widgets.OrchestrationEstop{}
            recover_hint := mod.widgets.OrchestrationRecoverHint{
                visible:false
                recover_hint_text := Detail{}
            }
        }
        ScrollYView{
            width:Fill height:Fill flow:Down padding:18.0 spacing:11.0
            Section{text:"Cloud Tasks"}
            Row{
                cloud_url := Field{empty_text:"Cloud URL (http://localhost:8080)"}
                cloud_token := Field{empty_text:"Cloud Bearer token" is_password:true}
                project := Field{empty_text:"Project (optional)"}
                load := Action{text:"Load Tasks"}
            }
            Row{
                task_picker := Choice{width:Fill labels:["Load Cloud tasks"]}
                device_id := Field{empty_text:"Device ID"}
                device_change := Action{text:"Change" visible:false}
                claim := Action{text:"Claim / Resume Task"}
            }
            Row{
                local_task := Field{empty_text:"Local task ID (no Cloud)"}
                local_steps := Field{empty_text:"Steps, comma separated (reach, grasp)"}
                local_create := Action{text:"Create Local Task"}
            }
            task_progress := ProgressBar{width:Fill height:8.0 value:0.0}
            task_summary := Detail{text:"Select and claim a task to begin"}
            cloud_status := Detail{}

            control_title := Section{text:"Robot Control & XR"}
            Row{
                zenoh_endpoint := Field{empty_text:"Zenoh endpoint (tcp/localhost:7447)"}
                link := Action{text:"Connect Telemetry"}
                unlink := Action{text:"Disconnect"}
            }
            Row{
                gateway_url := Field{empty_text:"ARP gateway (ws://localhost:9000)"}
                gateway_token := Field{empty_text:"ARP Bearer token" is_password:true}
                robot_id := Field{empty_text:"ARP robot ID (defaults to device ID)"}
            }
            Row{
                arp_connect := Action{text:"Connect Robot"}
                lease := Action{text:"Claim Control"}
                reset := Action{text:"Stand / Reset"}
                mode := Choice{width:Fit labels:["Simulation", "G1 arm SDK"]}
                enable := Action{text:"Enable Teleop"}
                release := Action{text:"Release Control"}
                handback := Action{text:"Return arm" visible:false}
            }
            release_warning := Detail{text:"Release Control puts the robot into damped mode." visible:false}
            control_status := Detail{}
            arm_status := Detail{visible:false}
            robot_fault := Detail{visible:false}
            Row{
                tracking_lamp := Lamp{}
                tracking_text := Detail{text:"Waiting for XR tracking"}
                source := Field{empty_text:"XR source ID (optional)"}
                calibrate := Action{text:"Calibrate XR"}
            }

            Section{text:"Guided Episode"}
            step := Label{width:Fill max_lines:0 draw_text +:{text_style:mod.widgets.ux.TEXT_TITLE{}}}
            step_list := Detail{}
            Row{
                abnormal := CheckBox{text:"Abnormal episode"}
                start := Action{text:"Start Recording"}
                mark := Action{text:"Mark Step"}
                stop := Action{text:"Stop Recording"}
                retry := Action{text:"Retry Recorder Command"}
                abandon := Action{text:"Abandon Wait"}
            }
            recorder_timeout := Detail{visible:false}
            recorder_status := Detail{}
            gesture_refusal := Detail{visible:false}
            Row{
                thumb0 := Image{width:160.0 height:120.0 visible:false}
                thumb1 := Image{width:160.0 height:120.0 visible:false}
                thumb2 := Image{width:160.0 height:120.0 visible:false}
                thumb3 := Image{width:160.0 height:120.0 visible:false}
            }
            Row{
                thumb_label0 := Detail{width:160.0}
                thumb_label1 := Detail{width:160.0}
                thumb_label2 := Detail{width:160.0}
                thumb_label3 := Detail{width:160.0}
            }
            Row{
                live_view := Action{text:"Open Live View"}
                live_view_status := Detail{}
            }
            Section{text:"Episode Preview"}
            Row{
                camera := Choice{width:Fit labels:["All cameras"]}
                scrub := Slider{width:Fill min:0.0 max:1.0 default:1.0}
                frame_count := Detail{width:Fit}
            }
            preview := Image{width:320.0 height:240.0 visible:false}
            Row{
                upload := Action{text:"Keep & Upload"}
                discard := Action{text:"Discard & Retry"}
                review := Action{text:"Open in Cloud Reviewer"}
            }
            message := Detail{}
        }
    }
}

/// The recovery hint. Its draw pass records the prompt it showed: the operator's Stop names a
/// prompt only when a draw pass before the click showed that same prompt (P0-C).
#[derive(Script, ScriptHook, Widget)]
pub struct RecoverHint {
    #[deref]
    view: View,
    /// The prompt id the hint stands for while shown.
    #[rust]
    prompt: Option<String>,
    /// The prompt id the last draw pass showed: `shown_prompt`.
    #[rust]
    drawn: Option<String>,
}

impl Widget for RecoverHint {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        self.view.handle_event(cx, event, scope);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.mark_drawn();
        self.view.draw_walk(cx, scope, walk)
    }
}

impl RecoverHint {
    /// Called by every draw pass of the hint (a hidden one records nothing).
    fn mark_drawn(&mut self) {
        if self.view.visible {
            self.drawn.clone_from(&self.prompt);
        }
    }

    /// Show the hint for `prompt`, or hide it and forget what was drawn.
    /// A new prompt id looks the same on screen but still needs its own draw pass.
    fn show(&mut self, cx: &mut Cx, prompt: Option<&str>) {
        if prompt.is_none() {
            self.drawn = None;
        }
        if self.prompt.as_deref() != prompt {
            self.prompt = prompt.map(str::to_owned);
            self.view.redraw(cx);
        }
    }
}

/// How the pointer took part in an E-Stop button action. Makepad reports a Space or Enter
/// activation with the same `ButtonAction`s as a mouse or touch one.
#[derive(Clone, Debug, Default)]
enum EstopPointer {
    #[default]
    None,
    /// A pointer pressed the button.
    Pressed,
    /// The pointer that pressed the button clicked it.
    Clicked,
    /// The press ended without a click, or something else touched the held button.
    Ended,
    /// A press was let go on the button and Makepad reported no click for it.
    Missed,
}

/// What holds the E-Stop button, until Makepad lets go of its capture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum EstopHold {
    #[default]
    Free,
    /// The one pointer that pressed it, with nothing else touching since.
    By(DigitId),
    /// The press ended, or something else came in: whatever it does now is the plain stop.
    Spoiled,
}

/// A pointer that pressed the E-Stop button and has not lifted yet.
#[derive(Clone, Copy, Debug)]
struct EstopPress {
    digit: DigitId,
    at: Vec2d,
    time: f64,
}

/// The E-Stop button. Its own `ButtonAction`s pass through unchanged; `EstopPointer` comes with
/// those one pointer alone made, and with a click Makepad missed.
///
/// While a pointer holds a button, Makepad reports every other pointer that lands anywhere as a
/// press of it. So a press counts only if nothing held the button before it.
///
/// Makepad also gives a button one pointer at a time and one hit per event: a finger that lands
/// in the same touch update can hide the lift of the one holding the button, and a second finger
/// on the button never clicks it. So the button follows every pointer that pressed it itself: one
/// that is let go on it always stops.
#[derive(Script, ScriptHook, Widget)]
pub struct EstopButton {
    #[deref]
    view: View,
    #[rust]
    hold: EstopHold,
    #[rust]
    presses: Vec<EstopPress>,
}

impl EstopButton {
    fn set_hold(&mut self, cx: &mut Cx, hold: EstopHold) {
        if matches!(self.hold, EstopHold::By(_)) {
            cx.widget_action(self.widget_uid(), EstopPointer::Ended);
        }
        self.hold = hold;
    }

    /// Where this event's pointers land.
    fn landings(event: &Event) -> Vec<Vec2d> {
        match event {
            Event::MouseDown(mouse) => vec![mouse.abs],
            Event::TouchUpdate(update) => update
                .touches
                .iter()
                .filter(|touch| touch.state == TouchState::Start)
                .map(|touch| touch.abs)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The pointer that just took the button, if this event is its landing inside the button.
    fn landed(cx: &Cx, event: &Event, area: Area) -> Option<DigitId> {
        let mut landings = Self::landings(event);
        let at = landings.pop().filter(|_| landings.is_empty())?;
        area.clipped_rect(cx)
            .contains(at)
            .then(|| cx.fingers.find_digit_for_captured_area(area))
            .flatten()
    }

    /// Whether another pointer is still on the button as this event's pointer lands. A touch
    /// update lists the fingers that are down, so one it leaves out lifted unseen.
    fn is_shared(&self, event: &Event) -> bool {
        let Event::TouchUpdate(update) = event else {
            return !self.presses.is_empty();
        };
        self.presses.iter().any(|press| {
            press.digit == live_id!(mouse).into()
                || update.touches.iter().any(|touch| {
                    touch.state != TouchState::Start
                        && press.digit == live_id_num!(touch, touch.uid).into()
                })
        })
    }

    /// Follow the pointers that press the button, after Makepad handled the event. Returns whether
    /// one of them was let go on it.
    fn follow(&mut self, cx: &Cx, event: &Event, area: Area) -> bool {
        let rect = if area.is_valid(cx) {
            area.clipped_rect(cx)
        } else {
            Rect::default()
        };
        // Not through a menu of another page or the shell, nor when another widget took the press.
        let locked = cx.fingers.sweep_lock_area().is_some();
        let lands = |at: Vec2d, taken: Area| {
            !locked && rect.contains(at) && (taken.is_empty() || taken == area)
        };
        let mouse = live_id!(mouse).into();
        match event {
            Event::MouseDown(down) if down.button.is_primary() => {
                self.take(mouse);
                if lands(down.abs, down.handled.get()) {
                    self.presses.push(EstopPress {
                        digit: mouse,
                        at: down.abs,
                        time: down.time,
                    });
                }
                false
            }
            Event::MouseUp(up) if up.button.is_primary() => {
                self.take(mouse).is_some() && rect.contains(up.abs)
            }
            Event::TouchUpdate(update) => {
                let mut stop = false;
                for touch in &update.touches {
                    let digit = live_id_num!(touch, touch.uid).into();
                    match touch.state {
                        TouchState::Start => {
                            self.take(digit);
                            if lands(touch.abs, touch.handled.get()) {
                                self.presses.push(EstopPress {
                                    digit,
                                    at: touch.abs,
                                    time: update.time,
                                });
                            }
                        }
                        TouchState::Stop => {
                            stop |= self.take(digit).is_some_and(|press| {
                                // As Makepad does: a tap that kept still counts, though the
                                // button moved away under it.
                                rect.contains(touch.abs)
                                    || (update.time - press.time < TAP_COUNT_TIME
                                        && (touch.abs - press.at).length() < TAP_COUNT_DISTANCE)
                            });
                        }
                        TouchState::Cancel => {
                            self.take(digit);
                        }
                        TouchState::Move | TouchState::Stable => {}
                    }
                }
                stop
            }
            // Another widget that takes the press over sends one too, with the finger still down.
            Event::FingerCancel(cancel) if cx.fingers.press_taken_away(cancel.digit_id) => {
                self.take(cancel.digit_id);
                false
            }
            _ => false,
        }
    }

    fn take(&mut self, digit: DigitId) -> Option<EstopPress> {
        let index = self.presses.iter().position(|press| press.digit == digit)?;
        Some(self.presses.swap_remove(index))
    }
}

impl Widget for EstopButton {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let button = self.view.button(cx, ids!(estop));
        let area = button.area();
        let captured = cx.fingers.is_area_captured(area);
        let shared = self.is_shared(event);
        if !captured {
            self.set_hold(cx, EstopHold::Free);
        } else if let EstopHold::By(digit) = self.hold {
            let another = match event {
                Event::MouseDown(_) => true,
                // Makepad also ends another pointer's hold with the mouse.
                Event::MouseUp(_) => digit != live_id!(mouse).into(),
                Event::TouchUpdate(update) => update
                    .touches
                    .iter()
                    .any(|touch| touch.state == TouchState::Start),
                _ => false,
            };
            if another {
                self.set_hold(cx, EstopHold::Spoiled);
            }
        }
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        let pressed = button.pressed(&actions);
        let clicked = button.clicked(&actions);
        let released = button.released(&actions);
        cx.extend_actions(actions);
        if pressed {
            match Self::landed(cx, event, area).filter(|_| !captured && !shared) {
                Some(digit) => {
                    self.hold = EstopHold::By(digit);
                    cx.widget_action(self.widget_uid(), EstopPointer::Pressed);
                }
                // A key, or another pointer on a held button.
                None => self.set_hold(cx, EstopHold::Spoiled),
            }
        } else if clicked || released {
            let by_pointer = matches!(event, Event::MouseUp(_) | Event::TouchUpdate(_));
            if clicked && by_pointer && matches!(self.hold, EstopHold::By(_)) {
                self.hold = EstopHold::Spoiled;
                cx.widget_action(self.widget_uid(), EstopPointer::Clicked);
            } else {
                self.set_hold(cx, EstopHold::Spoiled);
            }
        }
        let let_go = self.follow(cx, event, area);
        let enabled = button.borrow().is_some_and(|button| button.enabled());
        if let_go && !clicked && enabled {
            cx.widget_action(self.widget_uid(), EstopPointer::Missed);
        }
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.view.draw_walk(cx, scope, walk)
    }
}

/// Every drop-down of the page.
const LISTS: [&[LiveId]; 3] = [ids!(task_picker), ids!(mode), ids!(camera)];
// Makepad keeps an open list this far from the window's edges.
const LIST_MARGIN: f64 = 4.0;

/// The page. While a drop-down's list is open, Makepad gives every press to that list: a press on
/// E-Stop would at most close it, or choose a row drawn over the button. Here it belongs to
/// E-Stop: the page closes the list before any widget sees the press.
#[derive(Script, ScriptHook, Widget)]
pub struct OrchestrationPage {
    #[deref]
    view: View,
    /// The height of the window the page was last drawn in.
    #[rust]
    window_height: f64,
    /// The drop-down whose list was limited last, and to what height.
    #[rust]
    limited: Option<(WidgetUid, f64)>,
}

impl OrchestrationPage {
    /// The drop-down whose list is open.
    fn open_list(&self, cx: &Cx) -> Option<WidgetRef> {
        let lock = cx.fingers.sweep_lock_area()?;
        LISTS
            .into_iter()
            .map(|path| self.view.widget(cx, path))
            .find(|list| list.area() == lock)
    }

    /// Close the open list, if there is one. Returns its drop-down's area.
    fn close_list(&self, cx: &mut Cx) -> Option<Area> {
        let list = self.open_list(cx)?;
        list.borrow_mut::<DropDown>()?.set_closed(cx);
        Some(list.area())
    }

    /// Keep the open list clear of the E-Stop bar. It hangs under its drop-down, or over it where
    /// there is more room; Makepad counts the room above up to the window's edge, but the bar ends
    /// it earlier. Called between frames, when every rect is final.
    fn limit_list(&mut self, cx: &mut Cx) {
        let Some(mut list) = self.open_list(cx) else {
            self.limited = None;
            return;
        };
        let face = list.area().rect(cx);
        let bar = self.view.widget(cx, ids!(estop_bar)).area().rect(cx);
        let bottom = self.window_height - LIST_MARGIN;
        let below = bottom - (face.pos.y + face.size.y);
        let above = face.pos.y.min(bottom) - (bar.pos.y + bar.size.y);
        // Zero would be no limit.
        let limit = below.max(above).max(1.0);
        if self.limited != Some((list.widget_uid(), limit)) {
            self.limited = Some((list.widget_uid(), limit));
            script_apply_eval!(cx, list, { popup_max_height: #(limit) });
        }
    }

    /// Where E-Stop is in view.
    fn estop_rect(&self, cx: &Cx) -> Option<Rect> {
        let area = self.view.button(cx, ids!(estop)).area();
        (self.view.visible() && area.is_valid(cx)).then(|| area.clipped_rect(cx))
    }

    /// How many pointers hold E-Stop.
    fn estop_presses(&self, cx: &Cx) -> usize {
        self.view
            .widget(cx, ids!(estop_press))
            .borrow::<EstopButton>()
            .map_or(0, |estop| estop.presses.len())
    }
}

impl Widget for OrchestrationPage {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let estop = self.estop_rect(cx);
        let on_estop = |at: Vec2d| estop.is_some_and(|rect| rect.contains(at));
        let presses = self.estop_presses(cx);
        let mut closed = None;
        if EstopButton::landings(event).into_iter().any(on_estop) {
            closed = self.close_list(cx);
        }
        if let (Some(list), Event::TouchUpdate(update)) = (closed, event) {
            // The other fingers that land now meant the list, not what it uncovers.
            for touch in &update.touches {
                if touch.state == TouchState::Start && !on_estop(touch.abs) {
                    touch.handled.set(list);
                }
            }
        }
        self.view.handle_event(cx, event, scope);
        if closed.is_some() {
            // The list hid part of the page: this press confirms nothing, it only stops.
            let estop = self.view.widget(cx, ids!(estop_press));
            if let Some(mut estop) = estop.borrow_mut::<EstopButton>() {
                estop.set_hold(cx, EstopHold::Spoiled);
            };
        }
        if self.estop_presses(cx) < presses {
            // A list that another finger opened during the press.
            self.close_list(cx);
        }
        self.limit_list(cx);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.window_height = cx.current_pass_size().y;
        self.view.draw_walk(cx, scope, walk)
    }
}

/// Who stops the robot.
enum StopBy {
    /// Studio itself, following a gate latch: never names a recovery prompt.
    Studio,
    /// The operator's E-Stop click, with the prompt it may name.
    Operator(Option<String>),
}

/// What a VR gesture does in the current state (spec 7.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GestureCommand {
    Start,
    Stop,
    StopThenDiscard,
    Upload,
    Discard,
}

#[derive(Default)]
struct ScreenModel {
    task: Option<CollectionTask>,
    cloud_url: String,
    device_id: String,
    session: Option<GuidedCollectionSession>,
    arp: ArpState,
    estopped: bool,
    reset_until: Option<Instant>,
    tracking: Option<(TrackingStatus, Instant)>,
    step_started: Option<Instant>,
    recorder: Option<RecorderStatus>,
    capabilities: Option<RobotCapabilities>,
    robot: Option<(RobotStateMsg, Instant)>,
    control_settled_at: Option<Instant>,
    /// The task was created locally: episodes are saved to a local dataset, not Cloud.
    local: bool,
    /// The Enable the gate holds pending (its `mode_id`) and when Studio learned of it.
    pending_enable: Option<(String, Instant)>,
}

#[derive(Clone, Copy)]
enum EpisodeAction {
    Start(bool),
    Mark,
    Stop,
    Upload,
    Discard,
}

struct PendingEpisode {
    session: GuidedCollectionSession,
    command: RecorderCmd,
}

impl PendingEpisode {
    fn matches_episode(&self, status: &RecorderStatus) -> bool {
        let id = match &self.command {
            RecorderCmd::StartEpisode { episode_uuid, .. }
            | RecorderCmd::MarkStep { episode_uuid, .. }
            | RecorderCmd::StopEpisode { episode_uuid }
            | RecorderCmd::DiscardEpisode { episode_uuid }
            | RecorderCmd::UploadEpisode { episode_uuid, .. } => episode_uuid,
            RecorderCmd::CalibrateXr { .. } => return false,
        };
        id == &status.episode_uuid
    }

    fn confirmed_by(&self, status: &RecorderStatus) -> bool {
        self.matches_episode(status)
            && match &self.command {
                RecorderCmd::StartEpisode { .. } => status.state == RecorderState::Recording,
                RecorderCmd::MarkStep { step_index, .. } => {
                    status.state == RecorderState::Recording
                        && i64::from(status.current_step_index) == i64::from(*step_index)
                }
                RecorderCmd::StopEpisode { .. } => matches!(
                    status.state,
                    RecorderState::ReviewReady | RecorderState::Error
                ),
                RecorderCmd::UploadEpisode { .. } => {
                    matches!(status.state, RecorderState::Uploaded | RecorderState::Error)
                }
                RecorderCmd::DiscardEpisode { .. } => status.state == RecorderState::Idle,
                RecorderCmd::CalibrateXr { .. } => false,
            }
    }

    fn can_preempt_with_stop(&self) -> bool {
        matches!(
            self.command,
            RecorderCmd::StartEpisode { .. } | RecorderCmd::MarkStep { .. }
        )
    }
}

impl ScreenModel {
    fn load_task(&mut self, task: CollectionTask, cloud_url: String, device_id: String) {
        self.session = Some(GuidedCollectionSession::new(
            &task.task_id,
            &task.dataset_id,
            task.atomic_steps.clone(),
        ));
        self.task = Some(task);
        self.cloud_url = cloud_url;
        self.device_id = device_id;
        self.recorder = None;
        self.step_started = None;
        self.local = false;
    }

    fn load_local_task(&mut self, task: CollectionTask, device_id: String) {
        self.load_task(task, String::new(), device_id);
        self.local = true;
    }

    /// Builds a local task from the robot's capabilities (cameras, model).
    fn create_local_task(
        &self,
        task_id: &str,
        steps: &str,
        device_id: &str,
    ) -> Result<CollectionTask, String> {
        let capabilities = self
            .capabilities
            .as_ref()
            .ok_or("Connect the robot first so its cameras are known")?;
        let labels: Vec<String> = steps
            .split(',')
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
            .collect();
        CollectionTask::local(
            task_id,
            device_id,
            &capabilities.model,
            capabilities.cameras.clone(),
            &labels,
        )
    }

    fn state(&self) -> GuidedState {
        self.session
            .as_ref()
            .map_or(GuidedState::Idle, GuidedCollectionSession::state)
    }

    fn has_unfinished_episode(&self) -> bool {
        !matches!(self.state(), GuidedState::Idle | GuidedState::Uploaded)
    }

    fn fresh_tracking(&self, now: Instant) -> Option<&TrackingStatus> {
        self.tracking
            .as_ref()
            .filter(|(_, received)| now.duration_since(*received) < Duration::from_secs(2))
            .map(|(tracking, _)| tracking)
    }

    fn ready_to_start(&self, now: Instant) -> bool {
        self.arp == ArpState::TeleopEnabled
            && !self.estopped
            && self.reset_until.is_none_or(|deadline| now >= deadline)
            && self.fresh_tracking(now).is_some_and(|tracking| {
                tracking.calibrated
                    && tracking.tracking_state == TrackingState::Ok
                    && matches!(
                        tracking.safety_state,
                        SafetyState::Active | SafetyState::Clamped
                    )
            })
            && self.robot_state_refusal(now).is_none()
    }

    /// The task's cameras; without a task, the robot's.
    fn live_cameras(&self) -> Vec<String> {
        match &self.task {
            Some(task) => task.camera_names.clone(),
            None => self
                .capabilities
                .as_ref()
                .map(|capabilities| capabilities.cameras.clone())
                .unwrap_or_default(),
        }
    }

    /// The dataset a local task's Save writes to on the robot; `None` for a Cloud task.
    fn local_dataset(&self) -> Option<&str> {
        self.task
            .as_ref()
            .filter(|_| self.local)
            .map(|task| task.dataset_id.as_str())
    }

    fn robot_label(&self) -> &str {
        self.capabilities
            .as_ref()
            .map_or("G1", |capabilities| capabilities.model.as_str())
    }

    fn verb_set(&self) -> VerbSet {
        self.capabilities
            .as_ref()
            .map_or(VerbSet::G1, RobotCapabilities::verb_set)
    }

    fn mode_choices(&self) -> Vec<(String, TeleopMode)> {
        match &self.capabilities {
            Some(capabilities) if capabilities.verb_set() == VerbSet::Generic => capabilities
                .teleop_modes
                .iter()
                .map(|mode| (mode.clone(), TeleopMode::Named(mode.clone())))
                .collect(),
            _ => vec![
                ("Simulation".into(), TeleopMode::LowcmdSim),
                ("G1 arm SDK".into(), TeleopMode::ArmSdk),
            ],
        }
    }

    fn teleop_mode(&self, index: usize) -> Result<TeleopMode, String> {
        self.mode_choices()
            .into_iter()
            .nth(index)
            .map(|(_, mode)| mode)
            .ok_or_else(|| "Select a teleop mode".into())
    }

    fn follow_gate(&self) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(|capabilities| capabilities.reports_follow_phase)
    }

    fn fresh_robot(&self, now: Instant) -> Option<&RobotStateMsg> {
        self.robot
            .as_ref()
            .filter(|(_, received)| now.saturating_duration_since(*received) < ROBOT_STATE_FRESH)
            .map(|(robot, _)| robot)
    }

    fn following(&self, now: Instant) -> bool {
        self.fresh_robot(now).is_some_and(|robot| {
            robot.gate_state == GateState::Teleop
                && robot.phase == GatePhase::Follow
                && matches!(robot.robot_state.as_deref(), Some("RUNNING" | "HOLDING"))
        })
    }

    /// Why the gate's `robot.state` refuses a Start, if it does. A fresh APPROACH or ESTOPPED
    /// refuses any robot; a robot reporting the phase must also be following.
    fn robot_state_refusal(&self, now: Instant) -> Option<&'static str> {
        let refusal = match self.fresh_robot(now) {
            Some(robot) if robot.gate_state == GateState::Estopped => {
                "The robot gate reports an E-stop. \
                 Confirm the robot is safe, then use Stand / Reset"
            }
            Some(robot) if robot.phase == GatePhase::Approach => {
                "The robot is still approaching the operator's pose (对位中). \
                 Wait for FOLLOW before recording"
            }
            _ if !self.follow_gate() || self.following(now) => return None,
            Some(_) => "The robot gate does not report FOLLOW yet. Wait for it before recording",
            None if self.robot.is_some() => {
                "The robot.state from the robot gate is stale (none in 2 s). Check the gate"
            }
            None => "No robot.state from the robot gate yet. Check that the gate is running",
        };
        Some(refusal)
    }

    fn phase_note(&self, now: Instant) -> &'static str {
        match self.fresh_robot(now).map(|robot| robot.phase) {
            Some(GatePhase::Approach) => " · Approaching (对位中)",
            Some(GatePhase::Follow) => " · Following",
            _ => "",
        }
    }

    /// The gate latched an E-stop on its own (lease, deadman or VR stop) while Studio held control.
    fn gate_latched(&self, now: Instant) -> bool {
        self.robot.as_ref().is_some_and(|(robot, received)| {
            now.saturating_duration_since(*received) < ROBOT_STATE_FRESH
                && robot.gate_state == GateState::Estopped
                && !self.estopped
                && matches!(self.arp, ArpState::LeaseHeld | ArpState::TeleopEnabled)
                && self
                    .control_settled_at
                    .is_none_or(|settled| *received > settled + GATE_STATE_SETTLE)
        })
    }

    fn latch_stop(&mut self) {
        self.estopped = true;
        self.reset_until = None;
    }

    /// The robot advertises `robot.teleop.handback`.
    fn supports_handback(&self) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(RobotCapabilities::supports_handback)
    }

    /// `robot.state` reports the pending Enable's own mode id granted, with the gate in TELEOP.
    fn enable_granted(&self, now: Instant) -> bool {
        let Some((mode_id, _)) = &self.pending_enable else {
            return false;
        };
        self.fresh_robot(now).is_some_and(|robot| {
            robot.gate_state == GateState::Teleop
                && robot.mode.granted.as_deref() == Some(mode_id.as_str())
        })
    }

    /// The robot driver's fault, from a fresh `robot.state`.
    fn robot_fault(&self, now: Instant) -> Option<&str> {
        self.fresh_robot(now)?.robot.as_ref()?.fault.as_deref()
    }

    /// The open recovery prompt the hint shows, from a fresh `robot.state`.
    fn shown_prompt(&self, now: Instant) -> Option<&str> {
        self.fresh_robot(now)?.recover_prompt()
    }

    fn prepare(&self, action: EpisodeAction, now: Instant) -> Result<PendingEpisode, String> {
        if self.estopped
            && matches!(
                action,
                EpisodeAction::Start(_) | EpisodeAction::Mark | EpisodeAction::Upload
            )
        {
            return Err(
                "E-stop is active. Confirm the robot is safe and use Stand / Reset to resume"
                    .into(),
            );
        }
        if matches!(action, EpisodeAction::Start(_)) && !self.ready_to_start(now) {
            return Err(self
                .robot_state_refusal(now)
                .unwrap_or(
                    "Finish the reset countdown, enable teleop and \
                     check XR calibration and tracking",
                )
                .into());
        }
        let mut session = self.session.clone().ok_or("Claim a Cloud task first")?;
        let command = match action {
            EpisodeAction::Start(abnormal) => session.start(&Uuid::new_v4().to_string(), abnormal),
            EpisodeAction::Mark => session.mark_step(capture_utc_ns()),
            EpisodeAction::Stop => session.stop(),
            EpisodeAction::Upload => session.upload(&self.cloud_url),
            EpisodeAction::Discard => session.discard(),
        }
        .map_err(|error| error.to_string())?;
        Ok(PendingEpisode { session, command })
    }

    fn commit(&mut self, pending: PendingEpisode, now: Instant) {
        match pending.command {
            RecorderCmd::StartEpisode { .. } => {
                self.recorder = None;
                self.step_started = Some(now);
            }
            RecorderCmd::MarkStep { .. } => self.step_started = Some(now),
            RecorderCmd::DiscardEpisode { .. } => {
                self.recorder = None;
                self.step_started = None;
            }
            _ => {}
        }
        self.session = Some(pending.session);
    }

    fn recorder_status(&mut self, status: RecorderStatus) {
        if let Some(session) = &mut self.session {
            if session.apply_status(&status) {
                self.recorder = Some(status);
            }
        }
    }
}

fn capture_utc_ns() -> u64 {
    // Markers share the recorder's camera capture timeline across machines.
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

enum CloudResponse {
    Tasks(Vec<CollectionTask>),
    Claimed(CollectionTask, String, String),
    Progress(CollectionTask),
}

pub struct OrchestrationPanel {
    root: WidgetRef,
    model: ScreenModel,
    tasks: Vec<CollectionTask>,
    selected: usize,
    camera: usize,
    scrub: f64,
    preview_dirty: bool,
    live: LiveThumbnails,
    live_view: Option<LiveView>,
    cloud_status: String,
    control_status: String,
    message: String,
    mode_labels: Vec<String>,
    cloud: Option<Receiver<Result<CloudResponse, String>>>,
    opening_link: Option<Receiver<Result<RecorderLink, String>>>,
    recorder: Option<RecorderLink>,
    sending: Option<Receiver<Result<(), String>>>,
    pending_episode: Option<PendingEpisode>,
    /// Episode UUID whose Skip gesture is waiting for its REVIEW_READY before the Discard.
    discard_after_review: Option<String>,
    abnormal_checked: bool,
    abandoned_start: Option<PendingEpisode>,
    upload_observed_at: Option<Instant>,
    upload_wait_abandoned: bool,
    control: Option<ControlLink>,
    control_busy: bool,
    command_sent_at: Option<Instant>,
    /// The recorder's newest status, for any episode, and when it arrived.
    last_recorder_status: Option<(RecorderStatus, Instant)>,
    /// This connection already brought a status that says something about Studio's episode.
    session_status_seen: bool,
    telemetry_stop: Option<Receiver<Result<(), String>>>,
    browser: Option<Receiver<Result<(), String>>>,
    /// The gate's newest refusals since the last Enable. One may arrive before the reply that
    /// names its mode id, so `settle_pending_enable` picks the pending Enable's own.
    enable_refusals: VecDeque<EnableRefused>,
    /// Withdraws sent for the pending Enable, and when the next may go.
    enable_withdraw: (u32, Option<Instant>),
    /// Return arm was clicked once: Confirm return arm sends it until this deadline.
    handback_confirm_until: Option<Instant>,
    /// The id the gate returned for this Studio's hand-back; only its progress is shown.
    handback_id: Option<String>,
    handback_progress: Option<HandbackReport>,
    /// The recovery prompt drawn before the pointer press that now holds the E-Stop button.
    estop_press: Option<String>,
    /// Why the last VR gesture was refused, and when.
    gesture_refusal: Option<(String, Instant)>,
}

impl OrchestrationPanel {
    pub fn new(vm: &mut ScriptVm) -> Self {
        let value =
            script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* OrchestrationPage{} });
        Self {
            root: WidgetRef::script_from_value(vm, value),
            model: ScreenModel::default(),
            tasks: Vec::new(),
            selected: 0,
            camera: 0,
            scrub: 1.0,
            preview_dirty: true,
            live: LiveThumbnails::default(),
            live_view: None,
            cloud_status: String::new(),
            control_status: String::new(),
            message: String::new(),
            mode_labels: Vec::new(),
            cloud: None,
            opening_link: None,
            recorder: None,
            sending: None,
            pending_episode: None,
            discard_after_review: None,
            abnormal_checked: false,
            abandoned_start: None,
            upload_observed_at: None,
            upload_wait_abandoned: false,
            control: None,
            control_busy: false,
            command_sent_at: None,
            last_recorder_status: None,
            session_status_seen: false,
            telemetry_stop: None,
            browser: None,
            enable_refusals: VecDeque::new(),
            enable_withdraw: (0, None),
            handback_confirm_until: None,
            handback_id: None,
            handback_progress: None,
            estop_press: None,
            gesture_refusal: None,
        }
    }

    fn read(&self, cx: &mut Cx, field: &[LiveId]) -> String {
        self.root.text_input(cx, field).text().trim().to_owned()
    }

    fn cloud_url(&self, cx: &mut Cx) -> String {
        let value = self.read(cx, ids!(cloud_url));
        if value.is_empty() {
            "http://localhost:8080".into()
        } else {
            value
        }
    }

    fn load_tasks(&mut self, cx: &mut Cx) -> Result<(), String> {
        let url = self.cloud_url(cx);
        let token = self.read(cx, ids!(cloud_token));
        let project = self.read(cx, ids!(project));
        self.cloud = Some(background("Cloud task list", move || {
            let client = CloudTaskClient::new(&url, &token).map_err(|e| e.to_string())?;
            client
                .list(&TaskFilters {
                    project: (!project.is_empty()).then_some(&project),
                    ..Default::default()
                })
                .map(|list| CloudResponse::Tasks(list.items))
                .map_err(|e| e.to_string())
        })?);
        self.cloud_status = "Loading Cloud tasks…".into();
        Ok(())
    }

    fn claim_task(&mut self, cx: &mut Cx) -> Result<(), String> {
        if self.cloud.is_some()
            || self.model.has_unfinished_episode()
            || self.pending_episode.is_some()
        {
            return Err("Finish the current task or episode request before switching tasks".into());
        }
        let task = self
            .tasks
            .get(self.selected)
            .ok_or("Select a Cloud task")?
            .clone();
        let device = self.read(cx, ids!(device_id));
        if device.is_empty() {
            return Err("Enter the device ID for this task".into());
        }
        if self
            .recorder
            .as_ref()
            .is_some_and(|link| link.device_id != device)
        {
            return Err("Disconnect telemetry before switching devices".into());
        }
        let url = self.cloud_url(cx);
        let token = self.read(cx, ids!(cloud_token));
        self.cloud = Some(background("Cloud task claim", move || {
            let client = CloudTaskClient::new(&url, &token).map_err(|e| e.to_string())?;
            let current = client.get(&task.task_id).map_err(|e| e.to_string())?;
            let task = if current.status == "IN_PROGRESS" {
                if current.device_id.as_deref() != Some(&device) {
                    return Err("This task is assigned to another device".into());
                }
                current
            } else {
                client
                    .claim(&current.task_id, &device, None)
                    .map_err(|e| e.to_string())?
            };
            Ok(CloudResponse::Claimed(
                task,
                client.base_url().into(),
                device,
            ))
        })?);
        self.cloud_status = "Opening Cloud task…".into();
        Ok(())
    }

    fn show_task_cameras(&mut self, cx: &mut Cx, task: &CollectionTask) {
        let mut cameras = vec!["All cameras".into()];
        cameras.extend(task.camera_names.iter().cloned());
        let dropdown = self.root.drop_down(cx, ids!(camera));
        dropdown.set_labels(cx, cameras);
        dropdown.set_selected_item(cx, 0);
        self.camera = 0;
        self.preview_dirty = true;
    }

    /// Creates a task on this machine, without Cloud, from the robot's capabilities.
    fn local_create(&mut self, cx: &mut Cx) -> Result<(), String> {
        if self.cloud.is_some()
            || self.model.has_unfinished_episode()
            || self.pending_episode.is_some()
        {
            return Err("Finish the current task or episode request before switching tasks".into());
        }
        let task_id = self.read(cx, ids!(local_task));
        let steps = self.read(cx, ids!(local_steps));
        let device = self.read(cx, ids!(device_id));
        let task = self.model.create_local_task(&task_id, &steps, &device)?;
        if self
            .recorder
            .as_ref()
            .is_some_and(|link| link.device_id != device)
        {
            return Err("Disconnect telemetry before switching devices".into());
        }
        self.cloud_status = format!("Local task {} on {device}", task.task_id);
        self.show_task_cameras(cx, &task);
        self.model.load_local_task(task, device);
        self.abandoned_start = None;
        self.upload_wait_abandoned = false;
        Ok(())
    }

    fn refresh_progress(&mut self, cx: &mut Cx) -> Result<(), String> {
        let Some(task) = &self.model.task else {
            return Ok(());
        };
        if self.cloud.is_some() {
            return Ok(());
        }
        let task_id = task.task_id.clone();
        let url = self.model.cloud_url.clone();
        let token = self.read(cx, ids!(cloud_token));
        self.cloud = Some(background("Cloud task progress", move || {
            let client = CloudTaskClient::new(&url, &token).map_err(|e| e.to_string())?;
            client
                .get(&task_id)
                .map(CloudResponse::Progress)
                .map_err(|e| e.to_string())
        })?);
        Ok(())
    }

    fn connect_telemetry(&mut self, cx: &mut Cx) -> Result<(), String> {
        let mut endpoint = self.read(cx, ids!(zenoh_endpoint));
        if endpoint.is_empty() {
            endpoint = "tcp/localhost:7447".into();
        }
        let mut device = self.read(cx, ids!(device_id));
        if !self.model.device_id.is_empty() {
            device = self.model.device_id.clone();
        }
        self.opening_link = Some(background("Zenoh recorder", move || {
            RecorderLink::open(&endpoint, device)
        })?);
        self.message = "Connecting to recorder telemetry…".into();
        Ok(())
    }

    fn connect_arp(&mut self, cx: &mut Cx) -> Result<(), String> {
        let link = self.recorder.as_ref().ok_or("Connect telemetry first")?;
        let mut endpoint = self.read(cx, ids!(gateway_url));
        if endpoint.is_empty() {
            endpoint = "ws://localhost:9000".into();
        }
        let token = self.read(cx, ids!(gateway_token));
        let robot_id = self.robot_id(cx, link);
        let client = ArpWsClient::new(&endpoint, &token, &robot_id, link.session())
            .map_err(|e| e.to_string())?;
        let control = ControlLink::start(client)?;
        self.recorder
            .as_mut()
            .ok_or("Connect telemetry first")?
            .watch_robot(&robot_id)?;
        self.control = Some(control);
        // A new connection says which robot this is; forget the previous one.
        self.model.capabilities = None;
        self.model.robot = None;
        self.control_request(ControlAction::Connect)
    }

    fn live_view_starting(&self) -> bool {
        self.live_view
            .as_ref()
            .is_some_and(|view| view.status() == LiveViewStatus::Starting)
    }

    /// Needs telemetry and the robot's capabilities; refused while a launch runs.
    fn can_open_live_view(&self) -> bool {
        self.recorder.is_some() && self.model.capabilities.is_some() && !self.live_view_starting()
    }

    fn live_view_config(&self, cx: &mut Cx) -> Result<LiveViewConfig, String> {
        let link = self.recorder.as_ref().ok_or("Connect telemetry first")?;
        let capabilities = self
            .model
            .capabilities
            .as_ref()
            .ok_or("Connect the robot first")?;
        Ok(LiveViewConfig {
            device_id: link.device_id.clone(),
            robot_id: self.robot_id(cx, link),
            joint_names: capabilities.joint_names.clone(),
            control_groups: capabilities.control_groups.clone(),
            cameras: self.model.live_cameras(),
        })
    }

    /// Opens the Rerun live view on its own subscriptions, replacing any
    /// earlier one; thumbnails and recording go on whatever it reports.
    fn open_live_view(&mut self, cx: &mut Cx) -> Result<(), String> {
        if self.live_view_starting() {
            return Err("The live view is already starting".into());
        }
        let config = self.live_view_config(cx)?;
        let session = self
            .recorder
            .as_ref()
            .ok_or("Connect telemetry first")?
            .session();
        if let Some(previous) = self.live_view.take() {
            previous.stop();
        }
        self.live_view = Some(LiveView::start(session, config));
        Ok(())
    }

    fn robot_id(&self, cx: &mut Cx, link: &RecorderLink) -> String {
        let configured = self.read(cx, ids!(robot_id));
        if configured.is_empty() {
            link.device_id.clone()
        } else {
            configured
        }
    }

    fn control_request(&mut self, action: ControlAction) -> Result<(), String> {
        let enables = matches!(action, ControlAction::Enable(_));
        let ends_handback = enables || matches!(action, ControlAction::Release);
        self.control
            .as_ref()
            .ok_or("Connect to the robot gateway first")?
            .request(action)?;
        if enables {
            self.enable_refusals.clear();
        }
        if ends_handback {
            self.forget_handback();
        }
        self.control_busy = true;
        self.control_status = "Waiting for the robot…".into();
        Ok(())
    }

    /// The hand-back is over or another robot answers: its progress says nothing any more.
    fn forget_handback(&mut self) {
        self.handback_id = None;
        self.handback_progress = None;
    }

    /// Studio's own stop (a gate latch it follows): never names a recovery prompt.
    fn emergency_stop(&mut self, cx: &mut Cx) -> Result<(), String> {
        self.stop_robot(cx, StopBy::Studio)
    }

    /// Follow the pointer on the E-Stop button, and stop the robot when it is clicked: once for
    /// one event, also when several pointers let go of the button in it.
    ///
    /// The stop names the recovery prompt only when the click began with a pointer press, a draw
    /// pass before that press had shown the hint for it (P0-C), and it is still the gate's
    /// current prompt. Every other click, every keyboard one, and every one Makepad missed, is the
    /// plain E-stop.
    fn estop_actions(&mut self, cx: &mut Cx, actions: &Actions) -> Option<Result<(), String>> {
        let uid = self.root.widget(cx, ids!(estop_press)).widget_uid();
        let mut pressed = None;
        let mut missed = false;
        for pointer in actions.filter_widget_actions_cast::<EstopPointer>(uid) {
            match pointer {
                EstopPointer::Pressed => self.estop_press = self.drawn_prompt(cx),
                EstopPointer::Clicked => pressed = self.estop_press.take(),
                EstopPointer::Ended => self.estop_press = None,
                EstopPointer::Missed => missed = true,
                EstopPointer::None => {}
            }
        }
        if !missed && !self.root.button(cx, ids!(estop)).clicked(actions) {
            return None;
        }
        let current = self
            .model
            .robot
            .as_ref()
            .and_then(|(robot, _)| robot.recover_prompt());
        let prompt = pressed.filter(|pressed| Some(pressed.as_str()) == current);
        Some(self.stop_robot(cx, StopBy::Operator(prompt)))
    }

    /// The recovery prompt the last draw pass showed.
    fn drawn_prompt(&self, cx: &Cx) -> Option<String> {
        self.root
            .widget(cx, ids!(recover_hint))
            .borrow::<RecoverHint>()
            .and_then(|hint| hint.drawn.clone())
    }

    fn stop_robot(&mut self, cx: &mut Cx, by: StopBy) -> Result<(), String> {
        self.model.latch_stop();
        self.handback_confirm_until = None;
        if self.model.arp != ArpState::Disconnected {
            self.model.arp = ArpState::Estopped;
        }
        let result = if let Some(control) = &self.control {
            match by {
                StopBy::Operator(prompt) => control.operator_stop(prompt),
                StopBy::Studio => control.stop(),
            }
            self.control_busy = true;
            self.control_status = "E-stop requested. Waiting for the robot to confirm…".into();
            Ok(())
        } else if let Some(link) = &self.recorder {
            link.emergency_stop(self.robot_id(cx, link)).map(|pending| {
                self.telemetry_stop = Some(pending);
                self.control_status = "Sending E-stop over Zenoh…".into();
            })
        } else {
            Err("The robot stop is unconfirmed. Connect telemetry or use the robot's E-stop".into())
        };
        let recorder = self.stop_episode_if_active();
        result.and(recorder)
    }

    fn apply_robot_state(&mut self, cx: &mut Cx, msg: RobotStateMsg, now: Instant) {
        // Only this Studio's hand-back id counts; another id's report is ignored.
        if let (Some(id), Some(report)) = (&self.handback_id, &msg.handback) {
            if &report.id == id {
                self.handback_progress = Some(report.clone());
            }
        }
        self.model.robot = Some((msg, now));
        if self.model.gate_latched(now) {
            self.follow_gate_latch(cx);
        }
    }

    fn apply_enable_refusal(&mut self, refusal: EnableRefused) {
        if self.enable_refusals.len() == 8 {
            self.enable_refusals.pop_front();
        }
        self.enable_refusals.push_back(refusal);
    }

    /// Settle the pending Enable with the robot control worker: granted, refused, or withdrawn
    /// after `ENABLE_GRANT_TIMEOUT`. Waits while another robot request is in flight. A withdraw
    /// that fails is retried later, then left to Stand / Reset or Release Control.
    fn settle_pending_enable(&mut self, now: Instant) {
        let Some((mode_id, since)) = self.model.pending_enable.clone() else {
            return;
        };
        if self.control_busy {
            return;
        }
        let refusal = self
            .enable_refusals
            .iter()
            .find(|refusal| refusal.mode_id == mode_id)
            .map(|refusal| refusal.reason.clone());
        let (tries, retry_at) = self.enable_withdraw;
        let action = if self.model.enable_granted(now) {
            ControlAction::ConfirmEnable(mode_id)
        } else if let Some(reason) = refusal {
            ControlAction::RefuseEnable { mode_id, reason }
        } else if now.saturating_duration_since(since) >= ENABLE_GRANT_TIMEOUT
            && tries < ENABLE_WITHDRAW_TRIES
            && retry_at.is_none_or(|at| now >= at)
        {
            ControlAction::CancelEnable(mode_id)
        } else {
            return;
        };
        let withdraws = matches!(action, ControlAction::CancelEnable(_));
        // A full request queue: settle on the next poll.
        if self.control_request(action).is_ok() && withdraws {
            self.enable_withdraw.0 += 1;
        }
    }

    /// Return arm may be sent: the lease held with teleop stopped and nothing pending, no E-stop,
    /// and a fresh `robot.state` with the arm in `arm_sdk` and its freeze not unconfirmed.
    fn can_handback(&self, now: Instant) -> bool {
        self.control.is_some()
            && !self.control_busy
            && self.model.supports_handback()
            && self.model.arp == ArpState::LeaseHeld
            && !self.model.estopped
            && self.model.pending_enable.is_none()
            && self.model.fresh_robot(now).is_some_and(|robot| {
                robot.gate_state == GateState::Leased
                    && robot.arm_mode.as_deref() == Some("arm_sdk")
                    && robot
                        .robot
                        .as_ref()
                        .is_none_or(|report| report.freeze.as_deref() != Some("unconfirmed"))
            })
    }

    /// Return arm: the first click asks for confirmation; only Confirm return arm within
    /// `HANDBACK_CONFIRM_WINDOW` sends the hand-back.
    fn return_arm(&mut self, now: Instant) -> Result<(), String> {
        let confirming = self.handback_confirm_until.take();
        if !self.can_handback(now) {
            return Err(
                "Return arm needs the lease with teleop stopped (Stand / Reset), \
                 no E-stop and the arm in arm_sdk"
                    .into(),
            );
        }
        match confirming {
            Some(deadline) if now < deadline => {
                self.control_request(ControlAction::Handback)?;
                self.forget_handback();
                Ok(())
            }
            _ => {
                self.handback_confirm_until = Some(now + HANDBACK_CONFIRM_WINDOW);
                Ok(())
            }
        }
    }

    /// The Return arm confirmation, unless it lapsed or Return arm is no longer possible.
    fn handback_confirming(&mut self, now: Instant) -> bool {
        if self
            .handback_confirm_until
            .is_some_and(|deadline| now >= deadline || !self.can_handback(now))
        {
            self.handback_confirm_until = None;
        }
        self.handback_confirm_until.is_some()
    }

    /// A task with a device fills in its Device ID read-only, with Change to edit it. One
    /// without a device clears an earlier task's, never text the operator typed.
    fn select_task(&mut self, cx: &mut Cx, selected: usize) {
        self.selected = selected;
        let Some(device) = self
            .tasks
            .get(selected)
            .and_then(|task| task.device_id.clone())
        else {
            let auto_filled = self
                .root
                .text_input(cx, ids!(device_id))
                .borrow()
                .is_some_and(|input| input.is_read_only());
            if auto_filled {
                self.clear_device_id(cx);
            }
            return;
        };
        let input = self.root.text_input(cx, ids!(device_id));
        input.set_text(cx, &device);
        if let Some(mut input) = input.borrow_mut() {
            input.set_is_read_only(cx, true);
        }
        self.root
            .button(cx, ids!(device_change))
            .set_visible(cx, true);
    }

    /// Change: clear the auto-filled Device ID and make it editable again.
    fn change_device_id(&mut self, cx: &mut Cx) {
        self.clear_device_id(cx);
        self.root.text_input(cx, ids!(device_id)).set_key_focus(cx);
    }

    fn clear_device_id(&mut self, cx: &mut Cx) {
        let input = self.root.text_input(cx, ids!(device_id));
        input.set_text(cx, "");
        if let Some(mut input) = input.borrow_mut() {
            input.set_is_read_only(cx, false);
        }
        self.root
            .button(cx, ids!(device_change))
            .set_visible(cx, false);
    }

    /// The gate already stopped the robot; latch Studio and stop the episode too.
    fn follow_gate_latch(&mut self, cx: &mut Cx) {
        self.message = match self.emergency_stop(cx) {
            Ok(()) => GATE_LATCH_MESSAGE.into(),
            Err(error) => format!("{GATE_LATCH_MESSAGE}. {error}"),
        };
    }

    fn can_disconnect(&self) -> bool {
        self.model.arp == ArpState::Estopped
            || (!self.model.has_unfinished_episode()
                && self.sending.is_none()
                && self.pending_episode.is_none()
                && !self.control_busy
                && matches!(self.model.arp, ArpState::Connected | ArpState::Disconnected))
            || (self.model.arp == ArpState::Disconnected && self.model.estopped)
    }

    /// Map a VR gesture to a recorder action (spec 7.6). Only `RECORD_TOGGLE`, `SKIP_EPISODE`
    /// and `DISCARD_EPISODE` count, and nothing is accepted while a command is unconfirmed.
    /// `received_ns` is the arrival on the clock of the event's `fired_ns`. An `Err` with a
    /// reason is shown; toggles without a `context` (older profiles) are ignored silently.
    fn gesture_command(
        &self,
        event: &XrGestureEvent,
        received_ns: Option<u64>,
        now: Instant,
    ) -> Result<GestureCommand, Option<String>> {
        let toggle = match event.gesture.as_str() {
            "RECORD_TOGGLE" => Some(true),
            "SKIP_EPISODE" => Some(false),
            "DISCARD_EPISODE" => None,
            _ => return Err(None),
        };
        let command = if self.sending.is_some() || self.pending_episode.is_some() {
            Err("a recorder command is still waiting for its confirmation".into())
        } else if let Some(toggle) = toggle {
            self.toggle_gesture(toggle, event.context.as_ref(), now)
        } else {
            self.discard_gesture(event, received_ns)
        };
        command.map_err(|reason| (toggle.is_none() || event.context.is_some()).then_some(reason))
    }

    /// The hold-to-discard: only the episode under review in Studio, as pressed, and fresh.
    fn discard_gesture(
        &self,
        event: &XrGestureEvent,
        received_ns: Option<u64>,
    ) -> Result<GestureCommand, String> {
        let episode = self
            .model
            .session
            .as_ref()
            .filter(|session| session.state() == GuidedState::ReviewReady)
            .map(GuidedCollectionSession::episode_uuid)
            .ok_or("no episode is under review")?;
        let context = event
            .context
            .as_ref()
            .ok_or("it does not name the episode it was pressed on")?;
        if context.recorder_state.as_deref() != Some("REVIEW_READY") {
            return Err("the recorder was not ready for review when it was pressed".into());
        }
        if context.episode_uuid.as_deref() != Some(episode) {
            return Err("it was pressed on another episode".into());
        }
        match (event.fired_ns, received_ns) {
            (Some(fired), Some(received))
                if received >= fired && received - fired <= DISCARD_MAX_AGE_NS =>
            {
                Ok(GestureCommand::Discard)
            }
            _ => Err("it arrived too late".into()),
        }
    }

    /// `RECORD_TOGGLE` (`toggle`) or `SKIP_EPISODE`. A `context` must still be what the recorder
    /// itself last reported; what the gesture then does comes from Studio's own session.
    fn toggle_gesture(
        &self,
        toggle: bool,
        context: Option<&GestureContext>,
        now: Instant,
    ) -> Result<GestureCommand, String> {
        let recorder = context
            .map(|context| self.pressed_recorder_state(context, now))
            .transpose()?;
        match (self.model.state(), toggle) {
            (GuidedState::Idle | GuidedState::Uploaded, true) => {
                if let Some(busy) = recorder.filter(|state| {
                    !matches!(
                        state,
                        RecorderState::Idle | RecorderState::Uploaded | RecorderState::Error
                    )
                }) {
                    return Err(format!("the recorder is busy ({})", recorder_wire(busy)));
                }
                if self.can_start(now) {
                    return Ok(GestureCommand::Start);
                }
                Err(self
                    .model
                    .robot_state_refusal(now)
                    .unwrap_or("enable teleop and check XR tracking before recording")
                    .into())
            }
            (GuidedState::Recording, true) => Ok(GestureCommand::Stop),
            (GuidedState::Recording, false) => Ok(GestureCommand::StopThenDiscard),
            (GuidedState::ReviewReady, true) => Ok(GestureCommand::Upload),
            (GuidedState::ReviewReady | GuidedState::Error, false) => Ok(GestureCommand::Discard),
            (state, _) => Err(format!(
                "nothing to do for it now ({})",
                state_label(state, self.model.local_dataset())
            )),
        }
    }

    /// The recorder state a gesture was pressed on, if the recorder still reports exactly that
    /// state and episode in a recent status.
    fn pressed_recorder_state(
        &self,
        context: &GestureContext,
        now: Instant,
    ) -> Result<RecorderState, String> {
        let status = self
            .last_recorder_status
            .as_ref()
            .filter(|(_, seen)| now.saturating_duration_since(*seen) <= RECORDER_STATUS_FRESH)
            .map(|(status, _)| status)
            .ok_or("no recent status from the recorder")?;
        let state = recorder_wire(status.state);
        let pressed = context.recorder_state.as_deref().unwrap_or("unknown");
        if pressed != state {
            return Err(format!(
                "it was pressed while the recorder was {pressed}, which is now {state}"
            ));
        }
        if context.episode_uuid.as_deref().unwrap_or_default() != status.episode_uuid {
            return Err("the recorder has moved to another episode since it was pressed".into());
        }
        Ok(status.state)
    }

    fn apply_gesture(
        &mut self,
        event: &XrGestureEvent,
        received_ns: Option<u64>,
        now: Instant,
    ) -> Result<(), String> {
        let command = match self.gesture_command(event, received_ns, now) {
            Ok(command) => command,
            Err(reason) => {
                // Its own line, so repeats neither pile up nor hide the recorder's message.
                if let Some(reason) = reason {
                    let text = format!("VR {} ignored: {reason}", event.gesture);
                    self.gesture_refusal = Some((text, now));
                }
                return Ok(());
            }
        };
        self.gesture_refusal = None;
        match command {
            GestureCommand::Start => {
                self.send_episode(EpisodeAction::Start(self.abnormal_checked), now)
            }
            GestureCommand::Stop => self.send_episode(EpisodeAction::Stop, now),
            GestureCommand::StopThenDiscard => {
                let uuid = self
                    .model
                    .session
                    .as_ref()
                    .map(|session| session.episode_uuid().to_owned());
                self.send_episode(EpisodeAction::Stop, now)?;
                self.discard_after_review = uuid;
                Ok(())
            }
            GestureCommand::Upload => self.send_episode(EpisodeAction::Upload, now),
            GestureCommand::Discard => self.send_episode(EpisodeAction::Discard, now),
        }
    }

    /// Send the Discard owed to a Skip once its own episode reaches REVIEW_READY, exactly once.
    fn settle_skipped_episode(&mut self, now: Instant) {
        let Some(uuid) = self.discard_after_review.as_deref() else {
            return;
        };
        if self.sending.is_some() || self.pending_episode.is_some() {
            return;
        }
        let Some(session) = self.model.session.as_ref() else {
            self.discard_after_review = None;
            return;
        };
        match (session.state(), session.episode_uuid() == uuid) {
            // The Stop is still in flight, or has been recorded but not yet reviewed.
            (GuidedState::Stopping, true) => {}
            (GuidedState::ReviewReady, true) => {
                self.discard_after_review = None;
                if let Err(error) = self.send_episode(EpisodeAction::Discard, now) {
                    self.message = error;
                }
            }
            // Stop never took effect, the episode errored (manual Discard remains), or moved on.
            _ => self.discard_after_review = None,
        }
    }

    fn can_start(&self, now: Instant) -> bool {
        self.cloud.is_none() && !self.control_busy && self.model.ready_to_start(now)
    }

    fn send_episode(&mut self, action: EpisodeAction, now: Instant) -> Result<(), String> {
        if matches!(action, EpisodeAction::Start(_)) && !self.can_start(now) {
            return Err(self
                .model
                .robot_state_refusal(now)
                .unwrap_or("Wait for Cloud and robot requests, then check teleop and XR tracking")
                .into());
        }
        if self.sending.is_some() || self.pending_episode.is_some() {
            return Err("A recorder command is already pending".into());
        }
        let pending = self.model.prepare(action, now)?;
        let link = self
            .recorder
            .as_ref()
            .filter(|link| link.device_id == self.model.device_id)
            .ok_or("Connect telemetry for the claimed device first")?;
        self.sending = Some(link.publish(pending.command.clone())?);
        self.abandoned_start = None;
        self.pending_episode = Some(pending);
        self.command_sent_at = Some(now);
        self.message = "Sending recorder command…".into();
        Ok(())
    }

    fn retry_recorder_command(&mut self, now: Instant) -> Result<(), String> {
        if !self.can_retry(now) {
            return Err("Wait for the recorder acknowledgement".into());
        }
        let pending = self
            .pending_episode
            .as_ref()
            .ok_or("No recorder command to retry")?;
        let link = self.recorder.as_ref().ok_or("Connect telemetry first")?;
        self.sending = Some(link.publish(pending.command.clone())?);
        self.command_sent_at = Some(now);
        self.message = "Retrying the recorder command…".into();
        Ok(())
    }

    fn can_retry(&self, now: Instant) -> bool {
        self.sending.is_none()
            && self.pending_episode.as_ref().is_some_and(|pending| {
                !self.model.estopped
                    || matches!(
                        pending.command,
                        RecorderCmd::StopEpisode { .. } | RecorderCmd::DiscardEpisode { .. }
                    )
            })
            && self.recorder_timeout(now).is_some()
    }

    fn recorder_timeout(&self, now: Instant) -> Option<String> {
        let sent = self.command_sent_at.or(self.upload_observed_at)?;
        if now.saturating_duration_since(sent) < RECORDER_ACK_TIMEOUT {
            return None;
        }
        let last_seen = self.last_recorder_status.as_ref().map_or_else(
            || "No recorder status received yet.".into(),
            |(_, seen)| {
                format!(
                    "Last recorder status {} s ago.",
                    now.saturating_duration_since(*seen).as_secs()
                )
            },
        );
        Some(format!(
            "The recorder has not acknowledged the request. {last_seen}"
        ))
    }

    fn abandon_recorder_wait(&mut self) {
        if let Some(start) = self
            .pending_episode
            .take()
            .filter(|pending| matches!(pending.command, RecorderCmd::StartEpisode { .. }))
        {
            self.abandoned_start = Some(start);
        }
        if let Some(session) = self.model.session.as_mut() {
            if session.state() == GuidedState::Uploading {
                session.abandon_upload_wait();
                self.upload_wait_abandoned = true;
            }
        }
        self.upload_observed_at = None;
        self.sending = None;
        self.command_sent_at = None;
        self.preview_dirty = true;
        self.message = "Stopped waiting. A command already sent may still take effect.".into();
    }

    fn can_stop_recording(&self) -> bool {
        self.pending_episode.as_ref().map_or(
            self.model.state() == GuidedState::Recording,
            PendingEpisode::can_preempt_with_stop,
        )
    }

    fn stop_episode_if_active(&mut self) -> Result<(), String> {
        if !self.can_stop_recording() {
            return Ok(());
        }
        let Some(pending) = self.pending_episode.as_ref() else {
            if self.sending.is_none() {
                return self.send_episode(EpisodeAction::Stop, Instant::now());
            }
            return Err("A recorder request is already pending".into());
        };
        let link = self.recorder.as_ref().ok_or("Connect telemetry first")?;
        let mut session = pending.session.clone();
        let command = session.stop().map_err(|error| error.to_string())?;
        self.sending = Some(link.publish_after(command.clone(), self.sending.take())?);
        self.pending_episode = Some(PendingEpisode { session, command });
        self.command_sent_at = Some(Instant::now());
        self.message = "Stopping recorder…".into();
        Ok(())
    }

    fn calibrate(&mut self, cx: &mut Cx, now: Instant) -> Result<(), String> {
        if self.sending.is_some() || self.pending_episode.is_some() {
            return Err("A recorder command is already pending".into());
        }
        let link = self.recorder.as_ref().ok_or("Connect telemetry first")?;
        let mut source_id = self.read(cx, ids!(source));
        if source_id.is_empty() {
            source_id = self
                .model
                .fresh_tracking(now)
                .map(|tracking| tracking.source_id.clone())
                .ok_or("Enter the XR source ID or wait for tracking telemetry")?;
        }
        self.sending = Some(link.publish(RecorderCmd::CalibrateXr { source_id })?);
        self.command_sent_at = Some(now);
        Ok(())
    }

    fn open_reviewer(&mut self) -> Result<(), String> {
        let task = self.model.task.as_ref().ok_or("Claim a Cloud task first")?;
        let url = build_reviewer_url(&self.model.cloud_url, &task.dataset_id);
        if url.is_empty() {
            return Err("Check the Cloud URL before opening the reviewer".into());
        }
        self.browser = Some(background("Cloud reviewer", move || {
            let mut launcher = if cfg!(target_os = "windows") {
                let mut command = Command::new("rundll32");
                command.arg("url.dll,FileProtocolHandler");
                command
            } else {
                Command::new(if cfg!(target_os = "macos") {
                    "open"
                } else {
                    "xdg-open"
                })
            };
            let status = launcher
                .arg(url)
                .status()
                .map_err(|_| "Could not open the system browser")?;
            if status.success() {
                Ok(())
            } else {
                Err("Could not open the Cloud reviewer in the system browser".into())
            }
        })?);
        Ok(())
    }

    fn poll_cloud(&mut self, cx: &mut Cx) {
        let Some(result) = poll(&mut self.cloud) else {
            return;
        };
        match result {
            Ok(CloudResponse::Tasks(tasks)) => {
                let old = self.tasks.get(self.selected).map(|task| &task.task_id);
                self.selected = tasks
                    .iter()
                    .position(|task| Some(&task.task_id) == old)
                    .unwrap_or(0);
                let mut labels = tasks
                    .iter()
                    .map(|task| format!("{} · {} · {}", task.scene, task.status, task.task_id))
                    .collect::<Vec<_>>();
                if labels.is_empty() {
                    labels.push("No tasks".into());
                }
                let dropdown = self.root.drop_down(cx, ids!(task_picker));
                dropdown.set_labels(cx, labels);
                dropdown.set_selected_item(cx, self.selected);
                self.tasks = tasks;
                self.cloud_status = format!("{} Cloud tasks", self.tasks.len());
            }
            Ok(CloudResponse::Claimed(task, url, device)) => {
                self.cloud_status = format!("Task {} is assigned to {device}", task.task_id);
                self.show_task_cameras(cx, &task);
                self.model.load_task(task, url, device);
                self.abandoned_start = None;
                self.upload_wait_abandoned = false;
            }
            Ok(CloudResponse::Progress(task)) => {
                if let Some(current) = &mut self.model.task {
                    if current.task_id == task.task_id {
                        current.completed_episodes = task.completed_episodes;
                        current.target_episodes = task.target_episodes;
                        current.status = task.status;
                        self.cloud_status = "Cloud progress refreshed".into();
                    }
                }
            }
            Err(error) => self.cloud_status = error,
        }
    }

    fn poll_arp(&mut self, now: Instant) -> bool {
        let mut newly_estopped = false;
        for _ in 0..8 {
            let Some(control) = &self.control else {
                break;
            };
            match control.updates.try_recv() {
                Ok(update) => {
                    if update.generation != control.generation() {
                        continue;
                    }
                    newly_estopped |= self.apply_control_update(update, now);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.control = None;
                    self.model.arp = ArpState::Disconnected;
                    self.control_busy = false;
                    self.control_status =
                        "Robot control worker disconnected. Reconnect to continue".into();
                    break;
                }
            }
        }
        newly_estopped
    }

    /// Apply one current-generation result of the robot control worker; true if it newly
    /// E-stopped. A completed action settles the gate state; one that opened the link (a
    /// `Connect`, or a `Claim` that reconnected) brings the advert of the robot that answered.
    fn apply_control_update(&mut self, update: ControlUpdate, now: Instant) -> bool {
        self.control_busy = update.stopping;
        let newly_estopped = update.state == ArpState::Estopped && !self.model.estopped;
        self.model.arp = update.state;
        if update.state == ArpState::Estopped {
            self.model.latch_stop();
        }
        if update.connected {
            self.model.capabilities = update.capabilities;
        }
        // The worker's pending Enable is the one Studio settles; its timer starts when first seen.
        self.model.pending_enable = match (update.pending_enable, self.model.pending_enable.take())
        {
            (Some(mode_id), Some(known)) if known.0 == mode_id => Some(known),
            (Some(mode_id), _) => Some((mode_id, now)),
            (None, _) => None,
        };
        if self.model.pending_enable.is_none() {
            self.enable_withdraw = (0, None);
        } else if matches!(update.action, Some(ControlAction::CancelEnable(_))) {
            self.enable_withdraw.1 = Some(now + ENABLE_WITHDRAW_RETRY);
        }
        if update.connected {
            self.forget_handback();
        }
        if let Some(started) = update.handback {
            self.handback_id = started.handback_id;
            self.handback_progress = None;
        }
        let in_fault = self.model.robot_fault(now).is_some()
            || self
                .model
                .fresh_robot(now)
                .is_some_and(|robot| robot.robot_state.as_deref() == Some("FAULT"));
        let note = match (&update.result, &update.action) {
            (Ok(()), _) if self.model.pending_enable.is_some() => Some("Arm mode pending…".into()),
            (Ok(()), Some(ControlAction::RefuseEnable { reason, .. })) => {
                Some(format!("Arm mode refused ({reason})"))
            }
            (Ok(()), Some(ControlAction::CancelEnable(_))) => Some("Arm mode timed out".into()),
            (Err(error), Some(ControlAction::CancelEnable(_)))
                if self.enable_withdraw.0 >= ENABLE_WITHDRAW_TRIES =>
            {
                Some(format!(
                    "Arm mode timed out and could not be withdrawn. {error}. \
                     Use Stand / Reset or Release Control"
                ))
            }
            (Err(error), Some(ControlAction::CancelEnable(_))) => {
                Some(format!("Arm mode timed out. {error}"))
            }
            (Ok(()), Some(ControlAction::Handback)) => Some(if self.handback_id.is_some() {
                "Returning the arm to the robot's controller…".into()
            } else {
                "The arm is already with the robot's controller".into()
            }),
            // A reconfirm Stop in FAULT: latched, but ESTOPPED follows only once the robot
            // re-confirms. Expected, not a lost link; the hint stays while the gate shows it.
            (Err(_), _) if update.stop_unconfirmed && in_fault && !update.stopping => Some(
                "Stop sent. The robot is in a fault and has not confirmed the E-stop yet".into(),
            ),
            _ => None,
        };
        self.control_status = match update.result {
            Ok(()) => {
                if update.action.is_some() {
                    self.model.control_settled_at = Some(now);
                }
                if matches!(update.action, Some(ControlAction::Reset))
                    && update.state == ArpState::LeaseHeld
                {
                    self.model.estopped = false;
                    let seconds = self
                        .model
                        .task
                        .as_ref()
                        .map_or(5, |task| task.reset_countdown_sec);
                    self.model.reset_until = Some(now + Duration::from_secs(u64::from(seconds)));
                }
                if matches!(update.action, Some(ControlAction::Release)) {
                    self.model.reset_until = None;
                }
                format!("{} · {}", self.model.robot_label(), arp_label(update.state))
            }
            Err(error) if update.state == ArpState::Estopped && !update.stopping => {
                match update.action {
                    Some(ControlAction::Estop) | None => format!(
                        "E-stop confirmation incomplete. Check the robot and gateway. {error}"
                    ),
                    // E.g. a Stand / Reset that did not get through: retrying it is safe.
                    Some(_) => format!("Emergency stop still active. {error}"),
                }
            }
            Err(error) => error,
        };
        if let Some(note) = note {
            self.control_status = note;
        }
        newly_estopped
    }

    fn poll_io(&mut self, cx: &mut Cx, now: Instant) {
        self.poll_cloud(cx);
        let newly_estopped = self.poll_arp(now);
        if let Some(result) = poll(&mut self.telemetry_stop) {
            self.control_status = result.map_or_else(
                |error| format!("Could not send the robot E-stop. {error}"),
                |()| "E-stop sent over Zenoh. Confirm the robot is stopped.".into(),
            );
        }
        if let Some(result) = poll(&mut self.opening_link) {
            match result {
                Ok(link) => {
                    self.message = format!("Telemetry connected for {}", link.device_id);
                    self.recorder = Some(link);
                }
                Err(error) => self.message = error,
            }
        }
        if let Some(result) = poll(&mut self.sending) {
            match result {
                Ok(()) if self.pending_episode.is_some() => {
                    self.message = "Waiting for recorder confirmation…".into();
                }
                Ok(()) => {
                    self.command_sent_at = None;
                    self.message =
                        "Calibration requested. Watch the XR status for confirmation".into()
                }
                Err(error) => {
                    self.pending_episode = None;
                    self.command_sent_at = None;
                    self.message = error;
                }
            }
        }
        if let Some(Err(error)) = poll(&mut self.browser) {
            self.message = error;
        }

        let before = self.model.state();
        let mut tracking_estopped = false;
        if let Some(link) = &self.recorder {
            if let Some(tracking) = link.tracking() {
                tracking_estopped = tracking.safety_state == SafetyState::Estopped
                    && self.model.arp == ArpState::TeleopEnabled
                    && !self.model.estopped;
                self.model.tracking = Some((tracking, now));
            }
            // Drain frames ahead of REVIEW_READY to retain the end of the take.
            self.live.set_cameras(&self.model.live_cameras());
            for frame in link.previews() {
                self.live.push(&frame.camera, &frame.jpeg, now);
                let session = self
                    .pending_episode
                    .as_mut()
                    .map(|pending| &mut pending.session)
                    .or(self.model.session.as_mut());
                if let Some(session) = session {
                    session.push_preview(frame);
                }
            }
        }
        if tracking_estopped {
            // The VR stop gesture: the gate latches on the same gesture.
            self.follow_gate_latch(cx);
        } else if newly_estopped {
            if let Err(error) = self.stop_episode_if_active() {
                self.message = error;
            }
        }
        if let Some(robot) = self.recorder.as_ref().and_then(RecorderLink::robot_state) {
            self.apply_robot_state(cx, robot, now);
        }
        let refusals = self
            .recorder
            .as_ref()
            .map(RecorderLink::enable_refusals)
            .unwrap_or_default();
        for refusal in refusals {
            self.apply_enable_refusal(refusal);
        }
        self.settle_pending_enable(now);
        let statuses = self
            .recorder
            .as_ref()
            .into_iter()
            .flat_map(RecorderLink::statuses)
            .collect::<Vec<_>>();
        for status in statuses {
            self.apply_recorder_status(status, now);
        }
        self.settle_skipped_episode(now);
        self.abnormal_checked = self.root.check_box(cx, ids!(abnormal)).active(cx);
        let gestures = self
            .recorder
            .as_ref()
            .map(RecorderLink::gestures)
            .unwrap_or_default();
        for ArrivedGesture {
            event,
            received,
            received_ns,
        } in gestures
        {
            if now.saturating_duration_since(received) > GESTURE_MAX_AGE {
                continue;
            }
            if let Err(error) = self.apply_gesture(&event, received_ns, now) {
                self.message = error;
            }
        }

        self.on_state_change(cx, before);
    }

    /// Reacts to a guided-state transition; local tasks have no Cloud progress to refresh.
    fn on_state_change(&mut self, cx: &mut Cx, before: GuidedState) {
        if self.model.state() != before {
            self.preview_dirty = true;
            if self.model.state() == GuidedState::ReviewReady {
                self.scrub = 1.0;
                self.root.slider(cx, ids!(scrub)).set_value(cx, self.scrub);
            }
            if self.model.state() == GuidedState::Uploaded && !self.model.local {
                if let Err(error) = self.refresh_progress(cx) {
                    self.cloud_status = error;
                }
            }
        }
    }

    /// `status` is about the episode Studio holds or has a command pending for. Without one,
    /// any status is all there is to know.
    fn concerns_session(&self, status: &RecorderStatus) -> bool {
        let episode = self
            .model
            .session
            .as_ref()
            .map_or("", GuidedCollectionSession::episode_uuid);
        match &self.pending_episode {
            Some(pending) if pending.matches_episode(status) => true,
            pending => episode == status.episode_uuid || (episode.is_empty() && pending.is_none()),
        }
    }

    fn apply_recorder_status(&mut self, status: RecorderStatus, now: Instant) {
        self.last_recorder_status = Some((status.clone(), now));
        // A repeat only says the recorder is still there. The first status about Studio's episode
        // after a start or a reconnect counts either way: the change itself may have been missed.
        if status.repeat && self.session_status_seen {
            return;
        }
        self.session_status_seen |= self.concerns_session(&status);
        if let Some(pending) = &self.pending_episode {
            if pending.confirmed_by(&status) {
                if let Some(pending) = self.pending_episode.take() {
                    if matches!(pending.command, RecorderCmd::StartEpisode { .. }) {
                        self.upload_wait_abandoned = false;
                    }
                    self.model.commit(pending, now);
                }
                self.sending = None;
                self.command_sent_at = None;
                self.message.clear();
                self.preview_dirty = true;
            } else if pending.matches_episode(&status) {
                if let Some(error) = &status.error {
                    self.pending_episode = None;
                    self.sending = None;
                    self.command_sent_at = None;
                    self.message = format!("Recorder rejected the request. {error}");
                } else if status.state == RecorderState::Uploading {
                    self.message = if self.model.local {
                        "Saving locally…"
                    } else {
                        "Uploading from the robot…"
                    }
                    .into();
                    // Keep the committed review state available if upload never finishes.
                    return;
                }
            }
        } else if self
            .abandoned_start
            .as_ref()
            .is_some_and(|start| start.confirmed_by(&status))
        {
            if let Some(start) = self.abandoned_start.take() {
                self.model.commit(start, now);
                self.upload_wait_abandoned = false;
                self.message =
                    "The recorder started the episode after the wait was abandoned.".into();
            }
        }
        if self.upload_wait_abandoned && status.state == RecorderState::Uploading {
            return;
        }
        let before = self.model.state();
        if status.state == RecorderState::Error && before == GuidedState::ReviewReady {
            if let Some(failed) = self.model.recorder.as_mut().filter(|failed| {
                failed.state == status.state && failed.episode_uuid == status.episode_uuid
            }) {
                // The failed upload already went back to review: only the reason may be new.
                if status.error.is_some() {
                    *failed = status;
                }
                return;
            }
        }
        self.model.recorder_status(status);
        if self.model.state() == GuidedState::Uploading {
            self.upload_observed_at.get_or_insert(now);
        } else if before == GuidedState::Uploading {
            self.upload_observed_at = None;
        }
    }

    fn render_preview(&mut self, cx: &mut Cx) {
        if !self.preview_dirty {
            return;
        }
        self.preview_dirty = false;
        let image = self.root.image(cx, ids!(preview));
        let label = self.root.label(cx, ids!(frame_count));
        let Some(session) = &self.model.session else {
            return;
        };
        let ring = session.preview();
        let selected_camera = self.model.task.as_ref().and_then(|task| {
            self.camera
                .checked_sub(1)
                .and_then(|index| task.camera_names.get(index))
        });
        let frames = (0..ring.len())
            .filter_map(|index| ring.get(index))
            .filter(|frame| selected_camera.is_none_or(|camera| camera == &frame.camera))
            .collect::<Vec<_>>();
        if !matches!(
            self.model.state(),
            GuidedState::ReviewReady
                | GuidedState::Uploading
                | GuidedState::Uploaded
                | GuidedState::Error
        ) || frames.is_empty()
        {
            image.set_texture(cx, None);
            image.set_visible(cx, false);
            label.set_text(cx, "No preview frames");
            return;
        }
        let index = (self.scrub.clamp(0.0, 1.0) * (frames.len() - 1) as f64).round() as usize;
        let frame = frames[index];
        let shown = image.load_jpg_from_data(cx, &frame.jpeg).is_ok();
        image.set_visible(cx, shown);
        if shown {
            label.set_text(
                cx,
                &format!("{} · {}/{}", frame.camera, index + 1, frames.len()),
            );
            image.redraw(cx);
        } else {
            label.set_text(cx, "Could not decode preview frame");
        }
    }

    fn render(&mut self, cx: &mut Cx, now: Instant) {
        self.root
            .label(cx, ids!(cloud_status))
            .set_text(cx, &self.cloud_status);
        let (progress, task_summary) = self.model.task.as_ref().map_or(
            (0.0, "Select and claim a task to begin".to_string()),
            |task| {
                if let Some(dataset) = self.model.local_dataset() {
                    // Saves are not counted locally, so a local task shows no episode count.
                    return (0.0, format!("Local dataset {dataset}"));
                }
                let fraction =
                    f64::from(task.completed_episodes) / f64::from(task.target_episodes.max(1));
                (
                    fraction,
                    format!(
                        "{}/{} episodes · {}\n{}",
                        task.completed_episodes,
                        task.target_episodes,
                        task.scene,
                        task.initial_state_desc
                    ),
                )
            },
        );
        self.root
            .progress_bar(cx, ids!(task_progress))
            .set_value(cx, progress);
        self.root
            .label(cx, ids!(task_summary))
            .set_text(cx, &task_summary);
        // Generic until a connection says which robot this is.
        let robot = if self.model.arp == ArpState::Disconnected {
            "Robot"
        } else {
            self.model.robot_label()
        };
        self.root
            .label(cx, ids!(control_title))
            .set_text(cx, &format!("{robot} Control & XR"));
        self.root
            .button(cx, ids!(arp_connect))
            .set_text(cx, &format!("Connect {robot}"));
        self.root.label(cx, ids!(control_status)).set_text(
            cx,
            &format!("{}{}", self.control_status, self.model.phase_note(now)),
        );
        self.render_robot_notes(cx, now);
        let modes = self
            .model
            .mode_choices()
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>();
        if modes != self.mode_labels {
            let dropdown = self.root.drop_down(cx, ids!(mode));
            dropdown.set_labels(cx, modes.clone());
            dropdown.set_selected_item(cx, 0);
            self.mode_labels = modes;
        }
        self.root
            .label(cx, ids!(message))
            .set_text(cx, &self.message);
        let tracking = self.model.fresh_tracking(now);
        let (color, tracking_text) = tracking.map_or_else(
            || {
                (
                    vec4(0.51, 0.51, 0.55, 1.0),
                    if self.model.tracking.is_some() {
                        "XR telemetry stale".into()
                    } else {
                        "Waiting for XR tracking".into()
                    },
                )
            },
            |tracking| {
                let color = match (
                    tracking.tracking_state,
                    tracking.safety_state,
                    tracking.calibrated,
                ) {
                    (TrackingState::Ok, SafetyState::Active, true) => vec4(0.13, 0.72, 0.42, 1.0),
                    (TrackingState::Lost, _, _)
                    | (
                        _,
                        SafetyState::FrozenLost
                        | SafetyState::FrozenTimeout
                        | SafetyState::Estopped,
                        _,
                    ) => vec4(0.91, 0.23, 0.29, 1.0),
                    _ => vec4(0.87, 0.60, 0.15, 1.0),
                };
                let calibrated = if tracking.calibrated {
                    format!("Calibrated ({})", tracking.calibration_id)
                } else {
                    "Calibration required".into()
                };
                (
                    color,
                    format!(
                        "{} · {:?} · {:?} · {calibrated}",
                        tracking.source_id, tracking.tracking_state, tracking.safety_state
                    ),
                )
            },
        );
        self.root
            .label(cx, ids!(tracking_text))
            .set_text(cx, &tracking_text);
        let mut lamp = self.root.view(cx, ids!(tracking_lamp));
        script_apply_eval!(cx, lamp, { draw_bg +:{ color: #(color) } });

        let state = self.model.state();
        let state_text = state_label(state, self.model.local_dataset());
        let step_text =
            if let Some(deadline) = self.model.reset_until.filter(|deadline| *deadline > now) {
                format!(
                    "Reset countdown · {:.0} s",
                    deadline.duration_since(now).as_secs_f64().ceil()
                )
            } else if state == GuidedState::Recording {
                self.model
                    .session
                    .as_ref()
                    .and_then(GuidedCollectionSession::active_step)
                    .map_or_else(
                        || "Recording · stop when finished".into(),
                        |step| {
                            let elapsed = self
                                .model
                                .step_started
                                .map_or(0.0, |start| now.duration_since(start).as_secs_f64());
                            format!(
                                "{} · {:.0} s remaining",
                                step.display,
                                (step.expected_sec - elapsed).max(0.0).ceil()
                            )
                        },
                    )
            } else {
                state_text.clone()
            };
        self.root.label(cx, ids!(step)).set_text(cx, &step_text);
        let steps = self.model.task.as_ref().map_or_else(String::new, |task| {
            let marked = self
                .model
                .session
                .as_ref()
                .map_or(0, GuidedCollectionSession::marked_steps);
            task.atomic_steps
                .iter()
                .enumerate()
                .map(|(index, step)| {
                    let prefix = if index < marked {
                        "✓"
                    } else if index == marked && state == GuidedState::Recording {
                        "▶"
                    } else {
                        "·"
                    };
                    format!("{prefix} {}", step.display)
                })
                .collect::<Vec<_>>()
                .join("     ")
        });
        self.root.label(cx, ids!(step_list)).set_text(cx, &steps);
        let status = self.model.recorder.as_ref().map_or_else(
            || {
                if state == GuidedState::Recording {
                    "Waiting for recorder status".into()
                } else {
                    state_text.clone()
                }
            },
            |status| {
                format!(
                    "{} · {} frames · {:.1} ms max skew · {} dropped{}",
                    state_text,
                    status.frame_count,
                    status.max_skew_ms,
                    status.dropped_frames,
                    status
                        .error
                        .as_ref()
                        .map(|error| format!(" · {error}"))
                        .unwrap_or_default()
                )
            },
        );
        self.root
            .label(cx, ids!(recorder_status))
            .set_text(cx, &status);
        let refusal = self
            .gesture_refusal
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at) < GESTURE_REFUSAL_SHOWN)
            .map(|(text, _)| text.as_str());
        let refusal_label = self.root.label(cx, ids!(gesture_refusal));
        refusal_label.set_visible(cx, refusal.is_some());
        refusal_label.set_text(cx, refusal.unwrap_or_default());
        let live_view = self
            .live_view
            .as_ref()
            .map(|view| view.status().to_string())
            .unwrap_or_default();
        self.root
            .label(cx, ids!(live_view_status))
            .set_text(cx, &live_view);

        let link = self.recorder.is_some();
        let linked_task = self
            .recorder
            .as_ref()
            .is_some_and(|link| link.device_id == self.model.device_id);
        let ready = linked_task && self.sending.is_none() && self.pending_episode.is_none();
        let local_control = !self.control_busy;
        let estopped = self.model.estopped;
        let can_release = local_control
            && self.control.is_some()
            && !matches!(self.model.arp, ArpState::Disconnected | ArpState::Connected)
            && !matches!(state, GuidedState::Recording | GuidedState::Stopping);
        self.root
            .label(cx, ids!(release_warning))
            .set_visible(cx, can_release && self.model.verb_set() == VerbSet::G1);
        let timeout = self.recorder_timeout(now);
        let timeout_banner = self.root.label(cx, ids!(recorder_timeout));
        timeout_banner.set_visible(cx, timeout.is_some());
        timeout_banner.set_text(cx, timeout.as_deref().unwrap_or_default());
        let can_reset = local_control
            && matches!(
                self.model.arp,
                ArpState::LeaseHeld | ArpState::TeleopEnabled
            );
        for (path, enabled) in [
            (ids!(load) as &[LiveId], self.cloud.is_none()),
            (
                ids!(claim),
                self.cloud.is_none()
                    && !self.tasks.is_empty()
                    && !self.model.has_unfinished_episode()
                    && self.pending_episode.is_none(),
            ),
            (ids!(link), !link && self.opening_link.is_none()),
            (ids!(unlink), link && self.can_disconnect()),
            (
                ids!(arp_connect),
                link && local_control && self.model.arp == ArpState::Disconnected,
            ),
            (
                ids!(lease),
                local_control
                    && (self.model.arp == ArpState::Connected
                        // The gateway closed the link; Claim reconnects.
                        || (self.model.arp == ArpState::Disconnected && self.control.is_some())),
            ),
            (
                ids!(reset),
                (can_reset || (local_control && self.model.arp == ArpState::Estopped))
                    && !matches!(state, GuidedState::Recording | GuidedState::Stopping),
            ),
            (
                ids!(enable),
                can_reset
                    && self.model.arp == ArpState::LeaseHeld
                    && !estopped
                    && self.model.pending_enable.is_none()
                    && self
                        .model
                        .reset_until
                        .is_some_and(|deadline| now >= deadline),
            ),
            (ids!(release), can_release),
            (ids!(handback), self.can_handback(now)),
            (ids!(estop), self.control.is_some() || link),
            (
                ids!(calibrate),
                link && self.sending.is_none()
                    && self.pending_episode.is_none()
                    && !matches!(state, GuidedState::Recording | GuidedState::Stopping),
            ),
            (
                ids!(start),
                ready
                    && self.can_start(now)
                    && matches!(state, GuidedState::Idle | GuidedState::Uploaded),
            ),
            (
                ids!(mark),
                ready
                    && !estopped
                    && state == GuidedState::Recording
                    && self
                        .model
                        .session
                        .as_ref()
                        .is_some_and(|session| session.next_step().is_some()),
            ),
            (ids!(stop), linked_task && self.can_stop_recording()),
            (ids!(retry), linked_task && self.can_retry(now)),
            (
                ids!(abandon),
                self.command_sent_at.is_some() || self.upload_observed_at.is_some(),
            ),
            (
                ids!(upload),
                ready && !estopped && state == GuidedState::ReviewReady,
            ),
            (
                ids!(discard),
                ready && matches!(state, GuidedState::ReviewReady | GuidedState::Error),
            ),
            (
                ids!(review),
                self.model.task.is_some() && !self.model.local && self.browser.is_none(),
            ),
            (ids!(live_view), self.can_open_live_view()),
        ] {
            self.root.button(cx, path).set_enabled(cx, enabled);
        }
        self.root.button(cx, ids!(upload)).set_text(
            cx,
            if self.model.local {
                "Save"
            } else {
                "Keep & Upload"
            },
        );
        self.render_preview(cx);
        self.render_thumbnails(cx, now);
    }

    /// Return arm, its progress, the robot's fault and the recovery hint. Studio never stops
    /// the robot on its own here: the hint asks the operator to.
    fn render_robot_notes(&mut self, cx: &mut Cx, now: Instant) {
        let confirming = self.handback_confirming(now);
        let handback = self.root.button(cx, ids!(handback));
        handback.set_visible(cx, self.model.supports_handback());
        handback.set_text(
            cx,
            if confirming {
                "Confirm return arm"
            } else {
                "Return arm"
            },
        );
        let progress = self.handback_progress.as_ref().map(|report| {
            let reason = report
                .reason
                .as_ref()
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            format!("Return arm: {}{reason}", report.status)
        });
        let arm_status = self.root.label(cx, ids!(arm_status));
        arm_status.set_visible(cx, progress.is_some());
        arm_status.set_text(cx, progress.as_deref().unwrap_or_default());
        let fault = self
            .model
            .robot_fault(now)
            .map(|fault| format!("Robot fault: {fault}"));
        let fault_label = self.root.label(cx, ids!(robot_fault));
        fault_label.set_visible(cx, fault.is_some());
        fault_label.set_text(cx, fault.as_deref().unwrap_or_default());
        let prompt = self.model.shown_prompt(now).map(str::to_owned);
        let hint = self.root.widget(cx, ids!(recover_hint));
        if let Some(mut hint) = hint.borrow_mut::<RecoverHint>() {
            hint.show(cx, prompt.as_deref());
        }
        hint.set_visible(cx, prompt.is_some());
        self.root
            .label(cx, ids!(recover_hint_text))
            .set_text(cx, RECOVER_HINT);
    }

    fn render_thumbnails(&mut self, cx: &mut Cx, now: Instant) {
        const IMAGES: [&[LiveId]; THUMB_SLOTS] =
            [ids!(thumb0), ids!(thumb1), ids!(thumb2), ids!(thumb3)];
        const LABELS: [&[LiveId]; THUMB_SLOTS] = [
            ids!(thumb_label0),
            ids!(thumb_label1),
            ids!(thumb_label2),
            ids!(thumb_label3),
        ];
        for slot in 0..THUMB_SLOTS {
            let image = self.root.image(cx, IMAGES[slot]);
            let label = self.root.label(cx, LABELS[slot]);
            let Some(camera) = self.live.cameras().get(slot).cloned() else {
                image.set_visible(cx, false);
                label.set_text(cx, "");
                continue;
            };
            if let Some((_, jpeg)) = self.live.take_dirty(slot) {
                let shown = image.load_jpg_from_data(cx, &jpeg).is_ok();
                image.set_visible(cx, shown);
                image.redraw(cx);
            }
            label.set_text(
                cx,
                &format!("{camera} · {:.1} Hz", self.live.rate_hz(&camera, now)),
            );
        }
    }

    fn action(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        now: Instant,
    ) -> Option<Result<(), String>> {
        if let Some(stopped) = self.estop_actions(cx, actions) {
            return Some(stopped);
        }
        let clicked = |cx: &mut Cx, path| self.root.button(cx, path).clicked(actions);
        if let Some(selected) = self.root.drop_down(cx, ids!(task_picker)).selected(actions) {
            self.select_task(cx, selected);
            return Some(Ok(()));
        }
        if let Some(camera) = self.root.drop_down(cx, ids!(camera)).selected(actions) {
            self.camera = camera;
            self.preview_dirty = true;
            return Some(Ok(()));
        }
        if let Some(scrub) = self.root.slider(cx, ids!(scrub)).slided(actions) {
            self.scrub = scrub;
            self.preview_dirty = true;
            return Some(Ok(()));
        }
        let result = if clicked(cx, ids!(load)) {
            self.load_tasks(cx)
        } else if clicked(cx, ids!(device_change)) {
            self.change_device_id(cx);
            Ok(())
        } else if clicked(cx, ids!(handback)) {
            self.return_arm(now)
        } else if clicked(cx, ids!(claim)) {
            self.claim_task(cx)
        } else if clicked(cx, ids!(local_create)) {
            self.local_create(cx)
        } else if clicked(cx, ids!(link)) {
            self.connect_telemetry(cx)
        } else if clicked(cx, ids!(unlink)) {
            if !self.can_disconnect() {
                return Some(Err(
                    "Finish the current robot or recorder operation before disconnecting".into(),
                ));
            }
            self.control = None;
            self.live_view = None;
            self.recorder = None;
            self.control_busy = false;
            self.last_recorder_status = None;
            self.session_status_seen = false;
            self.forget_handback();
            self.model.arp = ArpState::Disconnected;
            self.model.tracking = None;
            self.model.capabilities = None;
            self.model.robot = None;
            self.model.control_settled_at = None;
            self.control_status.clear();
            Ok(())
        } else if clicked(cx, ids!(arp_connect)) {
            self.connect_arp(cx)
        } else if clicked(cx, ids!(lease)) {
            self.control_request(ControlAction::Claim)
        } else if clicked(cx, ids!(reset)) {
            self.control_request(ControlAction::Reset)
        } else if clicked(cx, ids!(enable)) {
            let selected = self.root.drop_down(cx, ids!(mode)).selected_item();
            self.model
                .teleop_mode(selected)
                .and_then(|mode| self.control_request(ControlAction::Enable(mode)))
        } else if clicked(cx, ids!(release)) {
            self.control_request(ControlAction::Release)
        } else if clicked(cx, ids!(calibrate)) {
            self.calibrate(cx, now)
        } else if clicked(cx, ids!(review)) {
            self.open_reviewer()
        } else if clicked(cx, ids!(live_view)) {
            self.open_live_view(cx)
        } else if clicked(cx, ids!(retry)) {
            self.retry_recorder_command(now)
        } else if clicked(cx, ids!(abandon)) {
            self.abandon_recorder_wait();
            Ok(())
        } else if clicked(cx, ids!(stop)) {
            self.stop_episode_if_active()
        } else {
            let action = if clicked(cx, ids!(start)) {
                EpisodeAction::Start(self.root.check_box(cx, ids!(abnormal)).active(cx))
            } else if clicked(cx, ids!(mark)) {
                EpisodeAction::Mark
            } else if clicked(cx, ids!(upload)) {
                EpisodeAction::Upload
            } else if clicked(cx, ids!(discard)) {
                EpisodeAction::Discard
            } else {
                return None;
            };
            self.send_episode(action, now)
        };
        Some(result)
    }
}

impl PluginPanel for OrchestrationPanel {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }

    fn wants_periodic_sync(&self) -> bool {
        self.cloud.is_some()
            || self.opening_link.is_some()
            || self.recorder.is_some()
            || self.browser.is_some()
    }

    fn sync(&mut self, cx: &mut Cx, _context: &PanelContext<'_>) {
        let now = Instant::now();
        self.poll_io(cx, now);
        self.render(cx, now);
    }

    fn handle_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        _backend: &mut dyn Backend,
    ) -> bool {
        let now = Instant::now();
        if let Some(result) = self.action(cx, actions, now) {
            if let Err(error) = result {
                self.message = error;
            }
            self.render(cx, now);
            true
        } else {
            false
        }
    }

    fn on_shutdown(&mut self) {
        self.live_view = None;
        let _ = self.stop_episode_if_active();
        if let Some(control) = self.control.take() {
            control.shutdown();
        }
        if self
            .pending_episode
            .as_ref()
            .is_some_and(|pending| matches!(pending.command, RecorderCmd::StopEpisode { .. }))
        {
            if let Some(sending) = self.sending.take() {
                let _ = sending.recv_timeout(RECORDER_ACK_TIMEOUT);
            }
        }
    }
}

/// The state as the recorder and the gesture context spell it.
fn recorder_wire(state: RecorderState) -> &'static str {
    match state {
        RecorderState::Idle => "IDLE",
        RecorderState::Recording => "RECORDING",
        RecorderState::ReviewReady => "REVIEW_READY",
        RecorderState::Uploading => "UPLOADING",
        RecorderState::Uploaded => "UPLOADED",
        RecorderState::Error => "ERROR",
    }
}

fn arp_label(state: ArpState) -> &'static str {
    match state {
        ArpState::Disconnected => "Disconnected",
        ArpState::Connected => "Connected · no lease",
        ArpState::LeaseHeld => "Exclusive lease held",
        ArpState::TeleopEnabled => "Teleop enabled",
        ArpState::ReleasePending => "Release unconfirmed",
        ArpState::Estopped => "Emergency stop active",
    }
}

/// `local_dataset` names the dataset a local task saves to; a local Save never reaches Cloud.
fn state_label(state: GuidedState, local_dataset: Option<&str>) -> String {
    match (state, local_dataset) {
        (GuidedState::Uploading, Some(dataset)) => format!("Saving to local dataset {dataset}"),
        (GuidedState::Uploaded, Some(dataset)) => format!("Saved to local dataset {dataset}"),
        (GuidedState::Idle, _) => "Ready to record".into(),
        (GuidedState::Recording, _) => "Recording".into(),
        (GuidedState::Stopping, _) => "Waiting for recorder to finish".into(),
        (GuidedState::ReviewReady, _) => "Ready for review".into(),
        (GuidedState::Uploading, None) => "Uploading from the robot".into(),
        (GuidedState::Uploaded, None) => "Uploaded to Cloud".into(),
        (GuidedState::Error, _) => "Recorder error".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::{
        arp_backend::{JointGroup, GENERIC_DISABLE, GENERIC_ENABLE, GENERIC_RESET},
        collection_task_client::AtomicStep,
        guided_session::{recorder_command_topic, tracking_status_topic, xr_gesture_topic},
    };
    use dorobot_studio_plugin::makepad_draw::event::{FingerCancelEvent, ScrollEvent, ScrollPhase};

    fn panel_fixture(now: Instant) -> (Cx, OrchestrationPanel) {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            script_mod(vm);
            OrchestrationPanel::new(vm)
        });
        panel.model = loaded(now);
        (cx, panel)
    }

    #[test]
    fn live_view_needs_telemetry_and_capabilities() {
        use zenoh::Wait;

        let (mut cx, mut panel) = panel_fixture(Instant::now());
        assert!(!panel.can_open_live_view());
        assert_eq!(
            panel.open_live_view(&mut cx),
            Err("Connect telemetry first".into())
        );
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        panel.recorder = Some(RecorderLink::from_session(session, "g1-lab-01".into()).unwrap());
        assert!(!panel.can_open_live_view());
        assert_eq!(
            panel.open_live_view(&mut cx),
            Err("Connect the robot first".into())
        );

        let mut caps = generic_caps();
        caps.joint_names = vec!["left_elbow".into(), "waist_yaw".into()];
        caps.control_groups = vec![JointGroup {
            name: "left_arm".into(),
            joints: vec!["left_elbow".into()],
        }];
        caps.cameras = vec!["head_rgb".into(), "left_wrist_rgb".into()];
        panel.model.capabilities = Some(caps.clone());
        assert!(panel.can_open_live_view());
        // The task's cameras; the robot ID defaults to the device ID.
        let config = panel.live_view_config(&mut cx).unwrap();
        assert_eq!(config.device_id, "g1-lab-01");
        assert_eq!(config.robot_id, "g1-lab-01");
        assert_eq!(config.joint_names, caps.joint_names);
        assert_eq!(config.control_groups, caps.control_groups);
        assert_eq!(config.cameras, ["head_rgb"]);
        // Without a task, the robot's cameras.
        panel.model.task = None;
        assert_eq!(
            panel.live_view_config(&mut cx).unwrap().cameras,
            ["head_rgb", "left_wrist_rgb"]
        );
    }

    #[test]
    fn hiding_the_panel_leaves_armed_controls_and_the_episode_untouched() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        panel.model.reset_until = Some(now);
        let start = panel
            .model
            .prepare(EpisodeAction::Start(false), now)
            .unwrap();
        panel.model.commit(start, now);
        panel.on_disable(&mut cx);
        assert_eq!(panel.model.arp, ArpState::TeleopEnabled);
        assert_eq!(panel.model.reset_until, Some(now));
        assert_eq!(panel.model.state(), GuidedState::Recording);
        assert!(panel.message.is_empty());
    }

    #[test]
    fn recorder_timeout_and_abandon_restore_the_last_committed_state() {
        let now = Instant::now();
        let (_cx, mut panel) = panel_fixture(now);
        panel.pending_episode = Some(
            panel
                .model
                .prepare(EpisodeAction::Start(false), now)
                .unwrap(),
        );
        panel.command_sent_at = Some(now);
        let later = now + Duration::from_secs(5);
        assert!(panel.recorder_timeout(now).is_none());
        assert!(panel.recorder_timeout(later).is_some());
        panel.abandon_recorder_wait();
        assert!(panel.pending_episode.is_none());
        assert!(panel.recorder_timeout(later).is_none());
        assert_eq!(panel.model.state(), GuidedState::Idle);
    }

    #[test]
    fn unrelated_recorder_status_updates_last_seen_without_acknowledging_a_command() {
        let now = Instant::now();
        let (_cx, mut panel) = panel_fixture(now);
        panel.pending_episode = Some(
            panel
                .model
                .prepare(EpisodeAction::Start(false), now)
                .unwrap(),
        );
        let status = serde_json::from_value(serde_json::json!({
            "state":"IDLE", "episode_uuid":"older", "frame_count":0,
            "current_step_index":-1, "max_skew_ms":0.0, "dropped_frames":0
        }))
        .unwrap();
        panel.apply_recorder_status(status, now);
        assert_eq!(panel.last_recorder_status.as_ref().unwrap().1, now);
        assert!(panel.pending_episode.is_some());
        assert_eq!(panel.model.state(), GuidedState::Idle);
    }

    #[test]
    fn late_start_ack_after_abandon_makes_the_recording_stoppable() {
        let now = Instant::now();
        let (_cx, mut panel) = panel_fixture(now);
        let start = panel
            .model
            .prepare(EpisodeAction::Start(false), now)
            .unwrap();
        let RecorderCmd::StartEpisode { episode_uuid, .. } = &start.command else {
            panic!()
        };
        let status = episode_status(RecorderState::Recording, episode_uuid);
        panel.pending_episode = Some(start);
        panel.abandon_recorder_wait();
        assert_eq!(panel.model.state(), GuidedState::Idle);
        panel.apply_recorder_status(status, now);
        assert!(panel.can_stop_recording());
    }

    #[test]
    fn stalled_late_upload_can_be_abandoned_and_still_accepts_completion() {
        let now = Instant::now();
        let (_cx, mut panel) = panel_fixture(now);
        let session = panel.model.session.as_mut().unwrap();
        session.start("episode", false).unwrap();
        session.stop().unwrap();
        panel.apply_recorder_status(episode_status(RecorderState::ReviewReady, "episode"), now);
        panel.apply_recorder_status(episode_status(RecorderState::Uploading, "episode"), now);
        assert_eq!(panel.model.state(), GuidedState::Uploading);
        let later = now + Duration::from_secs(5);
        assert!(panel.recorder_timeout(later).is_some());
        panel.abandon_recorder_wait();
        panel.apply_recorder_status(episode_status(RecorderState::Uploading, "episode"), later);
        assert_eq!(panel.model.state(), GuidedState::ReviewReady);
        panel.apply_recorder_status(episode_status(RecorderState::Uploaded, "episode"), later);
        assert_eq!(panel.model.state(), GuidedState::Uploaded);
        assert!(panel.recorder_timeout(later).is_none());
    }

    #[test]
    fn estopped_control_allows_disconnect_even_with_an_unfinished_episode() {
        let now = Instant::now();
        let (_cx, mut panel) = panel_fixture(now);
        let start = panel
            .model
            .prepare(EpisodeAction::Start(false), now)
            .unwrap();
        panel.model.commit(start, now);
        assert!(!panel.can_disconnect());
        panel.model.arp = ArpState::Estopped;
        assert!(panel.can_disconnect());
    }

    #[test]
    fn emergency_stop_publishes_on_telemetry_without_a_gateway_client() {
        use zenoh::Wait;

        let (mut cx, mut panel) = panel_fixture(Instant::now());
        panel.model.arp = ArpState::Disconnected;
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        let requests = session
            .declare_subscriber("robot/g1-lab-01/cmd/request")
            .wait()
            .unwrap();
        panel.recorder = Some(RecorderLink::from_session(session, "g1-lab-01".into()).unwrap());
        panel.emergency_stop(&mut cx).unwrap();
        let request = requests
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        let envelope: serde_json::Value =
            serde_json::from_slice(&request.payload().to_bytes()).unwrap();
        assert_eq!(envelope["verb"], "robot.estop");
        assert_eq!(envelope["auth"], serde_json::json!({}));
        assert!(panel.model.estopped);
    }

    fn loaded(now: Instant) -> ScreenModel {
        let task = CollectionTask {
            task_id: "ctask_demo".into(),
            dataset_id: "ctask_demo".into(),
            project: "robotics".into(),
            scene: "shelf".into(),
            robot_type: "unitree_g1_23dof_dex1".into(),
            device_id: Some("g1-lab-01".into()),
            dataflow_template: "g1_xr_teleop_record.yml".into(),
            target_episodes: 3,
            completed_episodes: 0,
            abnormal_ratio: 0.0,
            initial_state_desc: "Stand at the table".into(),
            reset_countdown_sec: 5,
            camera_names: vec!["head_rgb".into()],
            atomic_steps: vec![
                AtomicStep {
                    step_index: 0,
                    label: "approach".into(),
                    display: "Approach".into(),
                    expected_sec: 3.0,
                },
                AtomicStep {
                    step_index: 1,
                    label: "grasp".into(),
                    display: "Grasp".into(),
                    expected_sec: 2.0,
                },
            ],
            assignee: None,
            status: "IN_PROGRESS".into(),
        };
        let mut model = ScreenModel::default();
        model.load_task(task, "http://cloud:8080/".into(), "g1-lab-01".into());
        model.arp = ArpState::TeleopEnabled;
        model.tracking = Some((
            TrackingStatus {
                source_id: "mock".into(),
                tracking_state: TrackingState::Ok,
                calibrated: true,
                calibration_id: "test".into(),
                safety_state: SafetyState::Active,
                ts_ns: 1,
            },
            now,
        ));
        model
    }

    fn generic_caps() -> RobotCapabilities {
        RobotCapabilities {
            model: "unitree_g1_23dof_dex1".into(),
            joint_names: Vec::new(),
            cameras: vec!["head_rgb".into()],
            teleop_modes: vec!["sim".into(), "lowcmd_sim".into()],
            control_groups: Vec::new(),
            reports_follow_phase: true,
            verbs: vec![
                GENERIC_ENABLE.into(),
                GENERIC_DISABLE.into(),
                GENERIC_RESET.into(),
            ],
        }
    }

    #[test]
    fn local_task_uses_capability_cameras_and_save_label() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        // Keep the fixture's teleop/tracking readiness; drop its Cloud task.
        panel.model.task = None;
        panel.model.session = None;
        panel.model.cloud_url.clear();
        let caps = generic_caps();
        panel.model.capabilities = Some(caps.clone());
        panel.model.robot = Some((state(GateState::Teleop, GatePhase::Follow), now));
        panel
            .root
            .text_input(&mut cx, ids!(local_task))
            .set_text(&mut cx, "lt1");
        panel
            .root
            .text_input(&mut cx, ids!(local_steps))
            .set_text(&mut cx, "reach, grasp");
        panel
            .root
            .text_input(&mut cx, ids!(device_id))
            .set_text(&mut cx, "dev-1");
        panel.local_create(&mut cx).unwrap();
        assert!(panel.model.local);
        let task = panel.model.task.clone().unwrap();
        assert_eq!(task.camera_names, caps.cameras);
        assert_eq!(task.robot_type, caps.model);
        let displays: Vec<_> = task
            .atomic_steps
            .iter()
            .map(|s| s.display.as_str())
            .collect();
        assert_eq!(displays, ["reach", "grasp"]);
        panel.render(&mut cx, now);
        assert_eq!(panel.root.button(&mut cx, ids!(upload)).text(), "Save");
        let review_button = panel.root.button(&mut cx, ids!(review));
        assert!(!review_button.borrow().unwrap().enabled());

        // Drive an episode to ReviewReady; the upload command carries no Cloud URL.
        let start = panel
            .model
            .prepare(EpisodeAction::Start(false), now)
            .unwrap();
        let RecorderCmd::StartEpisode { episode_uuid, .. } = &start.command else {
            panic!()
        };
        let uuid = episode_uuid.clone();
        panel.model.commit(start, now);
        let stop = panel.model.prepare(EpisodeAction::Stop, now).unwrap();
        panel.model.commit(stop, now);
        review(&mut panel.model, &uuid);
        let upload = panel.model.prepare(EpisodeAction::Upload, now).unwrap();
        let RecorderCmd::UploadEpisode { cloud_url, .. } = &upload.command else {
            panic!()
        };
        assert_eq!(cloud_url, "");
    }

    /// Fixture panel holding a task (local or Cloud) with the model in `ReviewReady`
    /// after an upload was requested, ready to observe the Uploaded transition.
    fn uploading_panel(local: bool) -> (Cx, OrchestrationPanel, Instant) {
        let now = Instant::now();
        let (cx, mut panel) = panel_fixture(now);
        let task = panel.model.task.clone().unwrap();
        if local {
            panel.model.load_local_task(task, "dev-1".into());
        } else {
            panel
                .model
                .load_task(task, "http://localhost:1".into(), "dev-1".into());
        }
        let start = panel
            .model
            .prepare(EpisodeAction::Start(false), now)
            .unwrap();
        let RecorderCmd::StartEpisode { episode_uuid, .. } = &start.command else {
            panic!()
        };
        let uuid = episode_uuid.clone();
        panel.model.commit(start, now);
        let stop = panel.model.prepare(EpisodeAction::Stop, now).unwrap();
        panel.model.commit(stop, now);
        review(&mut panel.model, &uuid);
        let upload = panel.model.prepare(EpisodeAction::Upload, now).unwrap();
        panel.model.commit(upload, now);
        panel
            .model
            .recorder_status(episode_status(RecorderState::Uploaded, &uuid));
        assert_eq!(panel.model.state(), GuidedState::Uploaded);
        (cx, panel, now)
    }

    #[test]
    fn uploaded_refreshes_cloud_progress_only_for_cloud_tasks() {
        let (mut cx, mut panel, _) = uploading_panel(true);
        panel.on_state_change(&mut cx, GuidedState::Uploading);
        assert!(panel.cloud.is_none(), "a local task must not query Cloud");

        let (mut cx, mut panel, _) = uploading_panel(false);
        panel.on_state_change(&mut cx, GuidedState::Uploading);
        assert!(panel.cloud.is_some(), "a Cloud task refreshes its progress");
    }

    #[test]
    fn local_save_reads_saved_locally_without_an_episode_count() {
        let (mut cx, mut panel, now) = uploading_panel(true);
        panel.render(&mut cx, now);
        let step = panel.root.label(&cx, ids!(step)).text();
        let recorder = panel.root.label(&cx, ids!(recorder_status)).text();
        let summary = panel.root.label(&cx, ids!(task_summary)).text();
        assert_eq!(step, "Saved to local dataset ctask_demo");
        assert!(recorder.starts_with("Saved to local dataset ctask_demo · "));
        assert_eq!(summary, "Local dataset ctask_demo");
        for text in [&step, &recorder, &summary] {
            assert!(
                !text.contains("Cloud") && !text.contains("episodes"),
                "{text}"
            );
        }
        assert_eq!(
            state_label(GuidedState::Uploading, Some("ctask_demo")),
            "Saving to local dataset ctask_demo"
        );

        // A Cloud task keeps its wording and its episode count.
        let (mut cx, mut panel, now) = uploading_panel(false);
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.label(&cx, ids!(step)).text(),
            "Uploaded to Cloud"
        );
        assert_eq!(
            panel.root.label(&cx, ids!(task_summary)).text(),
            "0/3 episodes · shelf\nStand at the table"
        );
    }

    #[test]
    fn loading_a_cloud_task_leaves_local_mode() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let task = panel.model.task.clone().unwrap();
        panel.model.load_local_task(task.clone(), "dev-1".into());
        panel.render(&mut cx, now);
        assert_eq!(panel.root.button(&mut cx, ids!(upload)).text(), "Save");
        assert!(!panel
            .root
            .button(&mut cx, ids!(review))
            .borrow()
            .unwrap()
            .enabled());

        panel
            .model
            .load_task(task, "http://localhost:1".into(), "dev-1".into());
        assert!(!panel.model.local);
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.button(&mut cx, ids!(upload)).text(),
            "Keep & Upload"
        );
        assert!(panel
            .root
            .button(&mut cx, ids!(review))
            .borrow()
            .unwrap()
            .enabled());
        // Cloud progress refresh is available again.
        panel.refresh_progress(&mut cx).unwrap();
        assert!(panel.cloud.is_some());
    }

    #[test]
    fn local_task_requires_capabilities() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        panel.model = ScreenModel::default();
        panel
            .root
            .text_input(&mut cx, ids!(local_task))
            .set_text(&mut cx, "lt1");
        panel
            .root
            .text_input(&mut cx, ids!(local_steps))
            .set_text(&mut cx, "reach");
        panel
            .root
            .text_input(&mut cx, ids!(device_id))
            .set_text(&mut cx, "dev-1");
        assert_eq!(
            panel.local_create(&mut cx),
            Err("Connect the robot first so its cameras are known".into())
        );
        assert!(panel.model.task.is_none());
        assert!(!panel.model.local);
    }

    fn state(gate_state: GateState, phase: GatePhase) -> RobotStateMsg {
        RobotStateMsg::new(gate_state, phase, Some("RUNNING".into()))
    }

    fn command_of(
        panel: &OrchestrationPanel,
        event: &XrGestureEvent,
        received_ns: Option<u64>,
        now: Instant,
    ) -> Option<GestureCommand> {
        panel.gesture_command(event, received_ns, now).ok()
    }

    /// A gesture from a profile without recorder context.
    fn gesture(name: &str) -> XrGestureEvent {
        serde_json::from_value(serde_json::json!({"gesture": name})).unwrap()
    }

    fn review(model: &mut ScreenModel, uuid: &str) {
        model.recorder_status(episode_status(RecorderState::ReviewReady, uuid));
    }

    fn episode_status(state: RecorderState, uuid: &str) -> RecorderStatus {
        RecorderStatus {
            state,
            episode_uuid: uuid.into(),
            frame_count: 7,
            current_step_index: 1,
            max_skew_ms: 5.0,
            dropped_frames: 0,
            record_id: None,
            dataset_id: None,
            error: None,
            repeat: false,
        }
    }

    #[test]
    fn guided_actions_advance_steps_and_wait_for_review_before_upload() {
        let now = Instant::now();
        let mut model = loaded(now);
        assert!(model.prepare(EpisodeAction::Upload, now).is_err());
        let start = model.prepare(EpisodeAction::Start(false), now).unwrap();
        let RecorderCmd::StartEpisode { episode_uuid, .. } = &start.command else {
            panic!()
        };
        let uuid = episode_uuid.clone();
        assert_eq!(model.state(), GuidedState::Idle);
        model.commit(start, now);
        assert_eq!(
            model
                .session
                .as_ref()
                .unwrap()
                .active_step()
                .unwrap()
                .display,
            "Approach"
        );
        let mark = model.prepare(EpisodeAction::Mark, now).unwrap();
        assert!(matches!(
            mark.command,
            RecorderCmd::MarkStep { step_index: 1, .. }
        ));
        model.commit(mark, now);
        assert_eq!(
            model
                .session
                .as_ref()
                .unwrap()
                .active_step()
                .unwrap()
                .display,
            "Grasp"
        );
        let stop = model.prepare(EpisodeAction::Stop, now).unwrap();
        model.commit(stop, now);
        assert!(model.prepare(EpisodeAction::Upload, now).is_err());
        review(&mut model, &uuid);
        let upload = model.prepare(EpisodeAction::Upload, now).unwrap();
        assert!(
            matches!(upload.command, RecorderCmd::UploadEpisode { episode_uuid, .. } if episode_uuid == uuid)
        );
        assert_eq!(model.state(), GuidedState::ReviewReady);
    }

    #[test]
    fn emergency_stop_blocks_recording_and_marking_but_allows_stopping_and_discard() {
        let now = Instant::now();
        let mut model = loaded(now);
        let start = model.prepare(EpisodeAction::Start(true), now).unwrap();
        let RecorderCmd::StartEpisode {
            episode_uuid,
            abnormal: true,
            ..
        } = &start.command
        else {
            panic!()
        };
        let uuid = episode_uuid.clone();
        model.commit(start, now);
        model.latch_stop();
        assert!(model.prepare(EpisodeAction::Mark, now).is_err());
        let stop = model.prepare(EpisodeAction::Stop, now).unwrap();
        model.commit(stop, now);
        review(&mut model, &uuid);
        assert!(model.prepare(EpisodeAction::Upload, now).is_err());
        let discard = model.prepare(EpisodeAction::Discard, now).unwrap();
        model.commit(discard, now);
        assert_eq!(model.state(), GuidedState::Idle);
        assert!(model.prepare(EpisodeAction::Start(false), now).is_err());
    }

    #[test]
    fn command_acknowledgement_is_scoped_to_episode_and_target_step() {
        let now = Instant::now();
        let mut model = loaded(now);
        let start = model.prepare(EpisodeAction::Start(false), now).unwrap();
        let RecorderCmd::StartEpisode { episode_uuid, .. } = &start.command else {
            panic!()
        };
        let mut status = RecorderStatus {
            state: RecorderState::Recording,
            episode_uuid: "previous".into(),
            frame_count: 4,
            current_step_index: 0,
            max_skew_ms: 5.0,
            dropped_frames: 0,
            record_id: None,
            dataset_id: None,
            error: None,
            repeat: false,
        };
        assert!(!start.confirmed_by(&status));
        status.episode_uuid.clone_from(episode_uuid);
        assert!(start.confirmed_by(&status));
        model.commit(start, now);

        let mark = model.prepare(EpisodeAction::Mark, now).unwrap();
        assert!(!mark.confirmed_by(&status));
        status.current_step_index = 1;
        assert!(mark.confirmed_by(&status));
    }

    #[test]
    fn step_mark_uses_the_camera_capture_clock() {
        let now = Instant::now();
        let mut model = loaded(now);
        let start = model.prepare(EpisodeAction::Start(false), now).unwrap();
        model.commit(start, now);
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mark = model.prepare(EpisodeAction::Mark, now).unwrap();
        let after = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let RecorderCmd::MarkStep { ts_ns, .. } = mark.command else {
            panic!()
        };
        assert!((before..=after).contains(&ts_ns));
    }

    #[test]
    fn start_requires_fresh_tracking_and_reset_countdown() {
        let now = Instant::now();
        let mut model = loaded(now);
        assert!(model
            .prepare(EpisodeAction::Start(false), now + Duration::from_secs(30))
            .is_err());
        model.reset_until = Some(now + Duration::from_secs(5));
        assert!(model.prepare(EpisodeAction::Start(false), now).is_err());
    }

    #[test]
    fn mode_choices_map_every_index_explicitly() {
        let mut model = loaded(Instant::now());
        assert_eq!(
            model
                .mode_choices()
                .iter()
                .map(|(_, m)| m.clone())
                .collect::<Vec<_>>(),
            [TeleopMode::LowcmdSim, TeleopMode::ArmSdk]
        );
        assert_eq!(model.robot_label(), "G1");
        model.capabilities = Some(generic_caps());
        assert_eq!(
            model.mode_choices()[1].1,
            TeleopMode::Named("lowcmd_sim".into())
        );
        assert_eq!(model.robot_label(), "unitree_g1_23dof_dex1");
        assert_eq!(model.teleop_mode(0), Ok(TeleopMode::Named("sim".into())));
        assert_eq!(model.teleop_mode(2), Err("Select a teleop mode".into()));
    }

    #[test]
    fn headings_and_modes_follow_the_connected_robot() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let title = |cx: &Cx, panel: &OrchestrationPanel| {
            (
                panel.root.label(cx, ids!(control_title)).text(),
                panel.root.button(cx, ids!(arp_connect)).text(),
            )
        };
        panel.model.arp = ArpState::Disconnected;
        panel.render(&mut cx, now);
        assert_eq!(
            title(&cx, &panel),
            ("Robot Control & XR".into(), "Connect Robot".into())
        );
        // Connected without an advert: the G1 compatibility path.
        panel.model.arp = ArpState::Connected;
        panel.render(&mut cx, now);
        assert_eq!(title(&cx, &panel).0, "G1 Control & XR");
        assert_eq!(
            panel.root.drop_down(&cx, ids!(mode)).selected_label(),
            "Simulation"
        );
        panel.model.capabilities = Some(generic_caps());
        panel.render(&mut cx, now);
        assert_eq!(title(&cx, &panel).0, "unitree_g1_23dof_dex1 Control & XR");
        assert_eq!(
            panel.root.drop_down(&cx, ids!(mode)).selected_label(),
            "sim"
        );
    }

    #[test]
    fn follow_gate_applies_only_to_robots_reporting_the_phase() {
        let now = Instant::now();
        let mut model = loaded(now);
        // G1 compatibility path: no capabilities, no robot.state needed.
        assert!(!model.follow_gate());
        assert!(model.ready_to_start(now));
        let mut caps = generic_caps();
        caps.reports_follow_phase = false;
        model.capabilities = Some(caps);
        assert!(!model.follow_gate());
        assert!(model.ready_to_start(now));

        model.capabilities = Some(generic_caps());
        assert!(model.follow_gate());
        assert!(!model.ready_to_start(now));
        model.robot = Some((state(GateState::Teleop, GatePhase::Follow), now));
        assert!(model.ready_to_start(now));
        for robot_state in [Some("HOLDING"), Some("ESTOPPED"), Some("FAULT"), None] {
            let follow = RobotStateMsg {
                robot_state: robot_state.map(Into::into),
                ..state(GateState::Teleop, GatePhase::Follow)
            };
            model.robot = Some((follow, now));
            assert_eq!(
                model.ready_to_start(now),
                robot_state == Some("HOLDING"),
                "{robot_state:?}"
            );
        }
        model.robot = Some((state(GateState::Leased, GatePhase::Follow), now));
        assert!(!model.ready_to_start(now));
    }

    #[test]
    fn stale_follow_state_blocks_start() {
        let now = Instant::now();
        let mut model = loaded(now);
        model.capabilities = Some(generic_caps());
        model.robot = Some((state(GateState::Teleop, GatePhase::Follow), now));
        assert!(model.ready_to_start(now));
        // XR tracking stays fresh, so only the robot.state age differs.
        model.tracking.as_mut().unwrap().1 = now + Duration::from_secs(3);
        assert!(!model.ready_to_start(now + Duration::from_secs(3)));
    }

    #[test]
    fn approach_phase_blocks_start_and_reads_approaching() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        panel.model.capabilities = Some(generic_caps());
        panel.model.robot = Some((state(GateState::Teleop, GatePhase::Approach), now));
        panel.control_status = "unitree_g1_23dof_dex1 · Teleop enabled".into();
        assert!(!panel.model.ready_to_start(now));
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.label(&cx, ids!(control_status)).text(),
            "unitree_g1_23dof_dex1 · Teleop enabled · Approaching (对位中)"
        );

        panel.model.robot = Some((state(GateState::Teleop, GatePhase::Follow), now));
        assert!(panel.model.ready_to_start(now));
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.label(&cx, ids!(control_status)).text(),
            "unitree_g1_23dof_dex1 · Teleop enabled · Following"
        );
    }

    #[test]
    fn control_updates_settle_the_gate_state_and_carry_capabilities() {
        let now = Instant::now();
        let (_cx, mut panel) = panel_fixture(now);
        let update = |action: Option<ControlAction>, state, result, capabilities| ControlUpdate {
            connected: matches!(action, Some(ControlAction::Connect)),
            action,
            generation: 0,
            state,
            stopping: false,
            result,
            capabilities,
            pending_enable: None,
            handback: None,
            stop_unconfirmed: false,
        };
        let connect = update(
            Some(ControlAction::Connect),
            ArpState::Connected,
            Ok(()),
            Some(generic_caps()),
        );
        assert!(!panel.apply_control_update(connect, now));
        assert_eq!(panel.model.capabilities, Some(generic_caps()));
        assert!(panel.model.follow_gate());
        assert_eq!(panel.model.control_settled_at, Some(now));

        // A failed lease heartbeat (no action) settles nothing and keeps the advert.
        let later = now + Duration::from_secs(1);
        let failed = update(None, ArpState::Connected, Err("lost".into()), None);
        assert!(!panel.apply_control_update(failed, later));
        assert_eq!(panel.model.control_settled_at, Some(now));
        let claim = update(
            Some(ControlAction::Claim),
            ArpState::LeaseHeld,
            Ok(()),
            None,
        );
        panel.apply_control_update(claim, later);
        assert_eq!(panel.model.control_settled_at, Some(later));
        assert_eq!(panel.model.capabilities, Some(generic_caps()));

        // A Claim that had to reconnect brings the advert of the robot that answered.
        let mut arm = generic_caps();
        arm.model = "fake_arm".into();
        let reconnected = ControlUpdate {
            connected: true,
            ..update(
                Some(ControlAction::Claim),
                ArpState::LeaseHeld,
                Ok(()),
                Some(arm.clone()),
            )
        };
        panel.apply_control_update(reconnected, later);
        assert_eq!(panel.model.capabilities, Some(arm));
        assert_eq!(panel.control_status, "fake_arm · Exclusive lease held");

        // A Connect without an advert is the G1 fallback.
        let g1 = update(
            Some(ControlAction::Connect),
            ArpState::Connected,
            Ok(()),
            None,
        );
        panel.apply_control_update(g1, later);
        assert_eq!(panel.model.capabilities, None);
        assert!(!panel.model.follow_gate());
    }

    #[test]
    fn fresh_approach_or_estopped_state_blocks_start_without_capabilities() {
        let now = Instant::now();
        let mut model = loaded(now);
        // No advert (G1 fallback), yet the gate's robot.state still speaks for the robot.
        assert!(!model.follow_gate());
        model.robot = Some((state(GateState::Teleop, GatePhase::Approach), now));
        assert!(!model.ready_to_start(now));
        model.robot = Some((state(GateState::Estopped, GatePhase::None), now));
        assert!(!model.ready_to_start(now));
        model.robot = Some((state(GateState::Teleop, GatePhase::Follow), now));
        assert!(model.ready_to_start(now));
        // Without a fresh robot.state such a robot starts as before.
        let later = now + Duration::from_secs(3);
        model.tracking.as_mut().unwrap().1 = later;
        model.robot = Some((state(GateState::Teleop, GatePhase::Approach), now));
        assert!(model.ready_to_start(later));
        // M9-3: a latch inside the settle window is not yet a gate latch, but Start is refused.
        model.control_settled_at = Some(later);
        let inside = later + Duration::from_millis(500);
        model.tracking.as_mut().unwrap().1 = inside;
        model.robot = Some((state(GateState::Estopped, GatePhase::None), inside));
        assert!(!model.gate_latched(inside));
        assert!(!model.ready_to_start(inside));
    }

    #[test]
    fn start_refusals_name_the_robot_state() {
        let now = Instant::now();
        let mut model = loaded(now);
        model.capabilities = Some(generic_caps());
        let refusal = |model: &ScreenModel, at| {
            model
                .prepare(EpisodeAction::Start(false), at)
                .err()
                .unwrap()
        };
        let missing = refusal(&model, now);
        assert!(missing.contains("No robot.state"), "{missing}");
        model.robot = Some((state(GateState::Teleop, GatePhase::Follow), now));
        let later = now + Duration::from_secs(3);
        model.tracking.as_mut().unwrap().1 = later;
        let stale = refusal(&model, later);
        assert!(stale.contains("stale"), "{stale}");
        model.robot = Some((state(GateState::Teleop, GatePhase::Approach), later));
        let approach = refusal(&model, later);
        assert!(
            approach.contains("approaching") && approach.contains("FOLLOW"),
            "{approach}"
        );
        model.robot = Some((state(GateState::Estopped, GatePhase::None), later));
        let estopped = refusal(&model, later);
        assert!(estopped.contains("E-stop"), "{estopped}");
        // With the robot following, the XR refusal is unchanged.
        model.robot = Some((state(GateState::Teleop, GatePhase::Follow), later));
        model.tracking = None;
        let xr = refusal(&model, later);
        assert!(xr.contains("XR calibration"), "{xr}");

        let (_cx, mut panel) = panel_fixture(now);
        panel.model.capabilities = Some(generic_caps());
        panel.model.robot = Some((state(GateState::Teleop, GatePhase::Approach), now));
        let error = panel
            .send_episode(EpisodeAction::Start(false), now)
            .unwrap_err();
        assert!(error.contains("FOLLOW"), "{error}");
    }

    #[test]
    fn stale_estopped_state_right_after_reset_is_ignored() {
        let now = Instant::now();
        let mut model = loaded(now);
        model.control_settled_at = Some(now);
        let half = now + Duration::from_millis(500);
        let later = now + Duration::from_millis(1200);
        model.robot = Some((state(GateState::Estopped, GatePhase::None), half));
        assert!(!model.gate_latched(half));
        model.robot = Some((state(GateState::Estopped, GatePhase::None), later));
        assert!(model.gate_latched(later));
    }

    #[test]
    fn gate_latch_while_recording_stops_episode_and_requires_reset() {
        use zenoh::Wait;

        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        let commands = session
            .declare_subscriber(recorder_command_topic("g1-lab-01"))
            .wait()
            .unwrap();
        panel.recorder = Some(RecorderLink::from_session(session, "g1-lab-01".into()).unwrap());
        let start = panel
            .model
            .prepare(EpisodeAction::Start(false), now)
            .unwrap();
        let RecorderCmd::StartEpisode { episode_uuid, .. } = &start.command else {
            panic!()
        };
        let uuid = episode_uuid.clone();
        panel.model.commit(start, now);
        panel.model.control_settled_at = Some(now);

        let later = now + Duration::from_millis(1200);
        panel.apply_robot_state(&mut cx, state(GateState::Estopped, GatePhase::None), later);
        assert!(panel.model.estopped);
        assert_eq!(panel.model.arp, ArpState::Estopped);
        assert_eq!(
            panel.message,
            "The robot gate latched an E-stop (lease, deadman or VR stop). \
             Confirm the robot is safe, then use Stand / Reset"
        );
        let command = commands
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        let command: serde_json::Value =
            serde_json::from_slice(&command.payload().to_bytes()).unwrap();
        assert_eq!(command["cmd"], "stop_episode");
        assert_eq!(command["episode_uuid"], uuid.as_str());
        let Err(refusal) = panel.model.prepare(EpisodeAction::Start(false), later) else {
            panic!("start must be refused while the gate latch is active")
        };
        assert!(refusal.contains("Stand / Reset"), "{refusal}");

        // The recorder confirms the stop; Stand / Reset recovers without reconnecting.
        panel.apply_recorder_status(episode_status(RecorderState::ReviewReady, &uuid), later);
        assert_eq!(panel.model.state(), GuidedState::ReviewReady);
        panel.render(&mut cx, later);
        assert!(panel
            .root
            .button(&cx, ids!(reset))
            .borrow()
            .is_some_and(|reset| reset.enabled()));
        assert!(!panel
            .root
            .button(&cx, ids!(start))
            .borrow()
            .is_some_and(|start| start.enabled()));
    }

    fn enabled(cx: &Cx, panel: &OrchestrationPanel, button: &[LiveId]) -> bool {
        panel
            .root
            .button(cx, button)
            .borrow()
            .is_some_and(|button| button.enabled())
    }

    #[test]
    fn a_gateway_link_lost_without_a_lease_reads_disconnected_and_claim_reconnects() {
        use zenoh::Wait;

        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        panel.recorder =
            Some(RecorderLink::from_session(session.clone(), "g1-lab-01".into()).unwrap());
        // Never asked to connect, so it opens no socket.
        let client = ArpWsClient::new("ws://127.0.0.1:9", "token", "g1-lab-01", session).unwrap();
        panel.control = Some(ControlLink::start(client).unwrap());
        panel.model.arp = ArpState::Connected;
        let generation = panel.control.as_ref().unwrap().generation();
        let lost = ControlUpdate {
            action: None,
            generation,
            state: ArpState::Disconnected,
            stopping: false,
            result: Err("The robot gateway closed the connection".into()),
            connected: false,
            capabilities: None,
            pending_enable: None,
            handback: None,
            stop_unconfirmed: false,
        };
        panel.apply_control_update(lost, now);
        panel.render(&mut cx, now);
        assert_eq!(panel.model.arp, ArpState::Disconnected);
        assert!(
            !panel.control_status.contains("Connected"),
            "{}",
            panel.control_status
        );
        assert!(enabled(&cx, &panel, ids!(lease)));
        assert!(enabled(&cx, &panel, ids!(arp_connect)));
    }

    #[test]
    fn a_claim_after_a_failed_connect_shows_the_robot_that_answered() {
        use crate::test_robot::{FakeGateway, FakeRobot};
        use zenoh::Wait;

        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        panel.recorder =
            Some(RecorderLink::from_session(session.clone(), "g1-lab-01".into()).unwrap());
        // Studio started before the gate: nothing listens on the gateway port yet.
        let gateway = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let endpoint = format!("ws://{gateway}");
        panel
            .root
            .text_input(&cx, ids!(gateway_url))
            .set_text(&mut cx, &endpoint);
        panel
            .root
            .text_input(&cx, ids!(gateway_token))
            .set_text(&mut cx, "token");
        let settle = |panel: &mut OrchestrationPanel| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while panel.control_busy && Instant::now() < deadline {
                panel.poll_arp(Instant::now());
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!panel.control_busy, "{}", panel.control_status);
        };
        panel.connect_arp(&mut cx).unwrap();
        settle(&mut panel);
        assert_eq!(panel.model.arp, ArpState::Disconnected);
        panel.render(&mut cx, now);
        assert!(enabled(&cx, &panel, ids!(lease)));
        assert!(!enabled(&cx, &panel, ids!(live_view)));

        // The gate comes up; Claim connects and reads which robot answered.
        let _gateway = FakeGateway::start(gateway);
        let advert = serde_json::json!({
            "model": "fake_arm",
            "commands": [{"verb": GENERIC_ENABLE}, {"verb": GENERIC_DISABLE},
                         {"verb": GENERIC_RESET}],
            "robot": {"cameras": ["wrist_rgb"], "teleop_modes": ["follow"]},
        });
        let _robot = FakeRobot::start(&session, "g1-lab-01", advert);
        panel.control_request(ControlAction::Claim).unwrap();
        settle(&mut panel);
        assert_eq!(panel.model.arp, ArpState::LeaseHeld);
        assert_eq!(panel.control_status, "fake_arm · Exclusive lease held");
        assert_eq!(panel.model.verb_set(), VerbSet::Generic);
        let modes: Vec<String> = panel
            .model
            .mode_choices()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(modes, ["follow"]);
        panel.render(&mut cx, now);
        assert!(enabled(&cx, &panel, ids!(live_view)));
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_vr_stop_gesture_estop_recovers_with_stand_reset_without_reconnecting() {
        use zenoh::Wait;

        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        panel.recorder =
            Some(RecorderLink::from_session(session.clone(), "g1-lab-01".into()).unwrap());
        let mut tracking = panel.model.tracking.clone().unwrap().0;
        tracking.safety_state = SafetyState::Estopped;
        session
            .put(
                tracking_status_topic("g1-lab-01"),
                serde_json::to_vec(&tracking).unwrap(),
            )
            .wait()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !panel.model.estopped && Instant::now() < deadline {
            panel.poll_io(&mut cx, Instant::now());
        }
        assert!(panel.model.estopped);
        assert_eq!(panel.model.arp, ArpState::Estopped);
        assert!(panel.message.contains("Stand / Reset"), "{}", panel.message);
        panel.render(&mut cx, now);
        assert!(enabled(&cx, &panel, ids!(reset)));

        // A Reset that fails while E-stopped says so, not that the E-stop is unconfirmed.
        let update = |state, result| ControlUpdate {
            action: Some(ControlAction::Reset),
            generation: 0,
            state,
            stopping: false,
            result,
            connected: false,
            capabilities: None,
            pending_enable: None,
            handback: None,
            stop_unconfirmed: false,
        };
        let failed = update(
            ArpState::Estopped,
            Err("Robot release is unconfirmed. Retry Release Control or use E-stop".into()),
        );
        panel.apply_control_update(failed, now);
        assert!(
            panel
                .control_status
                .starts_with("Emergency stop still active."),
            "{}",
            panel.control_status
        );
        panel.render(&mut cx, now);
        assert!(enabled(&cx, &panel, ids!(reset)));

        // Stand / Reset rearms and reclaims: control again, with the same telemetry link.
        panel.apply_control_update(update(ArpState::LeaseHeld, Ok(())), now);
        assert!(!panel.model.estopped);
        assert_eq!(panel.model.arp, ArpState::LeaseHeld);
        assert!(panel.model.reset_until.is_some());
        assert!(panel.recorder.is_some());
    }

    fn panel_in(state: GuidedState, now: Instant) -> (Cx, OrchestrationPanel, String) {
        let (cx, mut panel) = panel_fixture(now);
        let start = panel
            .model
            .prepare(EpisodeAction::Start(false), now)
            .unwrap();
        let RecorderCmd::StartEpisode { episode_uuid, .. } = &start.command else {
            panic!()
        };
        let uuid = episode_uuid.clone();
        if state == GuidedState::Idle {
            return (cx, panel, uuid);
        }
        panel.model.commit(start, now);
        let stop = |model: &mut ScreenModel| {
            let stop = model.prepare(EpisodeAction::Stop, now).unwrap();
            model.commit(stop, now);
        };
        match state {
            GuidedState::Recording => {}
            GuidedState::Stopping => stop(&mut panel.model),
            GuidedState::ReviewReady | GuidedState::Uploading | GuidedState::Uploaded => {
                stop(&mut panel.model);
                review(&mut panel.model, &uuid);
                if state != GuidedState::ReviewReady {
                    let upload = panel.model.prepare(EpisodeAction::Upload, now).unwrap();
                    panel.model.commit(upload, now);
                }
                if state == GuidedState::Uploaded {
                    panel
                        .model
                        .recorder_status(episode_status(RecorderState::Uploaded, &uuid));
                }
            }
            GuidedState::Error => panel
                .model
                .recorder_status(episode_status(RecorderState::Error, &uuid)),
            GuidedState::Idle => unreachable!(),
        }
        assert_eq!(panel.model.state(), state);
        (cx, panel, uuid)
    }

    #[test]
    fn gesture_table_matches_spec() {
        use GestureCommand::*;
        use GuidedState as S;
        let now = Instant::now();
        let rows = [
            (S::Idle, Some(Start), None),
            (S::Uploaded, Some(Start), None),
            (S::Recording, Some(Stop), Some(StopThenDiscard)),
            (S::ReviewReady, Some(Upload), Some(Discard)),
            (S::Stopping, None, None),
            (S::Uploading, None, None),
            (S::Error, None, Some(Discard)),
        ];
        for (state, toggle, skip) in rows {
            let (_cx, panel, _) = panel_in(state, now);
            assert_eq!(
                command_of(&panel, &gesture("RECORD_TOGGLE"), None, now),
                toggle,
                "{state:?}"
            );
            assert_eq!(
                command_of(&panel, &gesture("SKIP_EPISODE"), None, now),
                skip,
                "{state:?}"
            );
            assert_eq!(
                command_of(&panel, &gesture("SOMETHING_ELSE"), None, now),
                None
            );
        }
        // Idle only starts when the capture page could start by button.
        let (_cx, mut panel, _) = panel_in(GuidedState::Idle, now);
        panel.model.tracking = None;
        assert_eq!(
            command_of(&panel, &gesture("RECORD_TOGGLE"), None, now),
            None
        );
        let (_cx, mut panel, _) = panel_in(GuidedState::Idle, now);
        panel.model.capabilities = Some(generic_caps());
        panel.model.robot = Some((state(GateState::Teleop, GatePhase::Approach), now));
        assert_eq!(
            command_of(&panel, &gesture("RECORD_TOGGLE"), None, now),
            None
        );
    }

    #[test]
    fn gestures_ignored_while_a_command_is_pending() {
        let now = Instant::now();
        let (_cx, mut panel) = panel_fixture(now);
        panel.pending_episode = Some(
            panel
                .model
                .prepare(EpisodeAction::Start(false), now)
                .unwrap(),
        );
        assert_eq!(
            command_of(&panel, &gesture("RECORD_TOGGLE"), None, now),
            None
        );
        assert_eq!(
            command_of(&panel, &gesture("SKIP_EPISODE"), None, now),
            None
        );
        assert!(panel
            .apply_gesture(&gesture("RECORD_TOGGLE"), None, now)
            .is_ok());
        assert!(panel.sending.is_none());
    }

    #[test]
    fn gestures_older_than_a_second_are_dropped() {
        use zenoh::Wait;

        let now = Instant::now();
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
        let commands = panel_with_commands(&mut panel);
        let session = panel.recorder.as_ref().unwrap().session();
        let toggle = |session: &zenoh::Session| {
            session
                .put(
                    xr_gesture_topic("g1-lab-01"),
                    r#"{"gesture":"RECORD_TOGGLE","target_type":"recorder"}"#,
                )
                .wait()
                .unwrap();
        };
        // Made while another page was selected: the capture page polls it 1.5 s later.
        toggle(&session);
        panel.poll_io(&mut cx, Instant::now() + Duration::from_millis(1500));
        assert!(next_command(&commands).is_none());
        assert_eq!(panel.model.state(), GuidedState::Recording);

        // A fresh gesture still acts.
        toggle(&session);
        panel.poll_io(&mut cx, Instant::now());
        let stop = next_command(&commands).unwrap();
        assert_eq!(stop["cmd"], "stop_episode");
        assert_eq!(stop["episode_uuid"], uuid.as_str());
    }

    fn panel_with_commands(
        panel: &mut OrchestrationPanel,
    ) -> zenoh::pubsub::Subscriber<zenoh::handlers::FifoChannelHandler<zenoh::sample::Sample>> {
        use zenoh::Wait;
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        let commands = session
            .declare_subscriber(recorder_command_topic("g1-lab-01"))
            .wait()
            .unwrap();
        panel.recorder = Some(RecorderLink::from_session(session, "g1-lab-01".into()).unwrap());
        commands
    }

    fn next_command(
        commands: &zenoh::pubsub::Subscriber<
            zenoh::handlers::FifoChannelHandler<zenoh::sample::Sample>,
        >,
    ) -> Option<serde_json::Value> {
        let sample = commands.recv_timeout(Duration::from_millis(400)).ok()??;
        serde_json::from_slice(&sample.payload().to_bytes()).ok()
    }

    #[test]
    fn skip_discards_only_its_own_episode_once() {
        let now = Instant::now();
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
        let commands = panel_with_commands(&mut panel);

        panel
            .apply_gesture(&gesture("SKIP_EPISODE"), None, now)
            .unwrap();
        assert_eq!(panel.discard_after_review.as_deref(), Some(uuid.as_str()));
        let stop = next_command(&commands).unwrap();
        assert_eq!(stop["cmd"], "stop_episode");
        assert_eq!(stop["episode_uuid"], uuid.as_str());

        // Another episode's REVIEW_READY is not ours: no discard, flag stays.
        panel.apply_recorder_status(episode_status(RecorderState::ReviewReady, "ep-b"), now);
        panel.poll_io(&mut cx, now);
        assert!(next_command(&commands).is_none());
        assert_eq!(panel.discard_after_review.as_deref(), Some(uuid.as_str()));

        // Our own REVIEW_READY triggers exactly one discard and clears the flag.
        panel.apply_recorder_status(episode_status(RecorderState::ReviewReady, &uuid), now);
        panel.poll_io(&mut cx, now);
        let discard = next_command(&commands).unwrap();
        assert_eq!(discard["cmd"], "discard_episode");
        assert_eq!(discard["episode_uuid"], uuid.as_str());
        assert_eq!(panel.discard_after_review, None);
        panel.poll_io(&mut cx, now);
        assert!(next_command(&commands).is_none());
    }

    #[test]
    fn skipped_episode_that_errors_is_not_auto_discarded() {
        let now = Instant::now();
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
        let commands = panel_with_commands(&mut panel);
        panel
            .apply_gesture(&gesture("SKIP_EPISODE"), None, now)
            .unwrap();
        assert_eq!(next_command(&commands).unwrap()["cmd"], "stop_episode");
        panel.apply_recorder_status(episode_status(RecorderState::Error, &uuid), now);
        panel.poll_io(&mut cx, now);
        assert_eq!(panel.model.state(), GuidedState::Error);
        assert_eq!(panel.discard_after_review, None);
        assert!(next_command(&commands).is_none());
        assert_eq!(
            command_of(&panel, &gesture("SKIP_EPISODE"), None, now),
            Some(GestureCommand::Discard)
        );
    }

    #[test]
    fn skip_in_error_discards() {
        let now = Instant::now();
        let (_cx, mut panel, uuid) = panel_in(GuidedState::Error, now);
        let commands = panel_with_commands(&mut panel);
        panel
            .apply_gesture(&gesture("SKIP_EPISODE"), None, now)
            .unwrap();
        let discard = next_command(&commands).unwrap();
        assert_eq!(discard["cmd"], "discard_episode");
        assert_eq!(discard["episode_uuid"], uuid.as_str());
        assert!(panel.pending_episode.is_some());
    }

    #[test]
    fn record_toggle_starts_with_the_abnormal_checkbox_value() {
        let now = Instant::now();
        let (_cx, mut panel, _) = panel_in(GuidedState::Idle, now);
        let commands = panel_with_commands(&mut panel);
        panel.abnormal_checked = true;
        panel
            .apply_gesture(&gesture("RECORD_TOGGLE"), None, now)
            .unwrap();
        let start = next_command(&commands).unwrap();
        assert_eq!(start["cmd"], "start_episode");
        assert_eq!(start["abnormal"], true);
    }

    // ---- P5 Task 15: Return arm, id-checked Enable, recovery prompt, hold-to-discard ----

    use crate::test_robot::{FakeGateway, FakeRobot};
    use dorobot_studio_core::api::mock::MockBackend;
    use dorobot_studio_core::{
        arp_backend::{HandbackStarted, GENERIC_HANDBACK},
        robot_state::{robot_safety_event_topic, GateMode, RobotReport},
    };
    use makepad_draw::{
        cx_draw::CxDraw,
        event::{TouchPoint, TouchUpdateEvent},
    };
    use serde_json::{json, Value};
    use std::collections::HashMap;

    fn handback_caps() -> RobotCapabilities {
        let mut caps = generic_caps();
        caps.teleop_modes = vec!["arm_sdk".into()];
        caps.verbs.push(GENERIC_HANDBACK.into());
        caps
    }

    /// The gate with the lease held and teleop stopped: LEASED, the arm still in arm_sdk.
    fn leased_arm(freeze: Option<&str>) -> RobotStateMsg {
        RobotStateMsg {
            arm_mode: Some("arm_sdk".into()),
            robot: Some(RobotReport {
                freeze: freeze.map(Into::into),
                ..RobotReport::default()
            }),
            ..RobotStateMsg::new(GateState::Leased, GatePhase::None, Some("HOLDING".into()))
        }
    }

    /// The gate reports a fault; `prompt` is its open recovery prompt.
    fn faulted(prompt: Option<&str>) -> RobotStateMsg {
        RobotStateMsg {
            robot: Some(RobotReport {
                fault: Some("telemetry_lost".into()),
                recoverable: prompt.is_some(),
                recover_prompt: prompt.map(Into::into),
                freeze: Some("confirmed".into()),
            }),
            ..RobotStateMsg::new(GateState::Leased, GatePhase::None, Some("FAULT".into()))
        }
    }

    fn visible(cx: &Cx, panel: &OrchestrationPanel, path: &[LiveId]) -> bool {
        panel.root.widget(cx, path).visible()
    }

    const PAGE: Vec2d = Vec2d {
        x: 1600.0,
        y: 3000.0,
    };
    const WINDOW: WindowId = WindowId(1, 1);

    /// The page in a window without a screen: real draw passes, and the events a window sends.
    struct Window {
        pass: DrawPass,
        list: DrawList2d,
        /// Where open lists are drawn.
        overlay: Overlay,
        press: Option<Event>,
        time: f64,
        /// Seconds from one touch update to the next.
        step: f64,
        /// How far the page is moved down.
        top: f64,
        size: Vec2d,
        /// The area that took each touch before the page saw it.
        taken: Area,
    }

    impl Window {
        fn new(cx: &mut Cx) -> Self {
            Self {
                pass: DrawPass::new(cx),
                list: DrawList2d::new(cx),
                overlay: cx.with_vm(Overlay::script_new),
                press: None,
                time: 0.0,
                step: 0.5,
                top: 0.0,
                size: PAGE,
                taken: Area::Empty,
            }
        }

        fn draw(&mut self, cx: &mut Cx, panel: &OrchestrationPanel) {
            self.pass.set_size(cx, self.size);
            let event = DrawEvent::default();
            let mut draw = CxDraw::new(cx, &event);
            let mut cx2d = Cx2d::new(&mut draw);
            cx2d.begin_pass(&self.pass, None);
            self.list.begin_always(&mut cx2d);
            let layout = Layout {
                padding: Inset {
                    top: self.top,
                    ..Inset::default()
                },
                ..Layout::flow_down()
            };
            self.overlay.begin(&mut cx2d);
            cx2d.begin_root_turtle(self.size, layout);
            panel.root.draw_all(&mut cx2d, &mut Scope::empty());
            cx2d.end_pass_sized_turtle();
            self.overlay.end(&mut cx2d);
            self.list.end(&mut cx2d);
            cx2d.end_pass(&self.pass);
        }

        /// One window event through the page's widgets, then its actions through the panel.
        fn send(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, event: &Event) {
            let root = panel.root.clone();
            let actions =
                cx.capture_actions(|cx| root.handle_event(cx, event, &mut Scope::empty()));
            panel.handle_actions(cx, &actions, &mut MockBackend::new());
        }

        /// Deliver the key focus a press moved.
        fn focus(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel) {
            loop {
                let prev = cx.key_focus();
                cx.action(());
                cx.handle_actions();
                let focus = cx.key_focus();
                if focus == prev {
                    break;
                }
                self.send(cx, panel, &Event::KeyFocus(KeyFocusEvent { prev, focus }));
            }
        }

        fn estop_center(&self, cx: &mut Cx, panel: &OrchestrationPanel) -> Vec2d {
            let rect = panel.root.button(cx, ids!(estop)).area().rect(cx);
            assert!(
                rect.size.x > 0.0 && rect.size.y > 0.0,
                "E-Stop is not drawn"
            );
            rect.pos + rect.size * 0.5
        }

        fn mouse_down(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel) {
            let abs = self.estop_center(cx, panel);
            self.time += 1.0;
            cx.fingers.first_mouse_button = Some((MouseButton::PRIMARY, WINDOW));
            let event = Event::MouseDown(MouseDownEvent {
                abs,
                button: MouseButton::PRIMARY,
                window_id: WINDOW,
                modifiers: KeyModifiers::default(),
                handled: std::cell::Cell::new(Area::Empty),
                time: self.time,
            });
            self.send(cx, panel, &event);
            self.press = Some(event);
            self.focus(cx, panel);
        }

        /// Let go of the button, over it or (`away`) beside it.
        fn mouse_up(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, away: bool) {
            let mut abs = self.estop_center(cx, panel);
            if away {
                abs.y += 500.0;
            }
            self.time += 0.1;
            let event = Event::MouseUp(MouseUpEvent {
                abs,
                button: MouseButton::PRIMARY,
                window_id: WINDOW,
                modifiers: KeyModifiers::default(),
                time: self.time,
            });
            self.send(cx, panel, &event);
            if let Some(event) = self.press.take() {
                // The platform lets go by digit. The button's area is a new one after a redraw.
                let area = panel.root.button(cx, ids!(estop)).area();
                if cx.fingers.find_digit_for_captured_area(area) == Some(live_id!(mouse).into()) {
                    event.unhandle(cx, &area);
                }
            }
            cx.fingers.first_mouse_button = None;
            self.focus(cx, panel);
        }

        /// One touch update: each finger's id and state, over E-Stop or far below it.
        fn touch(
            &mut self,
            cx: &mut Cx,
            panel: &mut OrchestrationPanel,
            fingers: &[(u64, TouchState, bool)],
        ) {
            let estop = self.estop_center(cx, panel);
            let fingers = fingers
                .iter()
                .map(|(uid, state, over)| {
                    let below = if *over { 0.0 } else { 1500.0 };
                    (*uid, *state, estop + dvec2(0.0, below))
                })
                .collect::<Vec<_>>();
            self.touch_at(cx, panel, &fingers);
        }

        /// One touch update, the way the platform dispatches it: a cancelled finger is taken away
        /// and followed by its `FingerCancel`, and a lifted one lets go afterwards.
        fn touch_at(
            &mut self,
            cx: &mut Cx,
            panel: &mut OrchestrationPanel,
            fingers: &[(u64, TouchState, Vec2d)],
        ) {
            self.time += self.step;
            let touches = fingers
                .iter()
                .map(|(uid, state, abs)| TouchPoint {
                    state: *state,
                    abs: *abs,
                    time: self.time,
                    uid: *uid,
                    rotation_angle: 0.0,
                    force: 1.0,
                    radius: dvec2(1.0, 1.0),
                    handled: std::cell::Cell::new(self.taken),
                    sweep_lock: std::cell::Cell::new(Area::Empty),
                })
                .collect::<Vec<_>>();
            let event = Event::TouchUpdate(TouchUpdateEvent {
                time: self.time,
                window_id: WINDOW,
                modifiers: KeyModifiers::default(),
                touches: touches.clone(),
            });
            let cancelled = touches
                .iter()
                .filter(|touch| touch.state == TouchState::Cancel)
                .map(|touch| (live_id_num!(touch, touch.uid).into(), touch));
            for (digit, _) in cancelled.clone() {
                cx.fingers.take_away_digit(digit);
            }
            self.send(cx, panel, &event);
            for (digit_id, touch) in cancelled {
                cx.fingers.cancel_digit(digit_id);
                let event = Event::FingerCancel(FingerCancelEvent {
                    window_id: WINDOW,
                    digit_id,
                    device: DigitDevice::Touch { uid: touch.uid },
                    abs: touch.abs,
                    time: self.time,
                    modifiers: KeyModifiers::default(),
                });
                self.send(cx, panel, &event);
            }
            // The presses a scrolling page took over.
            for cancel in cx.fingers.take_pending_cancels(self.time) {
                self.send(cx, panel, &Event::FingerCancel(cancel));
            }
            cx.fingers.process_touch_update_end(&touches);
        }

        /// The mouse pressed far below E-Stop.
        fn mouse_down_elsewhere(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel) {
            let abs = self.estop_center(cx, panel) + dvec2(0.0, 1500.0);
            self.mouse_down_at(cx, panel, abs);
        }

        fn mouse_down_at(
            &mut self,
            cx: &mut Cx,
            panel: &mut OrchestrationPanel,
            abs: Vec2d,
        ) -> Event {
            self.time += 0.5;
            cx.fingers.first_mouse_button = Some((MouseButton::PRIMARY, WINDOW));
            let event = Event::MouseDown(MouseDownEvent {
                abs,
                button: MouseButton::PRIMARY,
                window_id: WINDOW,
                modifiers: KeyModifiers::default(),
                handled: std::cell::Cell::new(Area::Empty),
                time: self.time,
            });
            self.send(cx, panel, &event);
            event
        }

        /// The mouse pressed and let go at one point beside E-Stop.
        fn click_at(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, abs: Vec2d) {
            let press = self.mouse_down_at(cx, panel, abs);
            self.focus(cx, panel);
            self.time += 0.1;
            let event = Event::MouseUp(MouseUpEvent {
                abs,
                button: MouseButton::PRIMARY,
                window_id: WINDOW,
                modifiers: KeyModifiers::default(),
                time: self.time,
            });
            self.send(cx, panel, &event);
            press.unhandle(cx, &press.pointer_claimed_area());
            cx.fingers.first_mouse_button = None;
            self.focus(cx, panel);
        }

        fn key(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, down: bool) {
            let key = KeyEvent {
                key_code: KeyCode::Space,
                is_repeat: false,
                modifiers: KeyModifiers::default(),
                time: self.time,
            };
            let event = if down {
                Event::KeyDown(key)
            } else {
                Event::KeyUp(key)
            };
            self.send(cx, panel, &event);
        }
    }

    fn settle(panel: &mut OrchestrationPanel) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while panel.control_busy && Instant::now() < deadline {
            panel.poll_arp(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!panel.control_busy, "{}", panel.control_status);
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A panel holding the lease of a fake RNC/1 gate (recording its calls) and robot.
    struct Live {
        cx: Cx,
        panel: OrchestrationPanel,
        window: Window,
        session: zenoh::Session,
        gateway: FakeGateway,
        robot: FakeRobot,
    }

    fn live(replies: HashMap<&'static str, Value>) -> Live {
        use zenoh::Wait;

        let (mut cx, mut panel) = panel_fixture(Instant::now());
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        panel.recorder =
            Some(RecorderLink::from_session(session.clone(), "g1-lab-01".into()).unwrap());
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let gateway = FakeGateway::start(addr);
        let advert = json!({
            "model": "unitree_g1_23dof_dex1",
            "commands": [{"verb": GENERIC_ENABLE}, {"verb": GENERIC_DISABLE},
                         {"verb": GENERIC_RESET}, {"verb": GENERIC_HANDBACK}],
            "robot": {"cameras": ["head_rgb"], "teleop_modes": ["arm_sdk"]},
        });
        let robot = FakeRobot::start_with(&session, "g1-lab-01", advert, replies);
        panel
            .root
            .text_input(&cx, ids!(gateway_url))
            .set_text(&mut cx, &format!("ws://{addr}"));
        panel
            .root
            .text_input(&cx, ids!(gateway_token))
            .set_text(&mut cx, "token");
        panel.connect_arp(&mut cx).unwrap();
        settle(&mut panel);
        panel.control_request(ControlAction::Claim).unwrap();
        settle(&mut panel);
        assert_eq!(panel.model.arp, ArpState::LeaseHeld);
        assert!(panel.model.supports_handback());
        let window = Window::new(&mut cx);
        Live {
            cx,
            panel,
            window,
            session,
            gateway,
            robot,
        }
    }

    impl Live {
        /// The gate's `robot.state` as the next timer tick shows it, not drawn yet.
        fn show(&mut self, robot: RobotStateMsg) {
            let now = Instant::now();
            self.panel.apply_robot_state(&mut self.cx, robot, now);
            self.panel.render(&mut self.cx, now);
        }

        fn draw(&mut self) {
            self.window.draw(&mut self.cx, &self.panel);
        }

        fn press(&mut self) {
            self.window.mouse_down(&mut self.cx, &mut self.panel);
        }

        fn release(&mut self) {
            self.window.mouse_up(&mut self.cx, &mut self.panel, false);
        }

        fn touch(&mut self, fingers: &[(u64, TouchState, bool)]) {
            self.window.touch(&mut self.cx, &mut self.panel, fingers);
        }

        fn key(&mut self, down: bool) {
            self.window.key(&mut self.cx, &mut self.panel, down);
        }

        /// Run one E-Stop activation: the gateway `stop` it sent, without `stop_request_id`.
        fn stop_of(&mut self, activate: impl FnOnce(&mut Self)) -> Value {
            let before = self.gateway.params("stop").len();
            activate(self);
            assert!(self.panel.control_busy, "the activation did not stop");
            settle(&mut self.panel);
            let stops = self.gateway.params("stop");
            assert_eq!(stops.len(), before + 1, "{stops:?}");
            let mut stop = stops[before].clone();
            stop.as_object_mut().unwrap().remove("stop_request_id");
            stop
        }

        fn click(&mut self) -> Value {
            self.stop_of(|live| {
                live.press();
                live.release();
            })
        }
    }

    impl Drop for Live {
        fn drop(&mut self) {
            if let Some(control) = self.panel.control.take() {
                control.shutdown();
            }
        }
    }

    /// Without a gateway behind it: enough for `can_handback`, never sends.
    fn idle_control(panel: &mut OrchestrationPanel) {
        use zenoh::Wait;
        let mut config = zenoh::Config::default();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().unwrap();
        let client = ArpWsClient::new("ws://127.0.0.1:9", "token", "g1-lab-01", session).unwrap();
        panel.control = Some(ControlLink::start(client).unwrap());
    }

    fn handback_ready(now: Instant) -> (Cx, OrchestrationPanel) {
        let (cx, mut panel) = panel_fixture(now);
        idle_control(&mut panel);
        panel.model.capabilities = Some(handback_caps());
        panel.model.arp = ArpState::LeaseHeld;
        panel.model.robot = Some((leased_arm(Some("confirmed")), now));
        assert!(panel.can_handback(now));
        (cx, panel)
    }

    #[test]
    fn handback_hidden_without_capability() {
        let now = Instant::now();
        let (mut cx, mut panel) = handback_ready(now);
        panel.render(&mut cx, now);
        assert!(visible(&cx, &panel, ids!(handback)));
        assert!(enabled(&cx, &panel, ids!(handback)));
        for caps in [None, Some(generic_caps())] {
            panel.model.capabilities = caps;
            panel.render(&mut cx, now);
            assert!(!visible(&cx, &panel, ids!(handback)));
            assert!(!enabled(&cx, &panel, ids!(handback)));
            assert!(panel.return_arm(now).is_err());
            assert_eq!(panel.handback_confirm_until, None);
        }
    }

    #[test]
    fn handback_requires_confirm_within_5s_and_sends_confirm_param() {
        let replies = HashMap::from([(
            GENERIC_HANDBACK,
            json!({"applied": true, "handback_id": "hb-1"}),
        )]);
        let mut live = live(replies);
        let (cx, panel) = (&mut live.cx, &mut live.panel);
        let t0 = Instant::now();
        let at = |seconds: f64| t0 + Duration::from_secs_f64(seconds);
        // A fresh robot.state at every click.
        panel.apply_robot_state(cx, leased_arm(None), at(0.0));
        panel.return_arm(at(0.0)).unwrap();
        panel.render(cx, at(0.0));
        assert_eq!(
            panel.root.button(cx, ids!(handback)).text(),
            "Confirm return arm"
        );
        // The confirmation lapses after 5 s: back to Return arm, nothing sent.
        panel.apply_robot_state(cx, leased_arm(None), at(5.0));
        panel.render(cx, at(5.0));
        assert_eq!(panel.root.button(cx, ids!(handback)).text(), "Return arm");
        panel.return_arm(at(5.0)).unwrap();
        assert!(!panel.control_busy);
        std::thread::sleep(Duration::from_millis(100));
        assert!(live.robot.params(GENERIC_HANDBACK).is_empty());
        // Confirm return arm within 5 s of the click sends {"confirm": true} once.
        let (cx, panel) = (&mut live.cx, &mut live.panel);
        panel.apply_robot_state(cx, leased_arm(None), at(9.9));
        panel.return_arm(at(9.9)).unwrap();
        settle(panel);
        assert_eq!(
            live.robot.params(GENERIC_HANDBACK),
            [json!({"confirm": true})]
        );
        let panel = &mut live.panel;
        assert_eq!(panel.handback_id.as_deref(), Some("hb-1"));
        assert_eq!(panel.handback_confirm_until, None);
        assert!(
            panel.control_status.starts_with("Returning the arm"),
            "{}",
            panel.control_status
        );
    }

    #[test]
    fn handback_disabled_while_teleop_estopped_pending_or_not_arm_sdk() {
        let now = Instant::now();
        let later = now + Duration::from_secs(3);
        type Change = fn(&mut OrchestrationPanel, Instant);
        let cases: [(&str, Change); 11] = [
            ("teleop", |panel, _| {
                panel.model.arp = ArpState::TeleopEnabled
            }),
            ("estopped", |panel, _| panel.model.latch_stop()),
            ("arp_estopped", |panel, _| {
                panel.model.arp = ArpState::Estopped
            }),
            ("pending_enable", |panel, now| {
                panel.model.pending_enable = Some(("m-1".into(), now))
            }),
            ("not_arm_sdk", |panel, now| {
                let mut robot = leased_arm(None);
                robot.arm_mode = Some("releasing".into());
                panel.model.robot = Some((robot, now));
            }),
            ("handed_back", |panel, now| {
                let mut robot = leased_arm(None);
                robot.arm_mode = None;
                panel.model.robot = Some((robot, now));
            }),
            ("freeze_unconfirmed", |panel, now| {
                panel.model.robot = Some((leased_arm(Some("unconfirmed")), now))
            }),
            ("gate_teleop", |panel, now| {
                let mut robot = leased_arm(None);
                robot.gate_state = GateState::Teleop;
                panel.model.robot = Some((robot, now));
            }),
            ("gate_estopped", |panel, now| {
                let mut robot = leased_arm(None);
                robot.gate_state = GateState::Estopped;
                panel.model.robot = Some((robot, now));
            }),
            ("busy", |panel, _| panel.control_busy = true),
            ("stale_state", |panel, now| {
                panel.model.robot = Some((leased_arm(None), now - Duration::from_secs(3)))
            }),
        ];
        for (name, change) in cases {
            let (mut cx, mut panel) = handback_ready(later);
            panel.return_arm(later).unwrap();
            change(&mut panel, later);
            assert!(!panel.can_handback(later), "{name}");
            panel.render(&mut cx, later);
            assert!(!enabled(&cx, &panel, ids!(handback)), "{name}");
            // A confirmation in progress is dropped and nothing is sent.
            assert_eq!(panel.handback_confirm_until, None, "{name}");
            assert!(panel.return_arm(later).is_err(), "{name}");
            assert!(!panel.control_busy || name == "busy", "{name}");
        }
    }

    #[test]
    fn handback_progress_only_from_own_id() {
        let now = Instant::now();
        let (mut cx, mut panel) = handback_ready(now);
        let started = ControlUpdate {
            action: Some(ControlAction::Handback),
            generation: 0,
            state: ArpState::LeaseHeld,
            stopping: false,
            result: Ok(()),
            connected: false,
            capabilities: None,
            pending_enable: None,
            handback: Some(HandbackStarted {
                handback_id: Some("hb-1".into()),
            }),
            stop_unconfirmed: false,
        };
        panel.apply_control_update(started, now);
        let report = |id: &str, status: &str, reason: Option<&str>| RobotStateMsg {
            handback: Some(HandbackReport {
                id: id.into(),
                status: status.into(),
                reason: reason.map(Into::into),
            }),
            ..leased_arm(None)
        };
        let shown = |cx: &mut Cx, panel: &mut OrchestrationPanel| {
            panel.render(cx, now);
            visible(cx, panel, ids!(arm_status))
                .then(|| panel.root.label(cx, ids!(arm_status)).text())
        };
        // An earlier or another hand-back's report is never ours.
        panel.apply_robot_state(&mut cx, report("hb-0", "done", None), now);
        assert_eq!(shown(&mut cx, &mut panel), None);
        panel.apply_robot_state(&mut cx, report("hb-1", "pending", None), now);
        assert_eq!(
            shown(&mut cx, &mut panel).as_deref(),
            Some("Return arm: pending")
        );
        panel.apply_robot_state(
            &mut cx,
            report("hb-2", "failed", Some("handback_timeout")),
            now,
        );
        // No report at all is not an outcome either.
        panel.apply_robot_state(&mut cx, leased_arm(None), now);
        assert_eq!(
            shown(&mut cx, &mut panel).as_deref(),
            Some("Return arm: pending")
        );
        panel.apply_robot_state(
            &mut cx,
            report("hb-1", "interrupted", Some("interrupted:ws_stop")),
            now,
        );
        assert_eq!(
            shown(&mut cx, &mut panel).as_deref(),
            Some("Return arm: interrupted (interrupted:ws_stop)")
        );
    }

    fn pending_enable_replies() -> HashMap<&'static str, Value> {
        HashMap::from([(
            GENERIC_ENABLE,
            json!({"applied": true, "pending": true, "mode_id": "m-1"}),
        )])
    }

    /// Enable on the live panel: the gate holds `m-1` pending.
    fn enable_pending(live: &mut Live) -> Instant {
        let panel = &mut live.panel;
        panel
            .control_request(ControlAction::Enable(TeleopMode::Named("arm_sdk".into())))
            .unwrap();
        settle(panel);
        assert_eq!(panel.model.arp, ArpState::LeaseHeld);
        assert_eq!(panel.control_status, "Arm mode pending…");
        let (mode_id, since) = panel.model.pending_enable.clone().unwrap();
        assert_eq!(mode_id, "m-1");
        panel.render(&mut live.cx, since);
        assert!(!enabled(&live.cx, &live.panel, ids!(enable)));
        since
    }

    fn granted(gate_state: GateState, mode_id: &str) -> RobotStateMsg {
        RobotStateMsg {
            mode: GateMode {
                pending: None,
                granted: Some(mode_id.into()),
            },
            ..RobotStateMsg::new(gate_state, GatePhase::Approach, Some("RUNNING".into()))
        }
    }

    #[test]
    fn enable_pending_succeeds_only_on_own_mode_id() {
        let mut live = live(pending_enable_replies());
        let since = enable_pending(&mut live);
        let (cx, panel) = (&mut live.cx, &mut live.panel);
        let now = since + Duration::from_millis(500);
        for robot in [
            granted(GateState::Teleop, "m-2"),
            granted(GateState::Leased, "m-1"),
        ] {
            panel.apply_robot_state(cx, robot, now);
            panel.settle_pending_enable(now);
            assert!(!panel.control_busy);
            assert_eq!(panel.model.arp, ArpState::LeaseHeld);
            assert!(!panel.model.ready_to_start(now));
        }
        panel.apply_robot_state(cx, granted(GateState::Teleop, "m-1"), now);
        panel.settle_pending_enable(now);
        settle(panel);
        assert_eq!(panel.model.arp, ArpState::TeleopEnabled);
        assert_eq!(panel.model.pending_enable, None);
        assert_eq!(
            panel.control_status,
            "unitree_g1_23dof_dex1 · Teleop enabled"
        );
        assert!(live.robot.params(GENERIC_DISABLE).is_empty());
    }

    #[test]
    fn enable_refusal_for_other_id_ignored() {
        use zenoh::Wait;

        let mut live = live(pending_enable_replies());
        enable_pending(&mut live);
        let refuse = |session: &zenoh::Session, mode_id: &str| {
            let event = json!({
                "stream": "robot.safety_event", "schema": "robot.safety_event.v1",
                "payload": {"event": "enable_refused",
                            "details": {"reason": "robot_not_ready", "mode_id": mode_id}},
            });
            session
                .put(robot_safety_event_topic("g1-lab-01"), event.to_string())
                .wait()
                .unwrap();
        };
        refuse(&live.session, "m-0");
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            live.panel.poll_io(&mut live.cx, Instant::now());
            assert!(!live.panel.control_busy);
        }
        assert!(live.panel.model.pending_enable.is_some());
        assert_eq!(live.panel.control_status, "Arm mode pending…");

        refuse(&live.session, "m-1");
        let (cx, panel) = (&mut live.cx, &mut live.panel);
        wait_for("the refusal", || {
            panel.poll_io(cx, Instant::now());
            panel.control_busy || panel.model.pending_enable.is_none()
        });
        settle(panel);
        assert_eq!(panel.model.arp, ArpState::LeaseHeld);
        assert_eq!(panel.model.pending_enable, None);
        assert_eq!(panel.control_status, "Arm mode refused (robot_not_ready)");
        // The gate already cancelled it: nothing is sent to withdraw it.
        assert!(live.robot.params(GENERIC_DISABLE).is_empty());
    }

    #[test]
    fn enable_timeout_sends_disable_and_reverts() {
        let mut live = live(pending_enable_replies());
        let since = enable_pending(&mut live);
        let panel = &mut live.panel;
        panel.settle_pending_enable(since + Duration::from_millis(2900));
        assert!(!panel.control_busy);
        assert!(live.robot.params(GENERIC_DISABLE).is_empty());
        let panel = &mut live.panel;
        panel.settle_pending_enable(since + ENABLE_GRANT_TIMEOUT);
        settle(panel);
        assert_eq!(live.robot.params(GENERIC_DISABLE), [json!({})]);
        let panel = &mut live.panel;
        assert_eq!(panel.model.arp, ArpState::LeaseHeld);
        assert_eq!(panel.model.pending_enable, None);
        assert_eq!(panel.control_status, "Arm mode timed out");
        // A late grant of the withdrawn Enable does nothing.
        let late = since + Duration::from_secs(4);
        panel.apply_robot_state(&mut live.cx, granted(GateState::Teleop, "m-1"), late);
        panel.settle_pending_enable(late);
        assert!(!panel.control_busy);
        assert_eq!(panel.model.arp, ArpState::LeaseHeld);
    }

    #[test]
    fn failing_enable_withdraw_is_retried_later_and_at_most_three_times() {
        let mut replies = pending_enable_replies();
        replies.insert(GENERIC_DISABLE, json!({"refused": "VENDOR_UNREACHABLE"}));
        let mut live = live(replies);
        let since = enable_pending(&mut live);
        let mut now = since + ENABLE_GRANT_TIMEOUT;
        for sent in 1..=3 {
            live.panel.settle_pending_enable(now);
            assert!(live.panel.control_busy, "withdraw {sent}");
            wait_for("the withdraw", || {
                live.robot.params(GENERIC_DISABLE).len() == sent
            });
            // The poll that brings the failure does not send the next one.
            let (cx, panel) = (&mut live.cx, &mut live.panel);
            wait_for("the failure", || {
                panel.poll_io(cx, now);
                !panel.control_busy
            });
            panel.poll_io(cx, now);
            panel.render(cx, now);
            assert!(!panel.control_busy, "resent at once after {sent}");
            assert!(panel.model.pending_enable.is_some());
            // Between and after the retries the operator has both ways out.
            assert!(enabled(cx, panel, ids!(reset)));
            assert!(enabled(cx, panel, ids!(release)));
            now += Duration::from_secs(1);
        }
        let panel = &mut live.panel;
        panel.settle_pending_enable(now + Duration::from_secs(60));
        assert!(!panel.control_busy);
        assert!(
            panel
                .control_status
                .contains("Use Stand / Reset or Release"),
            "{}",
            panel.control_status
        );
        assert_eq!(live.robot.params(GENERIC_DISABLE).len(), 3);
    }

    #[test]
    fn enable_refusal_before_the_enable_reply_keeps_its_reason() {
        let mut live = live(pending_enable_replies());
        let panel = &mut live.panel;
        panel
            .control_request(ControlAction::Enable(TeleopMode::Named("arm_sdk".into())))
            .unwrap();
        // The gate refused while its reply is still with the control worker.
        for (mode_id, reason) in [("m-0", "older"), ("m-1", "robot_not_ready")] {
            panel.apply_enable_refusal(EnableRefused {
                mode_id: mode_id.into(),
                reason: reason.into(),
            });
        }
        let now = Instant::now();
        panel.settle_pending_enable(now);
        settle(panel);
        panel.settle_pending_enable(now);
        settle(panel);
        assert_eq!(panel.model.pending_enable, None);
        assert_eq!(panel.control_status, "Arm mode refused (robot_not_ready)");
        assert!(live.robot.params(GENERIC_DISABLE).is_empty());
    }

    #[test]
    fn handback_progress_is_cleared_by_enable_release_and_reconnect() {
        for action in [
            ControlAction::Enable(TeleopMode::Named("arm_sdk".into())),
            ControlAction::Release,
            ControlAction::Connect,
        ] {
            let mut live = live(HashMap::new());
            let done = || RobotStateMsg {
                handback: Some(HandbackReport {
                    id: "hb-1".into(),
                    status: "done".into(),
                    reason: None,
                }),
                ..leased_arm(None)
            };
            live.panel.handback_id = Some("hb-1".into());
            live.show(done());
            assert!(visible(&live.cx, &live.panel, ids!(arm_status)));
            live.panel.control_request(action.clone()).unwrap();
            settle(&mut live.panel);
            // The gate keeps reporting its last hand-back.
            live.show(done());
            assert!(
                !visible(&live.cx, &live.panel, ids!(arm_status)),
                "{action:?}"
            );
        }
    }

    /// A DISCARD_EPISODE as xr_teleop sends it, `age_ns` before it arrives at `RECEIVED_NS`.
    const RECEIVED_NS: u64 = 50_000_000_000;

    fn discard(context: Option<(&str, &str)>, age_ns: u64) -> XrGestureEvent {
        let mut event = json!({
            "gesture": "DISCARD_EPISODE", "target_type": "recorder", "origin": "button",
            "pressed_ns": RECEIVED_NS - age_ns - 1_000_000_000, "fired_ns": RECEIVED_NS - age_ns,
        });
        if let Some((state, uuid)) = context {
            event["context"] = json!({"recorder_state": state, "episode_uuid": uuid});
        }
        serde_json::from_value(event).unwrap()
    }

    #[test]
    fn discard_only_in_review_ready_with_matching_episode() {
        let now = Instant::now();
        let ms = |millis: u64| millis * 1_000_000;
        let (_cx, panel, uuid) = panel_in(GuidedState::ReviewReady, now);
        let ok = discard(Some(("REVIEW_READY", &uuid)), ms(300));
        assert_eq!(
            command_of(&panel, &ok, Some(RECEIVED_NS), now),
            Some(GestureCommand::Discard)
        );
        // Exactly 2 s old still counts.
        let edge = discard(Some(("REVIEW_READY", &uuid)), ms(2000));
        assert_eq!(
            command_of(&panel, &edge, Some(RECEIVED_NS), now),
            Some(GestureCommand::Discard)
        );
        let refused = [
            (
                "other_episode",
                discard(Some(("REVIEW_READY", "older")), ms(300)),
            ),
            ("no_context", discard(None, ms(300))),
            (
                "pressed_while_uploading",
                discard(Some(("UPLOADING", &uuid)), ms(300)),
            ),
            (
                "older_than_2s",
                discard(Some(("REVIEW_READY", &uuid)), ms(2000) + 1),
            ),
        ];
        for (name, event) in &refused {
            assert_eq!(
                command_of(&panel, event, Some(RECEIVED_NS), now),
                None,
                "{name}"
            );
        }
        // Fired after it arrived, or no arrival clock: not fresh.
        let mut future = ok.clone();
        future.fired_ns = Some(RECEIVED_NS + 1);
        assert_eq!(command_of(&panel, &future, Some(RECEIVED_NS), now), None);
        assert_eq!(command_of(&panel, &ok, None, now), None);
        let mut unstamped = ok.clone();
        unstamped.fired_ns = None;
        assert_eq!(command_of(&panel, &unstamped, Some(RECEIVED_NS), now), None);
        // Only Studio's own ReviewReady: never Error, Recording or any other state.
        for state in [
            GuidedState::Error,
            GuidedState::Recording,
            GuidedState::Stopping,
            GuidedState::Uploading,
            GuidedState::Uploaded,
            GuidedState::Idle,
        ] {
            let (_cx, panel, uuid) = panel_in(state, now);
            for recorder_state in ["REVIEW_READY", "ERROR", "RECORDING"] {
                let event = discard(Some((recorder_state, &uuid)), ms(300));
                assert_eq!(
                    command_of(&panel, &event, Some(RECEIVED_NS), now),
                    None,
                    "{state:?} {recorder_state}"
                );
            }
        }
    }

    fn with_context(name: &str, state: &str, uuid: &str) -> XrGestureEvent {
        serde_json::from_value(json!({
            "gesture": name, "context": {"recorder_state": state, "episode_uuid": uuid},
        }))
        .unwrap()
    }

    /// The recorder reports `state` for `uuid` now; a gesture pressed on exactly that.
    fn reported(
        panel: &mut OrchestrationPanel,
        state: RecorderState,
        uuid: &str,
        now: Instant,
    ) -> impl Fn(&str) -> XrGestureEvent {
        panel.apply_recorder_status(episode_status(state, uuid), now);
        let wire = serde_json::to_value(state).unwrap();
        let uuid = uuid.to_owned();
        move |name| with_context(name, wire.as_str().unwrap(), &uuid)
    }

    /// What the page shows about the last refused gesture.
    fn refusal(cx: &mut Cx, panel: &mut OrchestrationPanel, now: Instant) -> Option<String> {
        panel.render(cx, now);
        let label = panel.root.label(cx, ids!(gesture_refusal));
        visible(cx, panel, ids!(gesture_refusal)).then(|| label.text())
    }

    #[test]
    fn record_toggle_with_mismatched_context_ignored() {
        use GestureCommand::*;
        let now = Instant::now();
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
        let pressed = reported(&mut panel, RecorderState::Recording, &uuid, now);
        let command = |event: &XrGestureEvent| command_of(&panel, event, None, now);
        assert_eq!(command(&pressed("RECORD_TOGGLE")), Some(Stop));
        assert_eq!(command(&pressed("SKIP_EPISODE")), Some(StopThenDiscard));
        // Without a context (older profiles) nothing changes.
        assert_eq!(command(&gesture("RECORD_TOGGLE")), Some(Stop));
        let others = [
            with_context("RECORD_TOGGLE", "RECORDING", "older"),
            with_context("RECORD_TOGGLE", "REVIEW_READY", &uuid),
            with_context("SKIP_EPISODE", "IDLE", ""),
        ];
        for event in &others {
            assert_eq!(command(event), None, "{event:?}");
        }
        // Refused with the reason, which repeats neither stack nor put over the message.
        panel.message = "Recorder message".into();
        assert_eq!(refusal(&mut cx, &mut panel, now), None);
        for _ in 0..3 {
            panel.apply_gesture(&others[1], None, now).unwrap();
        }
        assert_eq!(
            refusal(&mut cx, &mut panel, now).as_deref(),
            Some(
                "VR RECORD_TOGGLE ignored: it was pressed while the recorder was REVIEW_READY, \
                 which is now RECORDING"
            )
        );
        assert_eq!(panel.message, "Recorder message");
        let later = now + Duration::from_secs(5);
        assert_eq!(refusal(&mut cx, &mut panel, later), None);
        // A refused toggle without a context stays silent, as before.
        let (mut cx, mut panel, _) = panel_in(GuidedState::Stopping, now);
        panel
            .apply_gesture(&gesture("RECORD_TOGGLE"), None, now)
            .unwrap();
        assert_eq!(refusal(&mut cx, &mut panel, now), None);
    }

    #[test]
    fn gesture_context_needs_a_fresh_recorder_status() {
        let now = Instant::now();
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
        let event = with_context("RECORD_TOGGLE", "RECORDING", &uuid);
        assert_eq!(command_of(&panel, &event, None, now), None);
        panel.apply_recorder_status(episode_status(RecorderState::Recording, &uuid), now);
        let edge = now + Duration::from_secs(2);
        assert_eq!(
            command_of(&panel, &event, None, edge),
            Some(GestureCommand::Stop)
        );
        let stale = edge + Duration::from_millis(1);
        panel.apply_gesture(&event, None, stale).unwrap();
        assert_eq!(
            refusal(&mut cx, &mut panel, stale).as_deref(),
            Some("VR RECORD_TOGGLE ignored: no recent status from the recorder")
        );
        assert_eq!(panel.model.state(), GuidedState::Recording);
    }

    #[test]
    fn record_toggle_starts_from_idle_whatever_episode_the_recorder_finished() {
        let now = Instant::now();
        for (state, starts) in [
            (RecorderState::Idle, true),
            (RecorderState::Uploaded, true),
            (RecorderState::Error, true),
            (RecorderState::Recording, false),
            (RecorderState::ReviewReady, false),
            (RecorderState::Uploading, false),
        ] {
            // After a task switch or a Studio restart the recorder still reports the old episode.
            let (mut cx, mut panel, _) = panel_in(GuidedState::Idle, now);
            let commands = panel_with_commands(&mut panel);
            let toggle = reported(&mut panel, state, "old-episode", now)("RECORD_TOGGLE");
            assert_eq!(panel.model.state(), GuidedState::Idle);
            panel.apply_gesture(&toggle, None, now).unwrap();
            let shown = refusal(&mut cx, &mut panel, now);
            if starts {
                assert_eq!(next_command(&commands).unwrap()["cmd"], "start_episode");
                assert_eq!(shown, None, "{state:?}");
            } else {
                assert!(panel.pending_episode.is_none(), "{state:?}");
                let shown = shown.unwrap();
                assert!(shown.contains("the recorder is busy ("), "{shown}");
            }
        }
    }

    #[test]
    fn failed_save_leaves_vr_retry_and_skip_working() {
        use GestureCommand::*;
        let now = Instant::now();
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Uploading, now);
        let pressed = reported(&mut panel, RecorderState::Error, &uuid, now);
        assert_eq!(panel.model.state(), GuidedState::ReviewReady);
        // A recorder that repeats its status says ERROR again: still the failed save.
        panel.apply_recorder_status(episode_status(RecorderState::Error, &uuid), now);
        assert_eq!(panel.model.state(), GuidedState::ReviewReady);
        let command = |event: &XrGestureEvent| command_of(&panel, event, Some(RECEIVED_NS), now);
        assert_eq!(command(&pressed("RECORD_TOGGLE")), Some(Upload));
        assert_eq!(command(&pressed("SKIP_EPISODE")), Some(Discard));
        // The hold-to-discard stays strict: the recorder itself must be ready for review.
        let hold = discard(Some(("ERROR", &uuid)), 300_000_000);
        assert_eq!(command(&hold), None);
        panel.apply_gesture(&hold, Some(RECEIVED_NS), now).unwrap();
        assert!(refusal(&mut cx, &mut panel, now)
            .unwrap()
            .starts_with("VR DISCARD_EPISODE ignored: "));
    }

    /// `episode_status` as the recorder repeats it every 500 ms.
    fn repeated(state: RecorderState, uuid: &str) -> RecorderStatus {
        let mut status = serde_json::to_value(episode_status(state, uuid)).unwrap();
        assert_eq!(status.get("repeat"), None);
        status["repeat"] = true.into();
        serde_json::from_value(status).unwrap()
    }

    #[test]
    fn repeated_recorder_status_only_refreshes_freshness() {
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        // Fresh 3 s after the last change, because a repeat came in between.
        let (_cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
        let toggle = reported(&mut panel, RecorderState::Recording, &uuid, now)("RECORD_TOGGLE");
        panel.apply_recorder_status(repeated(RecorderState::Recording, &uuid), at(1500));
        assert_eq!(
            command_of(&panel, &toggle, None, at(3000)),
            Some(GestureCommand::Stop)
        );
        // Gestures compare with what it says, but Studio's own session does not move.
        panel.apply_recorder_status(repeated(RecorderState::ReviewReady, &uuid), at(1600));
        assert_eq!(command_of(&panel, &toggle, None, at(1600)), None);
        assert_eq!(panel.model.state(), GuidedState::Recording);

        // The old ERROR repeated right after a retry was sent does not fail the retry.
        let (_cx, mut panel, uuid) = panel_in(GuidedState::Uploading, now);
        panel.apply_recorder_status(episode_status(RecorderState::Error, &uuid), now);
        assert_eq!(panel.model.state(), GuidedState::ReviewReady);
        panel.pending_episode = Some(panel.model.prepare(EpisodeAction::Upload, now).unwrap());
        panel.command_sent_at = Some(now);
        panel.message = "Waiting for recorder confirmation…".into();
        for state in [RecorderState::Error, RecorderState::Uploaded] {
            panel.apply_recorder_status(repeated(state, &uuid), at(100));
            assert!(panel.pending_episode.is_some(), "{state:?}");
            assert_eq!(panel.command_sent_at, Some(now));
            assert_eq!(panel.message, "Waiting for recorder confirmation…");
            assert_eq!(panel.model.state(), GuidedState::ReviewReady);
        }
        panel.apply_recorder_status(episode_status(RecorderState::Uploaded, &uuid), at(200));
        assert!(panel.pending_episode.is_none());
        assert_eq!(panel.model.state(), GuidedState::Uploaded);
    }

    #[test]
    fn first_recorder_status_for_the_session_counts_even_as_a_repeat() {
        let now = Instant::now();
        // Reconnected while the recorder finished the upload: only repeats tell.
        let (_cx, mut panel, uuid) = panel_in(GuidedState::Uploading, now);
        panel.apply_recorder_status(repeated(RecorderState::Idle, "another-episode"), now);
        assert_eq!(panel.model.state(), GuidedState::Uploading);
        panel.apply_recorder_status(repeated(RecorderState::Uploaded, &uuid), now);
        assert_eq!(panel.model.state(), GuidedState::Uploaded);

        let (_cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
        panel.apply_recorder_status(repeated(RecorderState::ReviewReady, &uuid), now);
        assert_eq!(panel.model.state(), GuidedState::ReviewReady);
        // Only the first one.
        panel.apply_recorder_status(repeated(RecorderState::Error, &uuid), now);
        assert_eq!(panel.model.state(), GuidedState::ReviewReady);
    }

    #[test]
    fn a_reconnect_lets_the_next_repeat_count_again() {
        let now = Instant::now();
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Uploading, now);
        panel.apply_recorder_status(episode_status(RecorderState::Uploading, &uuid), now);
        panel.apply_recorder_status(repeated(RecorderState::Uploaded, &uuid), now);
        assert_eq!(panel.model.state(), GuidedState::Uploading);
        // An E-stop allows Disconnect with the upload unfinished.
        let _commands = panel_with_commands(&mut panel);
        panel.model.arp = ArpState::Estopped;
        let disconnect = panel.root.button(&cx, ids!(unlink)).widget_uid();
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(disconnect, ButtonAction::Clicked(KeyModifiers::default()));
        });
        panel.action(&mut cx, &actions, now).unwrap().unwrap();
        assert!(panel.recorder.is_none());
        panel.apply_recorder_status(repeated(RecorderState::Uploaded, &uuid), now);
        assert_eq!(panel.model.state(), GuidedState::Uploaded);
    }

    #[test]
    fn another_error_under_review_refreshes_the_shown_error() {
        let now = Instant::now();
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Uploading, now);
        let mut shown = |panel: &mut OrchestrationPanel, error: Option<&str>| {
            let mut status = episode_status(RecorderState::Error, &uuid);
            status.error = error.map(Into::into);
            panel.apply_recorder_status(status, now);
            assert_eq!(panel.model.state(), GuidedState::ReviewReady);
            panel.render(&mut cx, now);
            panel.root.label(&cx, ids!(recorder_status)).text()
        };
        assert!(shown(&mut panel, Some("disk full")).ends_with(" · disk full"));
        assert!(shown(&mut panel, Some("no such folder")).ends_with(" · no such folder"));
        // One without a reason keeps the last.
        assert!(shown(&mut panel, None).ends_with(" · no such folder"));
    }

    #[test]
    fn gesture_events_of_the_xr_node_parse() {
        // As dorobot/teleop/xr/node.py `_send_gesture` sends a timed recorder button.
        let event: XrGestureEvent = serde_json::from_value(json!({
            "gesture": "RECORD_TOGGLE", "hand": "right", "confidence": 1.0,
            "origin": "button", "target_type": "recorder", "target_payload": {},
            "context": {"recorder_state": "IDLE", "episode_uuid": null},
            "pressed_ns": 1_000_000_000_u64, "fired_ns": 1_200_000_000_u64,
        }))
        .unwrap();
        let context = event.context.unwrap();
        assert_eq!(context.recorder_state.as_deref(), Some("IDLE"));
        assert_eq!(context.episode_uuid, None);
        assert_eq!(event.fired_ns, Some(1_200_000_000));
    }

    #[test]
    fn fault_shows_reconfirm_hint_only_when_recoverable_and_never_auto_stops() {
        let mut live = live(HashMap::new());
        let (cx, panel) = (&mut live.cx, &mut live.panel);
        let now = Instant::now();
        let hint = |cx: &Cx, panel: &OrchestrationPanel| {
            visible(cx, panel, ids!(recover_hint))
                .then(|| panel.root.label(cx, ids!(recover_hint_text)).text())
        };
        panel.render(cx, now);
        assert!(!visible(cx, panel, ids!(robot_fault)));
        assert_eq!(hint(cx, panel), None);
        // A fault that is not recoverable: its reason only.
        panel.apply_robot_state(cx, faulted(None), now);
        panel.render(cx, now);
        assert!(visible(cx, panel, ids!(robot_fault)));
        assert_eq!(
            panel.root.label(cx, ids!(robot_fault)).text(),
            "Robot fault: telemetry_lost"
        );
        assert_eq!(hint(cx, panel), None);
        // Feedback recovered: the gate opens a prompt and Studio asks the operator.
        for _ in 0..5 {
            panel.apply_robot_state(cx, faulted(Some("prompt-1")), now);
            panel.poll_io(cx, Instant::now());
            panel.render(cx, now);
            live.window.draw(cx, panel);
        }
        assert_eq!(
            hint(cx, panel).as_deref(),
            Some("Feedback recovered — press Stop to re-confirm, then Rearm")
        );
        // The prompt consumed or the window gone: the hint goes, the fault stays.
        panel.apply_robot_state(cx, faulted(None), now);
        panel.render(cx, now);
        assert_eq!(hint(cx, panel), None);
        assert!(visible(cx, panel, ids!(robot_fault)));
        // Studio never stopped the robot on its own.
        std::thread::sleep(Duration::from_millis(100));
        assert!(live.gateway.params("stop").is_empty());
        assert!(live.robot.params("robot.estop").is_empty());
        assert!(!live.panel.model.estopped);
        assert_eq!(live.panel.model.arp, ArpState::LeaseHeld);
    }

    fn plain() -> Value {
        json!({"resource": "base"})
    }

    fn named(prompt: &str) -> Value {
        json!({"resource": "base", "recover_prompt": prompt})
    }

    #[test]
    fn stop_click_carries_prompt_only_after_hint_rendered() {
        let mut live = live(HashMap::new());
        live.show(faulted(None));
        live.draw();
        // The gate opened a prompt, but no draw pass showed its hint yet.
        live.show(faulted(Some("prompt-1")));
        assert_eq!(live.click(), plain());
        // Drawn before the press: the click names it.
        live.draw();
        assert_eq!(live.click(), named("prompt-1"));
        // A new prompt looks the same but has not been drawn.
        live.show(faulted(Some("prompt-2")));
        assert_eq!(live.click(), plain());
        // Drawn, then gone.
        live.draw();
        live.show(faulted(None));
        live.draw();
        assert_eq!(live.click(), plain());
        // The robot override never carries the prompt.
        let estops = live.robot.params("robot.estop");
        assert!(estops.len() >= 4, "{estops:?}");
        assert!(
            estops.iter().all(|params| params == &json!({})),
            "{estops:?}"
        );
    }

    #[test]
    fn stop_pressed_before_the_hint_was_drawn_is_plain() {
        let mut live = live(HashMap::new());
        live.show(faulted(None));
        live.draw();
        let stop = live.stop_of(|live| {
            live.press();
            live.show(faulted(Some("prompt-1")));
            live.draw();
            assert!(!live.panel.control_busy, "stopped before the click");
            live.release();
        });
        assert_eq!(stop, plain());
    }

    #[test]
    fn stop_is_plain_when_the_prompt_changes_between_press_and_release() {
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let stop = live.stop_of(|live| {
            live.press();
            live.show(faulted(Some("prompt-2")));
            live.draw();
            live.release();
        });
        assert_eq!(stop, plain());
        // The next click starts over, with the prompt now on screen.
        assert_eq!(live.click(), named("prompt-2"));
    }

    #[test]
    fn keyboard_stop_never_names_the_prompt() {
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        // The mouse click leaves the key focus on E-Stop.
        assert_eq!(live.click(), named("prompt-1"));
        live.draw();
        let by_key = |live: &mut Live| {
            live.key(true);
            live.key(false);
        };
        assert_eq!(live.stop_of(by_key), plain());
        // A press let go beside the button stops nothing and leaves nothing to a later key.
        live.press();
        live.window.mouse_up(&mut live.cx, &mut live.panel, true);
        assert!(!live.panel.control_busy);
        assert_eq!(live.stop_of(by_key), plain());
        // Nor does a press still held when the key is used.
        live.press();
        assert_eq!(live.stop_of(by_key), plain());
        assert_eq!(live.stop_of(Live::release), plain());
        // Nor does a key pressed elsewhere and let go on the held button.
        live.press();
        assert_eq!(live.stop_of(|live| live.key(false)), plain());
        assert_eq!(live.stop_of(Live::release), plain());
        assert_eq!(live.click(), named("prompt-1"));
    }

    #[test]
    fn touch_stop_names_the_prompt_and_a_cancelled_touch_leaves_nothing() {
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        live.touch(&[(7, TouchState::Start, true)]);
        assert_eq!(live.panel.estop_press.as_deref(), Some("prompt-1"));
        live.touch(&[(7, TouchState::Cancel, true)]);
        assert_eq!(live.panel.estop_press, None);
        assert!(!live.panel.control_busy);
        assert_eq!(live.stop_of(tap), named("prompt-1"));
        assert_eq!(live.panel.estop_press, None);
    }

    /// One finger taps E-Stop.
    fn tap(live: &mut Live) {
        live.touch(&[(7, TouchState::Start, true)]);
        live.touch(&[(7, TouchState::Stop, true)]);
    }

    #[test]
    fn a_second_pointer_never_renews_a_press_from_before_the_hint() {
        use TouchState::*;
        type Interfere = fn(&mut Live);
        let cases: [(&str, Interfere); 5] = [
            ("a finger elsewhere", |live| {
                live.touch(&[(1, Stable, true), (2, Start, false)]);
                live.touch(&[(1, Stop, true), (2, Stable, false)]);
            }),
            ("a tap, then a finger elsewhere", |live| {
                live.touch(&[(1, Stable, true), (2, Start, false)]);
                live.touch(&[(1, Stable, true), (2, Stop, false)]);
                live.touch(&[(1, Stable, true), (3, Start, false)]);
                live.touch(&[(1, Stop, true), (3, Stable, false)]);
            }),
            ("two taps on the button", |live| {
                live.touch(&[(1, Stable, true), (2, Start, true)]);
                live.touch(&[(1, Stable, true), (2, Stop, true)]);
                live.touch(&[(1, Stable, true), (3, Start, true)]);
                live.touch(&[(1, Stop, true), (3, Stable, true)]);
            }),
            ("the mouse elsewhere", |live| {
                live.window
                    .mouse_down_elsewhere(&mut live.cx, &mut live.panel);
                live.touch(&[(1, Stop, true)]);
            }),
            ("two mouse presses elsewhere", |live| {
                live.window
                    .mouse_down_elsewhere(&mut live.cx, &mut live.panel);
                live.window
                    .mouse_down_elsewhere(&mut live.cx, &mut live.panel);
                live.touch(&[(1, Stop, true)]);
            }),
        ];
        let mut named_it = Vec::new();
        for (name, interfere) in cases {
            let mut live = live(HashMap::new());
            live.show(faulted(None));
            live.draw();
            let stop = live.stop_of(|live| {
                live.touch(&[(1, Start, true)]);
                live.show(faulted(Some("prompt-1")));
                live.draw();
                interfere(live);
            });
            if stop != plain() {
                named_it.push(name);
            }
            // Every pointer let go: one clean press names the prompt again.
            live.touch(&[(2, Stop, false), (3, Stop, false)]);
            live.draw();
            assert_eq!(live.stop_of(tap), named("prompt-1"), "{name}");
        }
        assert!(named_it.is_empty(), "named the prompt: {named_it:?}");
    }

    #[test]
    fn a_second_pointer_also_spoils_a_press_from_after_the_hint() {
        use TouchState::*;
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let stop = live.stop_of(|live| {
            live.touch(&[(1, Start, true)]);
            live.touch(&[(1, Stable, true), (2, Start, false)]);
            live.touch(&[(1, Stable, true), (2, Stop, false)]);
            live.touch(&[(1, Stop, true)]);
        });
        assert_eq!(stop, plain());
        // A mouse dragged from elsewhere and let go over the button a finger holds.
        live.touch(&[(1, Start, true)]);
        assert_eq!(live.stop_of(Live::release), plain());
        assert_eq!(live.stop_of(|live| live.touch(&[(1, Stop, true)])), plain());
        assert_eq!(live.stop_of(tap), named("prompt-1"));
        assert_eq!(live.click(), named("prompt-1"));
    }

    #[test]
    fn a_second_finger_listed_before_the_first_ones_lift_never_loses_the_stop() {
        use TouchState::*;
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let stop = live.stop_of(|live| {
            live.touch(&[(1, Start, true)]);
            live.touch(&[(2, Start, false), (1, Stop, true)]);
        });
        assert_eq!(stop, plain());
        live.touch(&[(2, Stop, false)]);
        assert!(!live.panel.control_busy, "stopped twice");
        assert_eq!(live.stop_of(tap), named("prompt-1"));
    }

    /// What the pointers do next; `true` is over E-Stop.
    #[derive(Clone, Debug)]
    enum Step {
        Touch(Vec<(u64, TouchState, bool)>),
        MouseDown(bool),
        MouseUp(bool),
        /// The page is drawn again, this far down.
        Draw(f64),
        /// A finger taps this drop-down: its list opens.
        OpenList(usize),
        /// A finger taps this row of the open list.
        TapRow(usize, usize),
    }

    impl Window {
        fn step(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, step: &Step) {
            match step {
                Step::Touch(fingers) => self.touch(cx, panel, fingers),
                Step::MouseDown(true) => self.mouse_down(cx, panel),
                Step::MouseDown(false) => self.mouse_down_elsewhere(cx, panel),
                Step::MouseUp(over) => self.mouse_up(cx, panel, !over),
                Step::Draw(top) => {
                    self.top = *top;
                    self.draw(cx, panel);
                }
                Step::OpenList(list) => self.open_list(cx, panel, LISTS[*list]),
                Step::TapRow(list, row) => {
                    let rows = rows(cx, panel, LISTS[*list]);
                    let at = rows.iter().find(|(at, _)| at == row).unwrap().1.center();
                    self.tap_at(cx, panel, at);
                    self.draw(cx, panel);
                }
            }
        }

        fn tap_at(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, at: Vec2d) {
            self.touch_at(cx, panel, &[(9, TouchState::Start, at)]);
            self.touch_at(cx, panel, &[(9, TouchState::Stop, at)]);
            self.focus(cx, panel);
        }

        fn open_list(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, list: &[LiveId]) {
            let face = panel.root.widget(cx, list).area().clipped_rect(cx);
            assert!(face.size.y > 0.0, "{list:?} is out of view");
            self.tap_at(cx, panel, face.center());
            self.draw(cx, panel);
            assert!(is_open(cx, panel, list), "{list:?} did not open");
        }
    }

    fn is_open(cx: &Cx, panel: &OrchestrationPanel, list: &[LiveId]) -> bool {
        let area = panel.root.widget(cx, list).area();
        cx.fingers.sweep_lock_area() == Some(area)
    }

    /// The rows of an open list that are in view, each with its index.
    fn rows(cx: &Cx, panel: &OrchestrationPanel, list: &[LiveId]) -> Vec<(usize, Rect)> {
        let mut rows = Vec::new();
        panel.root.widget(cx, list).children(&mut |id, row| {
            let rect = row.area().clipped_rect(cx);
            if rect.size.y > 0.0 {
                rows.push((id.0 as usize, rect));
            }
        });
        rows
    }

    fn fill_list(
        cx: &mut Cx,
        panel: &OrchestrationPanel,
        list: &[LiveId],
        rows: usize,
        selected: usize,
    ) {
        let list = panel.root.drop_down(cx, list);
        list.set_labels(cx, (0..rows).map(|row| format!("row {row}")).collect());
        list.set_selected_item(cx, selected);
    }

    #[test]
    fn every_press_let_go_on_estop_stops_once_whatever_the_other_pointers_do() {
        use Step::{Draw, MouseDown, MouseUp};
        use TouchState::*;
        let touch = |fingers: &[(u64, TouchState, bool)]| Step::Touch(fingers.to_vec());
        // Each step, and whether it is the one that stops.
        type Case = (String, Vec<(Step, bool)>);
        let mut cases: Vec<Case> = Vec::new();
        for first in [true, false] {
            // The second finger listed after the first, or before it.
            let both = |one, two| {
                let mut fingers = vec![one, two];
                if !first {
                    fingers.reverse();
                }
                Step::Touch(fingers)
            };
            for over in [true, false] {
                let name = |what: &str| format!("{what}; first listed {first}; second over {over}");
                let mut case =
                    |what: &str, steps: Vec<(Step, bool)>| cases.push((name(what), steps));
                case(
                    "the second lands as the first lifts",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stop, true), (2, Start, over)), true),
                        (touch(&[(2, Stop, over)]), over),
                    ],
                );
                case(
                    "the second stays as the first lifts",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stable, true), (2, Start, over)), false),
                        (both((1, Stop, true), (2, Stable, over)), true),
                        (touch(&[(2, Stop, over)]), over),
                    ],
                );
                case(
                    "the second moves as the first lifts",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stable, true), (2, Start, over)), false),
                        (both((1, Stop, true), (2, Move, over)), true),
                        (touch(&[(2, Stop, over)]), over),
                    ],
                );
                case(
                    "the second lifts first",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stable, true), (2, Start, over)), false),
                        (both((1, Stable, true), (2, Stop, over)), over),
                        (touch(&[(1, Stop, true)]), true),
                    ],
                );
                case(
                    "both lift at once",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stable, true), (2, Start, over)), false),
                        (both((1, Stop, true), (2, Stop, over)), true),
                    ],
                );
                case(
                    "both land at once",
                    vec![
                        (both((1, Start, true), (2, Start, over)), false),
                        (both((1, Stop, true), (2, Stable, over)), true),
                        (touch(&[(2, Stop, over)]), over),
                    ],
                );
                case(
                    "the first slides off as the second lifts",
                    vec![
                        (both((1, Start, true), (2, Start, over)), false),
                        (both((1, Stop, false), (2, Stop, over)), over),
                    ],
                );
                case(
                    "the second is cancelled as the first lifts",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stable, true), (2, Start, over)), false),
                        (both((1, Stop, true), (2, Cancel, over)), true),
                    ],
                );
                case(
                    "the first is cancelled as the second lands",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Cancel, true), (2, Start, over)), false),
                        (touch(&[(2, Stop, over)]), over),
                    ],
                );
                case(
                    "the first is cancelled as the second lifts",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stable, true), (2, Start, over)), false),
                        (both((1, Cancel, true), (2, Stop, over)), over),
                    ],
                );
                case(
                    "both are cancelled",
                    vec![
                        (both((1, Start, true), (2, Start, over)), false),
                        (both((1, Cancel, true), (2, Cancel, over)), false),
                    ],
                );
                case(
                    "the first slides off as the second lands",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stop, false), (2, Start, over)), false),
                        (touch(&[(2, Stop, over)]), over),
                    ],
                );
                case(
                    "the second slides to the other side",
                    vec![
                        (touch(&[(1, Start, true)]), false),
                        (both((1, Stop, true), (2, Start, over)), true),
                        (touch(&[(2, Stop, !over)]), false),
                    ],
                );
            }
        }
        for order in [
            [1, 2, 3],
            [1, 3, 2],
            [2, 1, 3],
            [2, 3, 1],
            [3, 1, 2],
            [3, 2, 1],
        ] {
            let lift = |id| (touch(&[(id, Stop, true)]), true);
            let mut steps = vec![
                (touch(&[(1, Start, true)]), false),
                (touch(&[(1, Stable, true), (2, Start, true)]), false),
                (touch(&[(3, Start, true), (1, Move, true)]), false),
            ];
            steps.extend(order.map(lift));
            cases.push((format!("three fingers lift in the order {order:?}"), steps));
        }
        for (name, steps) in [
            (
                "a third finger taps after the first one's lift, the second still down",
                vec![
                    (touch(&[(1, Start, true)]), false),
                    (touch(&[(2, Start, true), (1, Stop, true)]), true),
                    (touch(&[(2, Stable, true), (3, Start, true)]), false),
                    (touch(&[(2, Stable, true), (3, Stop, true)]), true),
                    (touch(&[(2, Stop, true)]), true),
                ],
            ),
            (
                "the third lands as the first two lift",
                vec![
                    (touch(&[(1, Start, true), (2, Start, true)]), false),
                    (
                        touch(&[(3, Start, false), (2, Stop, true), (1, Stop, true)]),
                        true,
                    ),
                    (touch(&[(3, Stop, true)]), false),
                ],
            ),
            (
                "the page is drawn again, and moves, under the held finger",
                vec![
                    (touch(&[(1, Start, true)]), false),
                    (Draw(0.0), false),
                    (Draw(200.0), false),
                    (touch(&[(2, Start, false), (1, Stop, true)]), true),
                    (touch(&[(2, Stop, true)]), false),
                    (Draw(0.0), false),
                ],
            ),
            (
                "the mouse clicks while a finger holds it",
                vec![
                    (touch(&[(1, Start, true)]), false),
                    (MouseDown(true), false),
                    (MouseUp(true), true),
                    (touch(&[(1, Stop, true)]), true),
                ],
            ),
            (
                "a finger lifts while the mouse holds it",
                vec![
                    (MouseDown(true), false),
                    (touch(&[(1, Start, true)]), false),
                    (touch(&[(1, Stop, true)]), true),
                    (MouseUp(true), true),
                ],
            ),
            (
                "a finger holds it first, then the mouse outlasts the finger",
                vec![
                    (touch(&[(1, Start, true)]), false),
                    (MouseDown(true), false),
                    (touch(&[(1, Stop, true)]), true),
                    (MouseUp(true), true),
                ],
            ),
            (
                "the mouse slides off while a finger holds it",
                vec![
                    (touch(&[(1, Start, true)]), false),
                    (MouseDown(true), false),
                    (MouseUp(false), false),
                    (touch(&[(2, Start, false), (1, Stop, true)]), true),
                    (touch(&[(2, Stop, false)]), false),
                ],
            ),
            (
                "the mouse is pressed while the second finger, left alone, holds it",
                vec![
                    (touch(&[(1, Start, true)]), false),
                    (touch(&[(2, Start, true), (1, Stop, true)]), true),
                    (MouseDown(true), false),
                    (MouseUp(true), true),
                    (touch(&[(2, Stop, true)]), true),
                ],
            ),
        ] {
            cases.push((name.into(), steps));
        }

        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let mut wrong = Vec::new();
        for (name, steps) in cases {
            // A fresh robot.state keeps the hint on screen.
            live.show(faulted(Some("prompt-1")));
            live.draw();
            for (index, (step, stops)) in steps.iter().enumerate() {
                let before = live.gateway.params("stop").len();
                live.window.step(&mut live.cx, &mut live.panel, step);
                let stopped = live.panel.control_busy;
                settle(&mut live.panel);
                let sent = live.gateway.params("stop").split_off(before);
                assert_eq!(sent.len(), usize::from(stopped), "{name}: {step:?}");
                if stopped != *stops {
                    wrong.push(format!("{name}: step {index} stopped {stopped}"));
                } else if sent.iter().any(|stop| stop.get("recover_prompt").is_some()) {
                    wrong.push(format!("{name}: step {index} named the prompt"));
                }
            }
            // Nothing is left over: the next clean press names the prompt.
            live.press();
            if live.panel.estop_press.as_deref() != Some("prompt-1") {
                wrong.push(format!("{name}: the next mouse press is not clean"));
            }
            live.window.mouse_up(&mut live.cx, &mut live.panel, true);
            live.touch(&[(7, Start, true)]);
            if live.panel.estop_press.as_deref() != Some("prompt-1") {
                wrong.push(format!("{name}: the next touch is not clean"));
            }
            live.touch(&[(7, Cancel, true)]);
            assert!(!live.panel.control_busy, "{name}");
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn a_finger_whose_lift_was_never_seen_neither_stops_nor_blocks_a_later_press() {
        use TouchState::*;
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        live.touch(&[(1, Start, true)]);
        let stop = live.stop_of(|live| live.touch(&[(2, Start, true), (1, Stop, true)]));
        assert_eq!(stop, plain());
        // Finger 2 lifts while the page is hidden. The next update does not list it.
        assert_eq!(live.stop_of(tap), named("prompt-1"));
        // Its id comes back with a finger that lands beside the button.
        live.touch(&[(2, Start, false)]);
        live.touch(&[(2, Stop, true)]);
        assert!(!live.panel.control_busy);
    }

    #[test]
    fn a_menu_opened_during_the_press_does_not_swallow_the_stop() {
        use TouchState::*;
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let menu = live.panel.root.button(&live.cx, ids!(load)).area();
        let stop = live.stop_of(|live| {
            live.touch(&[(1, Start, true)]);
            live.cx.fingers.sweep_lock(menu);
            live.touch(&[(1, Stop, true)]);
        });
        assert_eq!(stop, plain());
        live.cx.fingers.sweep_unlock(menu);
        assert_eq!(live.stop_of(tap), named("prompt-1"));
    }

    #[test]
    fn a_mouse_press_the_host_cancels_neither_stops_nor_blocks_a_later_press() {
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        live.press();
        let digit_id = live_id!(mouse).into();
        live.cx.fingers.cancel_digit(digit_id);
        let cancel = Event::FingerCancel(FingerCancelEvent {
            window_id: WINDOW,
            digit_id,
            device: DigitDevice::Mouse {
                button: MouseButton::PRIMARY,
            },
            abs: Vec2d::default(),
            time: live.window.time,
            modifiers: KeyModifiers::default(),
        });
        live.window.send(&mut live.cx, &mut live.panel, &cancel);
        live.cx.fingers.first_mouse_button = None;
        assert!(!live.panel.control_busy);
        assert_eq!(live.stop_of(tap), named("prompt-1"));
    }

    /// The page in a 1024x768 window, the smallest Studio is checked at, with the sidebar at its
    /// widest (328 px) and 152 px of header, flow bar, tabs and node strip.
    const SMALL: Vec2d = Vec2d { x: 696.0, y: 616.0 };

    impl Live {
        /// The page drawn at `size`, with the recovery hint due.
        fn sized(size: Vec2d) -> Self {
            let mut live = live(HashMap::new());
            live.window.size = size;
            live.show(faulted(Some("prompt-1")));
            live.draw();
            live
        }

        fn rect(&self, path: &[LiveId]) -> Rect {
            self.panel.root.widget(&self.cx, path).area().rect(&self.cx)
        }

        /// Whether the widget is drawn, and all of it inside the page.
        fn in_view(&self, path: &[LiveId]) -> bool {
            let (rect, size) = (self.rect(path), self.window.size);
            rect.size.x > 0.0
                && rect.size.y > 0.0
                && rect.pos.x >= 0.0
                && rect.pos.y >= 0.0
                && rect.pos.x + rect.size.x <= size.x
                && rect.pos.y + rect.size.y <= size.y
        }

        /// The hint counts as drawn only where the operator sees it.
        fn assert_hint_in_view(&self) {
            assert_eq!(
                self.panel.drawn_prompt(&self.cx).as_deref(),
                Some("prompt-1")
            );
            for path in [ids!(recover_hint), ids!(recover_hint_text)] {
                assert!(self.in_view(path), "the hint is at {:?}", self.rect(path));
            }
        }

        /// A finger flicks the page up, away from E-Stop: the page coasts afterwards.
        fn flick(&mut self) {
            use TouchState::*;
            let before = self.rect(ids!(load)).pos.y;
            let size = self.window.size;
            let from = dvec2(size.x * 0.5, size.y - 20.0);
            let at = |up: f64| from - dvec2(0.0, up);
            let step = std::mem::replace(&mut self.window.step, 0.01);
            let (cx, panel) = (&mut self.cx, &mut self.panel);
            self.window.touch_at(cx, panel, &[(1, Start, from)]);
            for up in 1..8 {
                let at = at(10.0 * f64::from(up));
                self.window.touch_at(cx, panel, &[(1, Move, at)]);
            }
            self.window.touch_at(cx, panel, &[(1, Stop, at(80.0))]);
            self.window.step = step;
            self.draw();
            assert!(
                self.rect(ids!(load)).pos.y < before - 10.0,
                "the page did not scroll"
            );
        }

        fn scroll(&mut self, phase: ScrollPhase, by: f64) {
            self.window.time += 0.01;
            let size = self.window.size;
            let event = Event::Scroll(ScrollEvent {
                window_id: WINDOW,
                scroll: dvec2(0.0, by),
                abs: size * 0.5,
                modifiers: KeyModifiers::default(),
                handled_x: std::cell::Cell::new(false),
                handled_y: std::cell::Cell::new(false),
                is_mouse: false,
                time: self.window.time,
                phase,
            });
            self.window.send(&mut self.cx, &mut self.panel, &event);
        }
    }

    #[test]
    fn a_tap_on_estop_stops_while_the_page_coasts_after_a_flick() {
        let mut live = Live::sized(dvec2(PAGE.x, 700.0));
        live.flick();
        live.window.step = 0.02;
        assert_eq!(live.stop_of(tap), named("prompt-1"));
    }

    #[test]
    fn a_click_on_estop_stops_during_trackpad_momentum() {
        let mut live = Live::sized(dvec2(PAGE.x, 700.0));
        let before = live.rect(ids!(load)).pos.y;
        live.scroll(ScrollPhase::Began, 0.0);
        for _ in 0..3 {
            live.scroll(ScrollPhase::Changed, 10.0);
        }
        live.scroll(ScrollPhase::Ended, 0.0);
        live.scroll(ScrollPhase::Momentum, 10.0);
        live.draw();
        assert!(
            live.rect(ids!(load)).pos.y < before - 10.0,
            "the page did not scroll"
        );
        // The click comes 10 ms later.
        live.window.time -= 0.99;
        assert_eq!(live.click(), named("prompt-1"));
    }

    #[test]
    fn estop_and_the_hint_stay_in_view_at_the_end_of_the_page() {
        for size in [dvec2(PAGE.x, 700.0), SMALL] {
            let mut live = Live::sized(size);
            let estop = live.rect(ids!(estop));
            for _ in 0..4 {
                live.scroll(ScrollPhase::None, 2000.0);
                live.draw();
            }
            assert!(live.in_view(ids!(review)), "the page is not at its end");
            assert!(
                live.in_view(ids!(estop)),
                "E-Stop is at {:?}",
                live.rect(ids!(estop))
            );
            assert_eq!(live.rect(ids!(estop)), estop);
            live.assert_hint_in_view();
            assert_eq!(live.click(), named("prompt-1"));
            assert_eq!(live.stop_of(tap), named("prompt-1"));
        }
    }

    #[test]
    fn estop_is_whole_and_covers_nothing_in_a_small_window() {
        let alone = {
            let (cx, panel, _) = offline();
            panel.root.button(&cx, ids!(estop)).area().rect(&cx)
        };
        // As large as in the row it came from.
        assert!(alone.size.x >= 68.9 && alone.size.y >= 27.5, "{alone:?}");
        for size in [SMALL, dvec2(480.0, 320.0), dvec2(320.0, 240.0)] {
            let mut live = Live::sized(size);
            assert!(
                live.in_view(ids!(estop)),
                "{size:?}: {:?}",
                live.rect(ids!(estop))
            );
            // The hint coming up neither moves nor shrinks it.
            assert_eq!(live.rect(ids!(estop)), alone, "{size:?}");
            live.assert_hint_in_view();
            for scrolled in [0.0, 150.0, 2000.0] {
                live.scroll(ScrollPhase::None, scrolled);
                live.draw();
                let estop = live.rect(ids!(estop));
                let hint = live.rect(ids!(recover_hint));
                assert!(!estop.intersects(hint));
                for path in [
                    ids!(cloud_url),
                    ids!(load),
                    ids!(task_picker),
                    ids!(claim),
                    ids!(task_progress),
                    ids!(link),
                    ids!(gateway_url),
                    ids!(arp_connect),
                    ids!(lease),
                    ids!(reset),
                    ids!(mode),
                    ids!(enable),
                    ids!(release),
                    ids!(control_status),
                    ids!(calibrate),
                    ids!(start),
                    ids!(stop),
                    ids!(live_view),
                    ids!(upload),
                    ids!(review),
                ] {
                    let shown = live
                        .panel
                        .root
                        .widget(&live.cx, path)
                        .area()
                        .clipped_rect(&live.cx);
                    let empty = shown.size.x <= 0.0 || shown.size.y <= 0.0;
                    assert!(
                        empty || !(shown.intersects(estop) || shown.intersects(hint)),
                        "{size:?}, scrolled by {scrolled}: {path:?} at {shown:?}"
                    );
                }
            }
            assert_eq!(live.click(), named("prompt-1"), "{size:?}");
            assert_eq!(live.stop_of(tap), named("prompt-1"), "{size:?}");
        }
    }

    #[test]
    fn a_press_that_slides_on_estop_never_scrolls_the_page() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = offline();
        window.size.y = 700.0;
        window.draw(&mut cx, &panel);
        let estop = panel.root.button(&cx, ids!(estop)).area().rect(&cx);
        let page = |cx: &Cx, panel: &OrchestrationPanel| {
            panel.root.button(cx, ids!(load)).area().rect(cx).pos.y
        };
        let before = page(&cx, &panel);
        let (top, bottom) = (estop.pos.y + 2.0, estop.pos.y + estop.size.y - 2.0);
        for (lift, stops) in [(top, true), (top - 60.0, false)] {
            panel.control_busy = false;
            let at = |y: f64| dvec2(estop.pos.x + estop.size.x * 0.5, y);
            window.touch_at(&mut cx, &mut panel, &[(1, Start, at(bottom))]);
            for part in [0.3, 0.6, 1.0] {
                let y = bottom + (lift - bottom) * part;
                window.touch_at(&mut cx, &mut panel, &[(1, Move, at(y))]);
                window.draw(&mut cx, &panel);
            }
            let area = panel.root.button(&cx, ids!(estop)).area();
            assert!(cx.fingers.is_area_captured(area), "another widget took it");
            window.touch_at(&mut cx, &mut panel, &[(1, Stop, at(lift))]);
            window.draw(&mut cx, &panel);
            assert_eq!(page(&cx, &panel), before, "the page scrolled");
            assert_eq!(panel.control_busy, stops);
        }
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_press_another_widget_takes_over_still_stops_when_let_go_on_estop() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = offline();
        window.touch(&mut cx, &mut panel, &[(1, Start, true)]);
        cx.fingers
            .cancel_digit_except(live_id_num!(touch, 1_u64).into(), Area::Empty);
        window.touch(&mut cx, &mut panel, &[(1, Stable, true)]);
        let area = panel.root.button(&cx, ids!(estop)).area();
        assert!(!cx.fingers.is_area_captured(area));
        assert!(!panel.control_busy);
        window.touch(&mut cx, &mut panel, &[(1, Stop, true)]);
        assert!(panel.control_busy);
        panel.control.take().unwrap().shutdown();
    }

    impl Live {
        /// Scroll until the drop-down's middle is this far down the page, as far as it goes.
        fn scroll_to(&mut self, list: &[LiveId], down: f64) {
            let rect = self.rect(list);
            self.scroll(ScrollPhase::None, rect.center().y - down);
            self.draw();
            // A list in view can be opened once the scrolling has settled.
            self.window.time += 5.0;
        }

        fn open_list(&mut self, list: &[LiveId], rows: usize, selected: usize) {
            fill_list(&mut self.cx, &self.panel, list, rows, selected);
            self.window.open_list(&mut self.cx, &mut self.panel, list);
        }

        fn is_open(&self, list: &[LiveId]) -> bool {
            is_open(&self.cx, &self.panel, list)
        }

        fn selected(&self, list: &[LiveId]) -> usize {
            self.panel.root.drop_down(&self.cx, list).selected_item()
        }
    }

    #[test]
    fn a_press_on_estop_stops_and_closes_an_open_list_without_choosing_from_it() {
        let mut wrong = Vec::new();
        for (size, over) in [
            (dvec2(PAGE.x, 700.0), false),
            (SMALL, false),
            (dvec2(SMALL.x, 400.0), true),
        ] {
            let mut live = Live::sized(size);
            // With the preview shown, the camera list can be scrolled up to the bar too.
            let preview = live.panel.root.widget(&live.cx, ids!(preview));
            preview.set_visible(&mut live.cx, true);
            live.draw();
            for list in LISTS {
                if over {
                    // Where Makepad puts it by default: the selected row on the drop-down, and the
                    // rows before it up over E-Stop.
                    let mut list = live.panel.root.widget(&live.cx, list);
                    let cx = &mut live.cx;
                    script_apply_eval!(cx, list, {
                        popup_menu_position: mod.widgets.PopupMenuPosition.OnSelected
                    });
                }
                for rows_in_it in [3, 40] {
                    for mouse in [false, true] {
                        let case = format!(
                            "{size:?}, {list:?}, {rows_in_it} rows, over it {over}, mouse {mouse}"
                        );
                        let selected = rows_in_it * 3 / 4;
                        // A fresh robot.state keeps the hint on screen.
                        live.show(faulted(Some("prompt-1")));
                        live.scroll_to(list, size.y * 0.25);
                        live.open_list(list, rows_in_it, selected);
                        let estop = live.rect(ids!(estop)).center();
                        let covered = rows(&live.cx, &live.panel, list)
                            .iter()
                            .any(|(_, row)| row.contains(estop));
                        if covered && !over {
                            wrong.push(format!("{case}: the list lies over E-Stop"));
                        }
                        // The mode list is drawn right of E-Stop, whatever its height.
                        if over && rows_in_it == 40 && list != ids!(mode) {
                            assert!(covered, "{case}");
                        }
                        let before = live.gateway.params("stop").len();
                        if mouse {
                            live.press();
                        } else {
                            live.touch(&[(1, TouchState::Start, true)]);
                        }
                        if live.is_open(list) {
                            wrong.push(format!("{case}: the press left the list open"));
                        }
                        assert!(
                            !live.panel.control_busy,
                            "{case}: stopped before the release"
                        );
                        if mouse {
                            live.release();
                        } else {
                            live.touch(&[(1, TouchState::Stop, true)]);
                        }
                        settle(&mut live.panel);
                        let stops = live.gateway.params("stop").split_off(before);
                        if stops.len() != 1 || stops[0].get("recover_prompt").is_some() {
                            wrong.push(format!("{case}: {stops:?}"));
                        }
                        if live.selected(list) != selected {
                            wrong.push(format!("{case}: chose row {}", live.selected(list)));
                        }
                        // Close it where E-Stop did not.
                        live.draw();
                        if live.is_open(list) {
                            live.press();
                            live.release();
                            settle(&mut live.panel);
                            live.draw();
                        }
                    }
                }
            }
            // The next press, with no list in the way, names the prompt again.
            live.show(faulted(Some("prompt-1")));
            live.draw();
            assert_eq!(live.stop_of(tap), named("prompt-1"));
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    }

    impl Live {
        /// The lowest edge of what the pinned bar shows.
        fn bar_end(&self) -> f64 {
            let parts = [ids!(estop), ids!(recover_hint)].map(|path| self.rect(path));
            let ends = parts.map(|rect| rect.pos.y + rect.size.y);
            ends[0].max(ends[1])
        }

        /// How far the rows of the open list in view are clear of the bar.
        fn list_below_bar(&self, list: &[LiveId]) -> f64 {
            let rows = rows(&self.cx, &self.panel, list);
            assert!(!rows.is_empty(), "{list:?} shows no row");
            let top = rows
                .iter()
                .map(|(_, row)| row.pos.y)
                .fold(f64::MAX, f64::min);
            top - self.bar_end()
        }
    }

    #[test]
    fn an_open_list_is_never_drawn_over_the_pinned_bar() {
        let mut wrong = Vec::new();
        let mut opened = [0; 3];
        for size in [
            dvec2(PAGE.x, 700.0),
            SMALL,
            dvec2(480.0, 320.0),
            dvec2(320.0, 240.0),
        ] {
            let mut live = Live::sized(size);
            for (index, list) in LISTS.into_iter().enumerate() {
                for down in [0.25, 0.5, 0.75, 1.0] {
                    for (rows_in_it, selected) in [(2, 1), (8, 7), (40, 0), (40, 30)] {
                        let case = format!("{size:?}, {list:?} at {down}, {rows_in_it} rows");
                        live.scroll_to(list, size.y * down);
                        let face = live.panel.root.widget(&live.cx, list).area();
                        let in_view = face.clipped_rect(&live.cx);
                        if in_view.size.y < 4.0 || in_view.size.x < 4.0 {
                            continue;
                        }
                        live.open_list(list, rows_in_it, selected);
                        opened[index] += 1;
                        let clear = live.list_below_bar(list);
                        if clear < 0.0 {
                            wrong.push(format!("{case}: {clear}"));
                        }
                        let shown = rows(&live.cx, &live.panel, list);
                        if !shown.iter().any(|(row, _)| *row == selected) {
                            wrong.push(format!("{case}: row {selected} is not in view"));
                        }
                        // A lower window, with the list still open: right by its second frame.
                        live.window.size.y *= 0.7;
                        live.draw();
                        live.cx.new_draw_event = DrawEvent::default();
                        let (cx, panel) = (&mut live.cx, &mut live.panel);
                        live.window.send(cx, panel, &Event::Signal);
                        if live.cx.new_draw_event.will_redraw() {
                            live.draw();
                        }
                        let clear = live.list_below_bar(list);
                        if clear < 0.0 {
                            wrong.push(format!("{case}, lower window: {clear}"));
                        }
                        live.window.size = size;
                        live.draw();
                        live.panel
                            .root
                            .drop_down(&live.cx, list)
                            .borrow_mut()
                            .unwrap()
                            .set_closed(&mut live.cx);
                        live.draw();
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
        assert!(opened.iter().all(|opened| *opened >= 32), "{opened:?}");
    }

    #[test]
    fn choosing_from_a_list_and_closing_it_elsewhere_work_as_before() {
        let mut live = Live::sized(dvec2(PAGE.x, 700.0));
        for list in LISTS {
            for mouse in [false, true] {
                // A fresh robot.state keeps the modes.
                live.show(faulted(Some("prompt-1")));
                live.scroll_to(list, 300.0);
                live.open_list(list, 40, 5);
                let (row, rect) = rows(&live.cx, &live.panel, list)
                    .into_iter()
                    .find(|(row, _)| *row == 7)
                    .unwrap();
                let (cx, panel) = (&mut live.cx, &mut live.panel);
                if mouse {
                    live.window.click_at(cx, panel, rect.center());
                } else {
                    live.window.tap_at(cx, panel, rect.center());
                }
                assert!(!live.is_open(list), "{list:?}, mouse {mouse}");
                assert_eq!(live.selected(list), row, "{list:?}, mouse {mouse}");
                live.draw();
                // Beside the list: a mouse press closes it, a touch does not.
                live.open_list(list, 40, 5);
                let beside = dvec2(PAGE.x - 8.0, 690.0);
                let (cx, panel) = (&mut live.cx, &mut live.panel);
                live.window.tap_at(cx, panel, beside);
                assert!(live.is_open(list));
                let (cx, panel) = (&mut live.cx, &mut live.panel);
                live.window.click_at(cx, panel, beside);
                assert!(!live.is_open(list));
                assert_eq!(live.selected(list), 5);
                assert!(!live.panel.control_busy);
                live.draw();
            }
        }
    }

    #[test]
    fn a_list_opened_as_estop_is_pressed_closes_when_the_press_ends() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = offline();
        for list in LISTS {
            fill_list(&mut cx, &panel, list, 3, 0);
            for first in [true, false] {
                window.draw(&mut cx, &panel);
                let estop = window.estop_center(&mut cx, &panel);
                let face = panel.root.widget(&cx, list).area().rect(&cx).center();
                let mut both = vec![(1, Start, estop), (2, Start, face)];
                if !first {
                    both.reverse();
                }
                panel.control_busy = false;
                window.touch_at(&mut cx, &mut panel, &both);
                assert!(is_open(&cx, &panel, list), "{list:?}, E-Stop first {first}");
                window.draw(&mut cx, &panel);
                window.touch_at(&mut cx, &mut panel, &[(1, Stop, estop), (2, Stable, face)]);
                assert!(panel.control_busy, "{list:?}, E-Stop first {first}");
                assert!(
                    !is_open(&cx, &panel, list),
                    "{list:?}, E-Stop first {first}"
                );
                panel.control_busy = false;
                window.touch_at(&mut cx, &mut panel, &[(2, Stop, face)]);
                assert!(!panel.control_busy);
            }
        }
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_finger_on_the_list_that_estop_closes_presses_nothing_under_it() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = offline();
        let under: [&[LiveId]; 3] = [ids!(review), ids!(discard), ids!(upload)];
        fill_list(&mut cx, &panel, ids!(camera), 12, 0);
        for first in [true, false] {
            window.draw(&mut cx, &panel);
            window.open_list(&mut cx, &mut panel, ids!(camera));
            let estop = window.estop_center(&mut cx, &panel);
            let row = under
                .iter()
                .map(|path| panel.root.widget(&cx, path).area().rect(&cx).center())
                .find(|at| {
                    let rows = rows(&cx, &panel, ids!(camera));
                    rows.iter().any(|(_, row)| row.contains(*at))
                })
                .expect("no button under the list");
            let mut both = vec![(1, Start, estop), (2, Start, row)];
            if !first {
                both.reverse();
            }
            panel.control_busy = false;
            window.touch_at(&mut cx, &mut panel, &both);
            assert!(!is_open(&cx, &panel, ids!(camera)));
            let taken = cx.fingers.touch_capture_area(2);
            for path in under {
                let area = panel.root.widget(&cx, path).area();
                assert_ne!(taken, Some(area), "pressed {path:?}");
            }
            window.touch_at(&mut cx, &mut panel, &[(1, Stop, estop), (2, Stop, row)]);
            assert!(panel.control_busy);
            let camera = panel.root.drop_down(&cx, ids!(camera));
            assert_eq!(camera.selected_item(), 0);
        }
        panel.control.take().unwrap().shutdown();
    }

    /// A panel whose E-Stop is enabled, without a gateway behind it.
    fn offline() -> (Cx, OrchestrationPanel, Window) {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        idle_control(&mut panel);
        panel.render(&mut cx, now);
        let mut window = Window::new(&mut cx);
        window.draw(&mut cx, &panel);
        assert!(enabled(&cx, &panel, ids!(estop)));
        (cx, panel, window)
    }

    #[test]
    fn random_pointers_stop_exactly_once_per_press_let_go_on_estop() {
        std::thread::scope(|scope| {
            for seed in 1..=4 {
                scope.spawn(move || random_pointers(seed, 1000));
            }
        });
    }

    fn random_pointers(seed: u64, sequences: u32) {
        use TouchState::*;
        const MOUSE: u64 = 0;
        let (mut cx, mut panel, mut window) = offline();
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut below = |n: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random >> 16) % n
        };
        // The long lists, opened at a row far down.
        let mut selected = [30, 30, 1];
        for (list, rows) in LISTS.into_iter().zip([40, 40, 3]) {
            let at = LISTS.iter().position(|other| *other == list).unwrap();
            fill_list(&mut cx, &panel, list, rows, selected[at]);
        }
        window.draw(&mut cx, &panel);
        let (mut stops, mut shared, mut closed, mut chosen) = (0, 0, 0, 0);
        for sequence in 0..sequences {
            // The pointers that are down, and whether each pressed inside the button.
            let mut down: HashMap<u64, bool> = HashMap::new();
            // A list left open stays open for the next sequence.
            let mut open = (0..3).find(|list| is_open(&cx, &panel, LISTS[*list]));
            let mut trace = Vec::new();
            let length = 4 + below(10);
            for index in 0.. {
                // At the end every pointer still down lifts somewhere.
                let ending = index >= length;
                if ending && down.is_empty() {
                    break;
                }
                let over = below(3) > 0;
                let mut lifted = 0;
                let was_open = open;
                let on_estop = down.values().filter(|on_it| **on_it).count();
                let step = match below(28) {
                    0 if !ending => Step::Draw(below(4) as f64 * 100.0),
                    24..=27 if !ending => match open {
                        None => {
                            let list = below(3) as usize;
                            open = Some(list);
                            Step::OpenList(list)
                        }
                        Some(list) => {
                            let rows = rows(&cx, &panel, LISTS[list]);
                            let row = rows[below(rows.len() as u64) as usize].0;
                            selected[list] = row;
                            chosen += 1;
                            open = None;
                            Step::TapRow(list, row)
                        }
                    },
                    1..=6 if down.contains_key(&MOUSE) => {
                        lifted += u64::from(down.remove(&MOUSE) == Some(true) && over);
                        Step::MouseUp(over)
                    }
                    1..=3 if !ending => {
                        down.insert(MOUSE, over);
                        Step::MouseDown(over)
                    }
                    _ => {
                        let mut fingers = Vec::new();
                        for uid in 1..=3 {
                            let over = below(3) > 0;
                            let state = match (down.get(&uid), below(4)) {
                                (None, 0 | 1) if !ending => Start,
                                (None, _) => continue,
                                (Some(_), 0) => Stable,
                                (Some(_), 1) => Move,
                                (Some(_), 2) => Stop,
                                (Some(_), _) if below(3) == 0 => Cancel,
                                (Some(_), _) => Stop,
                            };
                            match state {
                                Start => {
                                    down.insert(uid, over);
                                }
                                Stop => {
                                    lifted += u64::from(down.remove(&uid) == Some(true) && over);
                                }
                                Cancel => {
                                    down.remove(&uid);
                                }
                                _ => {}
                            }
                            let at = below(fingers.len() as u64 + 1) as usize;
                            fingers.insert(at, (uid, state, over));
                        }
                        if fingers.is_empty() {
                            continue;
                        }
                        Step::Touch(fingers)
                    }
                };
                // As before: Makepad also clicks when the mouse is let go over a button a finger
                // holds, wherever the mouse was pressed. Not while a list is open.
                let area = panel.root.button(&cx, ids!(estop)).area();
                let dragged_on = matches!(step, Step::MouseUp(true))
                    && cx.fingers.is_area_captured(area)
                    && was_open.is_none();
                // A press on E-Stop closes an open list, at the latest when it ends, and so does a
                // mouse press anywhere beside the list.
                let landed = match &step {
                    Step::Touch(fingers) => fingers
                        .iter()
                        .any(|(_, state, over)| *state == Start && *over),
                    Step::MouseDown(_) => true,
                    _ => false,
                };
                if landed || down.values().filter(|on_it| **on_it).count() < on_estop {
                    closed += u32::from(open.is_some());
                    open = None;
                }
                panel.control_busy = false;
                trace.push(step.clone());
                window.step(&mut cx, &mut panel, &step);
                assert_eq!(
                    panel.control_busy,
                    lifted > 0 || dragged_on,
                    "seed {seed}, sequence {sequence}, after {trace:?}"
                );
                let now_open = (0..3).find(|list| is_open(&cx, &panel, LISTS[*list]));
                assert_eq!(
                    now_open, open,
                    "seed {seed}, sequence {sequence}, the open list after {trace:?}"
                );
                for (list, row) in LISTS.into_iter().zip(selected) {
                    assert_eq!(
                        panel.root.drop_down(&cx, list).selected_item(),
                        row,
                        "seed {seed}, sequence {sequence}, {list:?} after {trace:?}"
                    );
                }
                stops += u32::from(panel.control_busy);
                shared += u32::from(lifted > 1);
            }
        }
        // The sequences reach what they are for.
        assert!(
            stops > sequences
                && shared > sequences / 20
                && closed > sequences / 5
                && chosen > sequences / 10,
            "{stops} stops, {shared} shared, {closed} lists closed, {chosen} rows chosen"
        );
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_tap_on_a_moving_estop_stops_with_and_without_a_second_finger() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = offline();
        let mut stopped = Vec::new();
        for (step, second, stays) in [
            (0.1, false, true),
            (0.1, true, true),
            (1.0, false, true),
            (1.0, true, true),
            (1.0, false, false),
            (1.0, true, false),
        ] {
            window.step = step;
            let pressed = window.estop_center(&mut cx, &panel);
            window.touch_at(&mut cx, &mut panel, &[(1, Start, pressed)]);
            window.top = 300.0;
            window.draw(&mut cx, &panel);
            let moved = window.estop_center(&mut cx, &panel);
            assert!(moved.y > pressed.y + 100.0);
            let lift = (1, Stop, if stays { pressed } else { moved });
            let mut fingers = vec![lift];
            if second {
                fingers.insert(0, (2, Start, moved + dvec2(0.0, 900.0)));
            }
            panel.control_busy = false;
            window.touch_at(&mut cx, &mut panel, &fingers);
            stopped.push(panel.control_busy);
            window.touch_at(&mut cx, &mut panel, &[(2, Stop, pressed)]);
            window.top = 0.0;
            window.draw(&mut cx, &panel);
        }
        // Makepad takes a short tap that kept still as a click, though the button moved away.
        assert_eq!(stopped, [true, true, false, false, true, true]);
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_press_estop_never_had_or_cannot_act_on_stops_nothing() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = offline();
        let other = panel.root.button(&cx, ids!(load)).area();
        assert!(!other.is_empty());
        let mut press = |cx: &mut Cx, panel: &mut OrchestrationPanel, taken, locked, enabled| {
            panel.control_busy = false;
            window.taken = taken;
            if locked {
                cx.fingers.sweep_lock(other);
            }
            window.touch(cx, panel, &[(1, Start, true)]);
            window.taken = Area::Empty;
            cx.fingers.sweep_unlock(other);
            panel.root.button(cx, ids!(estop)).set_enabled(cx, enabled);
            // The second finger hides the lift from Makepad.
            window.touch(cx, panel, &[(2, Start, false), (1, Stop, true)]);
            window.touch(cx, panel, &[(2, Stop, false)]);
            panel.root.button(cx, ids!(estop)).set_enabled(cx, true);
            panel.control_busy
        };
        assert!(press(&mut cx, &mut panel, Area::Empty, false, true));
        assert!(
            !press(&mut cx, &mut panel, other, false, true),
            "taken by another widget"
        );
        assert!(
            !press(&mut cx, &mut panel, Area::Empty, true, true),
            "under an open menu"
        );
        assert!(
            !press(&mut cx, &mut panel, Area::Empty, false, false),
            "disabled"
        );
        assert!(press(&mut cx, &mut panel, Area::Empty, false, true));
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_new_prompt_id_alone_requests_a_redraw() {
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let mut redraws = |prompt| {
            live.cx.new_draw_event = DrawEvent::default();
            live.panel
                .root
                .widget(&live.cx, ids!(recover_hint))
                .borrow_mut::<RecoverHint>()
                .unwrap()
                .show(&mut live.cx, Some(prompt));
            live.cx.new_draw_event.will_redraw()
        };
        assert!(!redraws("prompt-1"));
        assert!(redraws("prompt-2"));
    }

    #[test]
    fn heartbeat_failure_and_reset_stops_never_carry_prompt_through_the_control_link() {
        let mut live = live(HashMap::new());
        let now = Instant::now();
        live.panel
            .apply_robot_state(&mut live.cx, faulted(Some("prompt-1")), now);
        live.panel.render(&mut live.cx, now);
        live.draw();
        // `stop()` (heartbeat failure, gate latch, Studio's own stops) never names the prompt,
        // even with the hint drawn.
        live.panel.control.as_ref().unwrap().stop();
        wait_for("the stop", || !live.gateway.params("stop").is_empty());
        // The gate latching on its own: Studio follows with stop(), not the operator's Stop.
        let later = now + Duration::from_millis(1500);
        let latched = RobotStateMsg {
            gate_state: GateState::Estopped,
            ..faulted(Some("prompt-1"))
        };
        live.panel.model.estopped = false;
        live.panel.model.arp = ArpState::LeaseHeld;
        live.panel.model.control_settled_at = Some(now);
        live.panel.apply_robot_state(&mut live.cx, latched, later);
        assert!(live.panel.model.estopped);
        wait_for("the second stop", || live.gateway.params("stop").len() >= 2);
        settle(&mut live.panel);
        for stop in live.gateway.params("stop") {
            assert!(stop.get("recover_prompt").is_none(), "{stop}");
        }
    }

    #[test]
    fn stop_unconfirmed_in_fault_is_expected_and_keeps_the_hint() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let stop = |stop_unconfirmed| ControlUpdate {
            action: Some(ControlAction::Estop),
            generation: 0,
            state: ArpState::Estopped,
            stopping: false,
            result: Err("The gateway stop was unconfirmed".into()),
            connected: false,
            capabilities: None,
            pending_enable: None,
            handback: None,
            stop_unconfirmed,
        };
        panel.apply_robot_state(&mut cx, faulted(Some("prompt-1")), now);
        panel.apply_control_update(stop(true), now);
        assert_eq!(
            panel.control_status,
            "Stop sent. The robot is in a fault and has not confirmed the E-stop yet"
        );
        panel.render(&mut cx, now);
        assert!(visible(&cx, &panel, ids!(recover_hint)));
        // Outside a fault it is still an incomplete E-stop confirmation.
        let (_cx, mut panel) = panel_fixture(now);
        panel.apply_control_update(stop(true), now);
        assert!(
            panel
                .control_status
                .starts_with("E-stop confirmation incomplete."),
            "{}",
            panel.control_status
        );
    }

    #[test]
    fn autofilled_device_id_is_read_only_until_change() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let read_only = |cx: &Cx, panel: &OrchestrationPanel| {
            panel
                .root
                .text_input(cx, ids!(device_id))
                .borrow()
                .unwrap()
                .is_read_only()
        };
        assert!(!read_only(&cx, &panel));
        assert!(!visible(&cx, &panel, ids!(device_change)));
        let mut assigned = panel.model.task.clone().unwrap();
        assigned.device_id = Some("g1-lab-01".into());
        let mut open = assigned.clone();
        open.device_id = None;
        panel.tasks = vec![open, assigned];
        // A task without a device leaves the field as it is.
        panel.select_task(&mut cx, 0);
        assert!(!read_only(&cx, &panel));
        panel.select_task(&mut cx, 1);
        assert_eq!(panel.read(&mut cx, ids!(device_id)), "g1-lab-01");
        assert!(read_only(&cx, &panel));
        assert!(visible(&cx, &panel, ids!(device_change)));
        panel.change_device_id(&mut cx);
        assert_eq!(panel.read(&mut cx, ids!(device_id)), "");
        assert!(!read_only(&cx, &panel));
        assert!(!visible(&cx, &panel, ids!(device_change)));
    }

    #[test]
    fn task_without_a_device_clears_only_an_auto_filled_device_id() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        let mut assigned = panel.model.task.clone().unwrap();
        assigned.device_id = Some("g1-lab-01".into());
        let mut open = assigned.clone();
        open.device_id = None;
        panel.tasks = vec![open, assigned];
        panel.select_task(&mut cx, 1);
        panel.select_task(&mut cx, 0);
        let input = panel.root.text_input(&cx, ids!(device_id));
        assert_eq!(input.text(), "");
        assert!(!input.borrow().unwrap().is_read_only());
        assert!(!visible(&cx, &panel, ids!(device_change)));
        // Typed by the operator: kept.
        input.set_text(&mut cx, "g1-typed");
        panel.select_task(&mut cx, 0);
        assert_eq!(input.text(), "g1-typed");
    }

    #[test]
    fn local_save_status_text_says_saving_locally() {
        for (local, expected) in [
            (true, "Saving locally…"),
            (false, "Uploading from the robot…"),
        ] {
            let now = Instant::now();
            let (_cx, mut panel, uuid) = panel_in(GuidedState::ReviewReady, now);
            if local {
                let task = panel.model.task.clone().unwrap();
                panel.model.local = true;
                assert_eq!(panel.model.task.as_ref(), Some(&task));
            }
            panel.pending_episode = Some(panel.model.prepare(EpisodeAction::Upload, now).unwrap());
            panel.apply_recorder_status(episode_status(RecorderState::Uploading, &uuid), now);
            assert_eq!(panel.message, expected, "local={local}");
        }
    }
}
