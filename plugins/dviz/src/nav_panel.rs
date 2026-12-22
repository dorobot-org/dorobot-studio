//! The `dviz_nav` panel: the navigation scene on an RViz-style 2D map, with
//! the nav status line above it and a legend whose check boxes switch each
//! layer. Its toolbar has, from the left, the E-STOP and Disarm buttons (they
//! send on the press), Fit map, Follow robot and the 2D Pose Estimate and 2D
//! Goal Pose tools (used on the map, greyed while the robot cannot take
//! them); under the status line, the last command's receipt and why the
//! tools are off.
//!
//! Like `dviz_view`, the panel only holds a handle to the process-wide
//! [`DvizSession`] and reads a fresh snapshot on every `sync` (the host syncs
//! the visible panel about ten times a second). Nothing here waits on the
//! network: commands are handed to [`DvizSession::send_command`], which
//! returns at once. Connecting is done in the `dviz_view` panel.

mod console_layout;

use crate::{
    map_view::{console_layer_color, layer_color},
    nav_tools::{
        availability_is_warning, availability_text, command_is_error, command_text,
        tool_availability, Availability, ToolInputs, ToolKind,
    },
    view_panel::theme_due,
    DvizMap2DWidgetRefExt, DvizSession, NavCommand, NavLayers, NavScene, SessionSnapshot,
};
use dorobot_studio_core::{
    api::Backend,
    ui::frame::{self, Themed},
};
use dorobot_studio_plugin::*;
use dviz_protocol::{nav_entities, nav_status_parts, NavStatus};
use std::time::{Duration, Instant};

/// A status older than this is stale.
const STALE_AFTER: Duration = Duration::from_secs(2);
/// How long a tool's hint stays on the reason line.
const HINT_FOR: Duration = Duration::from_secs(2);

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    // The status line: the panel's ink, grey while the status is stale.
    mod.widgets.DvizNavStatus = mod.widgets.DvizLabel{
        draw_text +: {
            stale: instance(0.0)
            get_color: fn() {
                let ink = mix(#xF5F5F7, #x1C1C1E, self.light)   // INK_D, INK_L
                return mix(ink, #x8E8E93, self.stale)            // FAINT
            }
        }
    }
    // The last command's receipt: the panel's ink, red while it failed.
    mod.widgets.DvizNavCommand = mod.widgets.DvizLabel{
        draw_text +: {
            error: instance(0.0)
            get_color: fn() {
                let ink = mix(#xF5F5F7, #x1C1C1E, self.light)   // INK_D, INK_L
                let red = mix(#xFF453A, #xD70015, self.light)    // error receipt red
                return mix(ink, red, self.error)
            }
        }
    }
    // A layer's colour in the legend.
    mod.widgets.DvizSwatch = mod.widgets.SolidView{width: 14 height: 10}
}

/// Every part of the panel that draws text or a ground, by path from its
/// root, and which of its draws carry `light`. The Follow and tool buttons
/// are themed with their selection (`sync_follow_button`,
/// `sync_tool_buttons`). The map is not themed: its canvas is the same dark
/// grey in both themes, as RViz's.
const THEMED: &[(&[LiveId], Themed)] = &[
    (ids!(heading), Themed::Text),
    (ids!(fit), Themed::Both),
    (ids!(estop), Themed::Both),
    (ids!(disarm), Themed::Both),
    (ids!(status), Themed::Text),
    (ids!(command), Themed::Text),
    (ids!(tool_reason), Themed::Text),
    (ids!(legend), Themed::Bg),
    (ids!(legend_label), Themed::Text),
    (ids!(layer_map), Themed::Text),
    (ids!(layer_costmap), Themed::Text),
    (ids!(layer_footprint), Themed::Text),
    (ids!(layer_plan), Themed::Text),
    (ids!(layer_trail), Themed::Text),
    (ids!(layer_goal), Themed::Text),
    (ids!(layer_scan), Themed::Text),
    (ids!(disclaimer), Themed::Text),
];

/// Each tool button and its tool.
const TOOL_BUTTONS: [(&[LiveId], ToolKind); 2] = [
    (ids!(pose_tool), ToolKind::PoseEstimate),
    (ids!(goal_tool), ToolKind::Goal),
];

/// How the tool buttons were last styled: `(selected, enabled)` in
/// `TOOL_BUTTONS` order, and the theme.
type ToolButtonStyle = ([(bool, bool); 2], f64);

/// Each layer's check box and the switch it sets.
type LayerSwitch = fn(&mut NavLayers) -> &mut bool;
const LAYER_CHECKS: &[(&[LiveId], LayerSwitch)] = &[
    (ids!(layer_map), |layers| &mut layers.map),
    (ids!(layer_costmap), |layers| &mut layers.costmap),
    (ids!(layer_footprint), |layers| &mut layers.footprint),
    (ids!(layer_plan), |layers| &mut layers.plan),
    (ids!(layer_trail), |layers| &mut layers.trail),
    (ids!(layer_goal), |layers| &mut layers.goal),
    (ids!(layer_scan), |layers| &mut layers.scan),
];

/// Each legend swatch and the entity whose colour it shows. The Costmap
/// swatch is not one: it shows the costmap palette's lethal magenta, which
/// is Studio's own and never sent by the bridge.
const SWATCHES: &[(&[LiveId], &str)] = &[
    (ids!(swatch_map), nav_entities::MAP_GRID),
    (ids!(swatch_footprint), nav_entities::ROBOT_FOOTPRINT),
    (ids!(swatch_plan), nav_entities::NAV_PLAN),
    (ids!(swatch_trail), nav_entities::NAV_TRAIL),
    (ids!(swatch_goal), nav_entities::NAV_GOAL),
    (ids!(swatch_scan), nav_entities::SENSORS_SCAN),
];

/// The status line. With a status:
/// "Localization OK · Gate disarmed (disarmed) · Chassis RC, disarmed (boot) · 25.6 V · Goal C1 ACTIVE · 0.20 m/s",
/// each reason in brackets and missing parts left out; a part whose input
/// stopped (`NavStatus::stale`) as "Gate (no data)"; "Stale 3.1 s · " in
/// front once the whole status is older than 2 s. Without one: "Waiting for
/// nav status".
pub fn nav_status_text(status: Option<&NavStatus>, age: Option<Duration>) -> String {
    let Some(status) = status else {
        return "Waiting for nav status".to_string();
    };
    let stale = |part: &str| status.stale.iter().any(|name| name == part);
    let no_data = |label: &str| format!("{label} (no data)");
    let mut parts = vec![if stale(nav_status_parts::LOCALIZATION) {
        no_data("Localization")
    } else if status.loc_ok {
        "Localization OK".to_string()
    } else {
        with_reason("Localization not trusted".into(), Some(&status.loc_reason))
    }];
    let gate = if status.estop {
        "E-STOP"
    } else if status.armed {
        "armed"
    } else {
        "disarmed"
    };
    parts.push(if stale(nav_status_parts::GATE) {
        no_data("Gate")
    } else {
        with_reason(format!("Gate {gate}"), Some(&status.gate_reason))
    });
    if stale(nav_status_parts::CHASSIS) {
        parts.push(no_data("Chassis"));
    } else {
        parts.extend(chassis_parts(status));
    }
    let goal = match (&status.goal_id, &status.goal_state) {
        (Some(id), Some(state)) => Some(format!("Goal {} {}", flat(id), flat(state))),
        (Some(id), None) => Some(format!("Goal {}", flat(id))),
        (None, Some(state)) => Some(format!("Goal {}", flat(state))),
        (None, None) => None,
    };
    if let Some(goal) = goal {
        parts.push(with_reason(goal, status.goal_reason.as_deref()));
    }
    if stale(nav_status_parts::SPEED) {
        parts.push(no_data("Speed"));
    } else if let Some(v) = status.v {
        parts.push(format!("{v:.2} m/s"));
    }
    let line = parts.join(" · ");
    match age {
        Some(age) if status_is_stale(Some(age)) => {
            format!("Stale {:.1} s · {line}", age.as_secs_f64())
        }
        _ => line,
    }
}

/// The chassis: who drives, the node's arm state and its reason, e.g. "Chassis
/// RC, disarmed (rc_override)", then the battery and a non-zero error code as parts
/// of their own. Nothing without chassis fields.
///
/// "RC" comes only from the vehicle-neutral `rc` flag of the chassis state. The raw
/// `control_mode` means different things on different vehicles (2 is UART on the
/// Tracer, the remote on the Hunter SE), so it is shown as a number ("mode 2"), with
/// -1 as "no feedback" (the drivers' value before the base's first report).
fn chassis_parts(status: &NavStatus) -> Vec<String> {
    let control = match (status.chassis_rc, status.chassis_control_mode) {
        (Some(true), _) => Some("RC".to_string()),
        (_, Some(-1)) => Some("no feedback".to_string()),
        (_, Some(code)) => Some(format!("mode {code}")),
        (_, None) => None,
    };
    let arm = match (&status.chassis_mode, status.chassis_armed) {
        (Some(mode), _) => Some(flat(mode)),
        (None, Some(true)) => Some("armed".to_string()),
        (None, Some(false)) => Some("disarmed".to_string()),
        (None, None) => None,
    };
    let state = match (control, arm) {
        (Some(control), Some(arm)) => format!("{control}, {arm}"),
        (Some(text), None) | (None, Some(text)) => text,
        (None, None) => return Vec::new(),
    };
    let mut parts = vec![with_reason(
        format!("Chassis {state}"),
        status.chassis_reason.as_deref(),
    )];
    // Without feedback the node reports 0 V.
    let feedback = status.chassis_control_mode != Some(-1);
    if let Some(volts) = status
        .battery_v
        .filter(|v| feedback && v.is_finite() && *v > 0.0)
    {
        parts.push(format!("{volts:.1} V"));
    }
    if let Some(code) = status.chassis_error_code.filter(|code| *code != 0) {
        parts.push(format!("error 0x{code:X}"));
    }
    parts
}

/// The line while the session is not connected, in place of the nav status:
/// the state, any error, and what to do on the Visualization tab. `None`
/// when connected.
pub fn connection_text(
    connected: bool,
    listening_for: Option<Duration>,
    last_error: Option<&str>,
) -> Option<String> {
    if connected {
        return None;
    }
    let error = last_error
        .map(str::trim)
        .filter(|error| !error.is_empty())
        .map(|error| format!(" (error: {})", flat(error)))
        .unwrap_or_default();
    Some(if listening_for.is_some() {
        format!(
            "Listening, no peer found yet{error} — enter the robot's endpoint on the Visualization tab"
        )
    } else if error.is_empty() {
        "Not connected — set Mode and Endpoint on the Visualization tab and press Connect"
            .to_string()
    } else {
        format!(
            "Not connected{error} — check Mode and Endpoint on the Visualization tab and press Connect"
        )
    })
}

/// Whether a status of this age is stale: older than 2 s, or never received.
pub fn status_is_stale(age: Option<Duration>) -> bool {
    age.is_none_or(|age| age > STALE_AFTER)
}

/// Which tools `snapshot` allows, and why not ([`tool_availability`]).
fn snapshot_availability(snapshot: &SessionSnapshot) -> Availability {
    scene_availability(snapshot, snapshot.robots.len(), Some(&snapshot.nav))
}

fn scene_availability(
    snapshot: &SessionSnapshot,
    robots: usize,
    nav: Option<&NavScene>,
) -> Availability {
    tool_availability(&ToolInputs {
        connected: snapshot.connected,
        robots,
        has_token: snapshot.has_token,
        status: nav.and_then(|nav| nav.status.as_ref()),
        status_age: nav.and_then(|nav| nav.status_at).map(|at| at.elapsed()),
    })
}

fn embedded_availability(snapshot: &SessionSnapshot) -> Availability {
    scene_availability(
        snapshot,
        snapshot.current_robots.len(),
        snapshot.command_navigation_scene().map(|(_, scene)| scene),
    )
}

/// The reason line: a tool's `hint` for [`HINT_FOR`] after it was given,
/// otherwise why the tools are off ([`availability_text`]).
fn tool_reason_text(
    hint: Option<(&'static str, Instant)>,
    availability: &Availability,
    now: Instant,
) -> String {
    match hint {
        Some((hint, at)) if now.saturating_duration_since(at) < HINT_FOR => hint.to_string(),
        _ => availability_text(availability),
    }
}

/// `text`, then the reason in brackets when there is one.
fn with_reason(text: String, reason: Option<&str>) -> String {
    match reason.map(str::trim) {
        Some(reason) if !reason.is_empty() => format!("{text} ({})", flat(reason)),
        _ => text,
    }
}

/// `text` on one line: control characters (newlines, tabs) as spaces.
fn flat(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub struct DvizNavPanel {
    root: WidgetRef,
    session: &'static DvizSession,
    /// The layout chosen at construction, independent of viewport availability.
    embedded: bool,
    viewport: Option<WidgetRef>,
    /// The active connection and source whose scene the embedded map drew.
    navigation_source: Option<(u64, Option<String>)>,
    command_target: Option<(u64, String)>,
    /// The layers switched on in the legend.
    layers: NavLayers,
    /// `(light, reload generation)` the panel was last themed for.
    themed: Option<(f64, u64)>,
    /// `(following, light)` the Follow button was last styled for.
    follow_button: Option<(bool, f64)>,
    /// Whether the status line was last greyed as stale.
    stale: Option<bool>,
    /// Whether the command line was last coloured as failed.
    command_error: Option<bool>,
    /// Whether the tool-reason line was last coloured as a goal warning.
    reason_error: Option<bool>,
    /// How the tool buttons were last styled.
    tool_buttons: Option<ToolButtonStyle>,
    /// What the tools could do at the last refresh; `None` before it.
    availability: Option<Availability>,
    /// A tool's hint and when it was given.
    hint: Option<(&'static str, Instant)>,
    /// The swatch colours last applied, in `SWATCHES` order.
    swatches: Option<Vec<[u8; 4]>>,
    footer_connected: Option<bool>,
}

impl DvizNavPanel {
    fn layout(vm: &mut ScriptVm, embedded: bool) -> ScriptValue {
        if embedded {
            console_layout::create(vm)
        } else {
            script_eval!(vm, {
            use mod.prelude.widgets.*
            use mod.widgets.*
            View{width: Fill height: Fill flow: Down padding: 16.0 spacing: 12.0
                heading := mod.widgets.DvizLabel{text: "Navigation"
                    draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
                toolbar := View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                    // First, so a narrow window clips the other buttons, not
                    // these. No keyboard shortcut: a press on them does not
                    // take the key focus, so no key press sends them later.
                    estop := mod.widgets.nx.HotBtn{text: "E-STOP" grab_key_focus: false}
                    disarm := mod.widgets.nx.MiniHot{text: "Disarm" grab_key_focus: false}
                    // A gap between the stop buttons and the view buttons.
                    View{width: 16 height: Fit}
                    fit := mod.widgets.ux.ToolButton{text: "Fit map"}
                    follow := mod.widgets.ux.SegmentButton{text: "Follow robot"}
                    pose_tool := mod.widgets.ux.SegmentButton{text: "2D Pose Estimate"}
                    goal_tool := mod.widgets.ux.SegmentButton{text: "2D Goal Pose"}
                }
                diagnostics := View{width: Fill height: Fit flow: Down spacing: 12.0
                    status := mod.widgets.DvizNavStatus{width: Fill max_lines: 3 text: "Waiting for nav status"}
                    command := mod.widgets.DvizNavCommand{width: Fill text: ""}
                    tool_reason := mod.widgets.DvizNavCommand{width: Fill text: ""}
                }
                View{width: Fill height: Fill flow: Right spacing: 12.0
                    map := mod.widgets.DvizMap2D{}
                    legend := mod.widgets.ux.Card{width: 230.0 height: Fit flow: Down padding: 12.0 spacing: 8.0
                        legend_label := mod.widgets.DvizLabel{text: "Layers"}
                        View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                            layer_map := mod.widgets.DvizCheckBox{text: "Map" active: true}
                            swatch_map := mod.widgets.DvizSwatch{draw_bg +: {color: #x708986}}
                        }
                        View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                            layer_costmap := mod.widgets.DvizCheckBox{text: "Costmap" active: true}
                            swatch_costmap := mod.widgets.DvizSwatch{draw_bg +: {color: #xFF00FF}}
                        }
                        View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                            layer_footprint := mod.widgets.DvizCheckBox{text: "Robot" active: true}
                            swatch_footprint := mod.widgets.DvizSwatch{draw_bg +: {color: #xDCDCDC}}
                        }
                        View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                            layer_plan := mod.widgets.DvizCheckBox{text: "Plan" active: true}
                            swatch_plan := mod.widgets.DvizSwatch{draw_bg +: {color: #x00B4FF}}
                        }
                        View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                            layer_trail := mod.widgets.DvizCheckBox{text: "Trail" active: true}
                            swatch_trail := mod.widgets.DvizSwatch{draw_bg +: {color: #x00DC00}}
                        }
                        View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                            layer_goal := mod.widgets.DvizCheckBox{text: "Goal" active: true}
                            swatch_goal := mod.widgets.DvizSwatch{draw_bg +: {color: #xFFAA00}}
                        }
                        View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                            layer_scan := mod.widgets.DvizCheckBox{text: "Scan" active: true}
                            swatch_scan := mod.widgets.DvizSwatch{draw_bg +: {color: #xFF0000}}
                        }
                        disclaimer := mod.widgets.DvizLabel{width: Fill
                            text: "Wi-Fi e-stop is not a safety device; switch the remote to RC."}
                    }
                }
            }
            })
        }
    }

    pub fn create(vm: &mut ScriptVm, session: &'static DvizSession) -> Self {
        Self::create_inner(vm, session, None)
    }

    /// Hosts a native 3D widget beside the command-enabled 2D map.
    pub fn create_with_viewport(
        vm: &mut ScriptVm,
        session: &'static DvizSession,
        viewport: WidgetRef,
    ) -> Self {
        Self::create_inner(vm, session, Some(viewport))
    }

    fn create_inner(
        vm: &mut ScriptVm,
        session: &'static DvizSession,
        viewport: Option<WidgetRef>,
    ) -> Self {
        let embedded = viewport.is_some();
        let value = Self::layout(vm, embedded);
        let layers = NavLayers {
            costmap: !embedded,
            ..NavLayers::default()
        };
        let panel = Self {
            root: WidgetRef::script_from_value(vm, value),
            session,
            embedded,
            viewport,
            navigation_source: None,
            command_target: None,
            layers,
            themed: None,
            follow_button: None,
            stale: None,
            command_error: None,
            reason_error: None,
            tool_buttons: None,
            availability: None,
            hint: None,
            swatches: None,
            footer_connected: None,
        };
        panel.mount_viewport(vm.cx_mut());
        if embedded {
            let cx = vm.cx_mut();
            panel.root.dviz_map2_d(cx, ids!(map)).set_layers(cx, layers);
        }
        panel
    }

    fn mount_viewport(&self, cx: &mut Cx) {
        let Some(viewport) = &self.viewport else {
            return;
        };
        let mount = self.root.widget(cx, ids!(viewport_mount));
        let Some(mut view) = mount.borrow_mut::<View>() else {
            return;
        };
        if view.children.is_empty() {
            view.children.push((live_id!(viewport), viewport.clone()));
            drop(view);
            cx.widget_tree_mark_dirty(mount.widget_uid());
            mount.redraw(cx);
        }
    }

    /// The theme last put on the panel; the current one before the first.
    fn light(&self) -> f64 {
        self.themed
            .map_or_else(frame::light_mode, |(light, _)| light)
    }

    /// Puts the theme on every part. A style reload also put the check
    /// boxes, the Follow and tool buttons, the status grey, the command red
    /// and the swatches back to their source, so those are set again too.
    fn apply_theme(&mut self, cx: &mut Cx, light: f64) {
        frame::apply_light(cx, &self.root, THEMED, light);
        if self.embedded {
            frame::apply_light(cx, &self.root, console_layout::THEMED, light);
            self.footer_connected = None;
        }
        self.follow_button = None;
        self.tool_buttons = None;
        self.stale = None;
        self.command_error = None;
        self.reason_error = None;
        self.swatches = None;
        for (path, switch) in LAYER_CHECKS {
            let check = self.root.check_box(cx, path);
            let on = *switch(&mut self.layers);
            if check.active(cx) != on {
                check.set_active(cx, on, Animate::No);
            }
        }
    }

    /// Everything from a fresh snapshot.
    fn refresh(&mut self, cx: &mut Cx) {
        let snapshot = self.session.snapshot();
        let embedded = self.embedded;
        let source = snapshot.navigation_source();
        let scene = if embedded {
            source.map(|(_, scene)| scene)
        } else {
            Some(&snapshot.nav)
        };
        let availability = if embedded {
            embedded_availability(&snapshot)
        } else {
            snapshot_availability(&snapshot)
        };
        if embedded {
            self.command_target = snapshot
                .command_navigation_scene()
                .map(|(robot, _)| (snapshot.generation, robot.to_owned()));
        }
        self.availability = Some(availability);
        let empty = NavScene::default();
        let nav = scene.unwrap_or(&empty);
        let map = self.root.dviz_map2_d(cx, ids!(map));
        if embedded {
            let key = source.map(|(robot, _)| (snapshot.generation, robot.map(str::to_owned)));
            if self.navigation_source != key {
                map.set_tool(cx, None);
                map.set_scene(cx, &empty);
                self.navigation_source = key;
            }
        }
        map.set_scene(cx, nav);
        let age = nav.status_at.map(|at| at.elapsed());
        let connection = if embedded {
            match (
                snapshot.connected,
                snapshot.last_error.as_deref(),
                snapshot.listening_for,
            ) {
                (true, _, _)
                    if scene.is_none()
                        && snapshot.robot_nav.len()
                            + usize::from(snapshot.unscoped_nav.is_some())
                            > 1 =>
                {
                    Some("Multiple navigation sources".into())
                }
                (true, _, _) => None,
                (false, Some(error), _) => Some(flat(error)),
                (false, None, Some(_)) => Some("Listening for a peer".into()),
                (false, None, None) => Some("Disconnected".into()),
            }
        } else {
            connection_text(
                snapshot.connected,
                snapshot.listening_for,
                snapshot.last_error.as_deref(),
            )
        };
        // Not connected: said in the panel's ink, not greyed like a stale status.
        let stale = connection.is_none() && status_is_stale(age);
        let text = connection.unwrap_or_else(|| nav_status_text(nav.status.as_ref(), age));
        self.root.label(cx, ids!(status)).set_text(cx, &text);
        if self.stale != Some(stale) {
            let mut status = self.root.widget(cx, ids!(status));
            let grey = if stale { 1.0 } else { 0.0 };
            script_apply_eval!(cx, status, { draw_text +: { stale: #(grey) } });
            self.stale = Some(stale);
        }
        self.sync_follow_button(cx, map.follow());
        // A tool the robot can no longer take is put away, mid-drag too.
        if map.tool().is_some_and(|kind| !availability.allows(kind)) {
            map.set_tool(cx, None);
        }
        self.sync_tool_buttons(cx, map.tool(), &availability);
        let now = Instant::now();
        let command = snapshot.command.as_ref();
        let text = command.map_or_else(String::new, |record| command_text(record, now));
        self.root.label(cx, ids!(command)).set_text(cx, &text);
        if embedded {
            self.root.widget(cx, ids!(command)).set_visible(cx, !text.is_empty());
        }
        let error = command.is_some_and(command_is_error);
        if self.command_error != Some(error) {
            let mut line = self.root.widget(cx, ids!(command));
            let red = if error { 1.0 } else { 0.0 };
            script_apply_eval!(cx, line, { draw_text +: { error: #(red) } });
            self.command_error = Some(error);
        }
        if self
            .hint
            .is_some_and(|(_, at)| now.saturating_duration_since(at) >= HINT_FOR)
        {
            self.hint = None;
        }
        let reason = tool_reason_text(self.hint, &availability, now);
        self.root.label(cx, ids!(tool_reason)).set_text(cx, &reason);
        // Red for the goal warning; the 2 s hint keeps the ink.
        let warning = self.hint.is_none() && availability_is_warning(&availability);
        if self.reason_error != Some(warning) {
            let mut line = self.root.widget(cx, ids!(tool_reason));
            let red = if warning { 1.0 } else { 0.0 };
            script_apply_eval!(cx, line, { draw_text +: { error: #(red) } });
            self.reason_error = Some(warning);
        }
        if embedded {
            self.root.widget(cx, ids!(tool_reason)).set_visible(cx, !reason.is_empty());
            self.sync_console(cx, &snapshot, source.and_then(|(name, _)| name), nav);
        }
        self.sync_swatches(cx, nav);
    }

    fn sync_console(
        &mut self,
        cx: &mut Cx,
        snapshot: &SessionSnapshot,
        robot: Option<&str>,
        nav: &NavScene,
    ) {
        let text = |cx: &mut Cx, path: &[LiveId], value: &str| {
            let widget = self.root.widget(cx, path);
            if widget.text() != value {
                widget.set_text(cx, value);
            }
        };
        let source = match (&nav.grid, robot) {
            (Some(_), Some(name)) => format!("Map from {name}"),
            (Some(_), None) => "Bridge occupancy map".into(),
            (None, _) => "Waiting for map".into(),
        };
        let (extent, resolution) = nav.grid.as_ref().map_or_else(
            || ("—".into(), "—".into()),
            |grid| {
                let header = &grid.header;
                (
                    format!(
                        "{:.1} × {:.1} m",
                        header.width as f32 * header.resolution,
                        header.height as f32 * header.resolution
                    ),
                    format!("{:.2} m", header.resolution),
                )
            },
        );
        text(cx, ids!(map_source), &source);
        text(cx, ids!(map_extent), &extent);
        text(cx, ids!(map_resolution), &resolution);
        text(cx, ids!(map_robot), robot.unwrap_or("—"));
        text(cx, ids!(map_points), &nav.map_cloud.len().to_string());
        let state = if !snapshot.connected {
            "Offline"
        } else if status_is_stale(nav.status_at.map(|stamp| stamp.elapsed())) {
            "Waiting"
        } else {
            "Live"
        };
        text(cx, ids!(navigation_state), state);
        let connection = if snapshot.connected {
            "Backend connected"
        } else {
            "Backend disconnected"
        };
        text(cx, ids!(backend_status), connection);
        if self.footer_connected != Some(snapshot.connected) {
            self.footer_connected = Some(snapshot.connected);
            let mut dot = self.root.widget(cx, ids!(backend_dot));
            let color = if snapshot.connected {
                vec4(0.06, 0.62, 0.34, 1.0)
            } else {
                vec4(0.61, 0.66, 0.72, 1.0)
            };
            script_apply_eval!(cx, dot, { draw_bg +: { color: #(color) } });
        }
    }

    /// Shows the Follow button selected while the map follows the robot.
    fn sync_follow_button(&mut self, cx: &mut Cx, following: bool) {
        let light = self.light();
        if self.follow_button != Some((following, light)) {
            frame::sync_nav_button(cx, &self.root.widget(cx, ids!(follow)), following, light);
            self.follow_button = Some((following, light));
        }
    }

    /// Shows each tool button selected while its tool is armed, and greyed
    /// (clicks ignored) while the robot cannot take it, when that changed.
    fn sync_tool_buttons(
        &mut self,
        cx: &mut Cx,
        active: Option<ToolKind>,
        availability: &Availability,
    ) {
        let light = self.light();
        let state = TOOL_BUTTONS.map(|(_, kind)| (active == Some(kind), availability.allows(kind)));
        if self.tool_buttons == Some((state, light)) {
            return;
        }
        for ((path, _), (selected, enabled)) in TOOL_BUTTONS.iter().zip(state) {
            let button = self.root.widget(cx, path);
            frame::sync_nav_button(cx, &button, selected, light);
            self.root.button(cx, path).set_enabled(cx, enabled);
            button.set_disabled(cx, !enabled);
        }
        self.tool_buttons = Some((state, light));
    }

    /// Paints each swatch in its layer's colour, when that changed.
    fn sync_swatches(&mut self, cx: &mut Cx, nav: &NavScene) {
        let colors: Vec<[u8; 4]> = SWATCHES
            .iter()
            .map(|(_, entity)| {
                if self.embedded {
                    console_layer_color(entity)
                } else {
                    layer_color(nav, entity)
                }
            })
            .collect();
        if self.swatches.as_ref() == Some(&colors) {
            return;
        }
        for ((path, _), color) in SWATCHES.iter().zip(&colors) {
            let mut swatch = self.root.widget(cx, path);
            if swatch.is_empty() {
                continue;
            }
            let color = vec4(
                f32::from(color[0]) / 255.0,
                f32::from(color[1]) / 255.0,
                f32::from(color[2]) / 255.0,
                f32::from(color[3]) / 255.0,
            );
            script_apply_eval!(cx, swatch, { draw_bg +: { color: #(color) } });
        }
        self.swatches = Some(colors);
    }
}

impl PluginPanel for DvizNavPanel {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }

    fn reapply_source(&self, vm: &mut ScriptVm) -> Option<ScriptValue> {
        Some(Self::layout(vm, self.embedded))
    }

    fn sync(&mut self, cx: &mut Cx, _: &PanelContext<'_>) {
        if let Some(light) = theme_due(cx, &mut self.themed) {
            self.mount_viewport(cx);
            self.apply_theme(cx, light);
        }
        self.refresh(cx);
    }

    /// E-STOP and Disarm send at once, on the press (finger down), whatever
    /// else the batch holds and whether or not the tools work: Makepad's
    /// `Clicked` comes only on a release over the button, so a press that
    /// slides off would send nothing. The release sends nothing more. A
    /// greyed tool's button is ignored.
    fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions, _: &mut dyn Backend) -> bool {
        let mut handled = false;
        for (path, command) in [
            (ids!(estop), NavCommand::Estop),
            (ids!(disarm), NavCommand::Disarm),
        ] {
            if self.root.button(cx, path).pressed(actions) {
                self.session.send_command(command);
                handled = true;
            }
        }
        let map = self.root.dviz_map2_d(cx, ids!(map));
        if let Some(command) = map.sent(actions) {
            if !self.embedded {
                self.session.send_command(command);
            } else if let Some((generation, robot)) = &self.command_target {
                self.session
                    .send_scoped_navigation_command(command, robot, *generation);
            }
            handled = true;
        }
        if let Some(hint) = map.hint(actions) {
            self.hint = Some((hint, Instant::now()));
            handled = true;
        }
        for (path, kind) in TOOL_BUTTONS {
            if self.root.button(cx, path).clicked(actions) {
                if self.availability.is_some_and(|a| a.allows(kind)) {
                    map.toggle_tool(cx, kind);
                }
                handled = true;
            }
        }
        if self.root.button(cx, ids!(fit)).clicked(actions) {
            map.fit(cx);
            handled = true;
        }
        if self.root.button(cx, ids!(follow)).clicked(actions) {
            map.set_follow(cx, !map.follow());
            handled = true;
        }
        if let Some((switch, on)) = LAYER_CHECKS.iter().find_map(|(path, switch)| {
            Some((switch, self.root.check_box(cx, path).changed(actions)?))
        }) {
            *switch(&mut self.layers) = on;
            map.set_layers(cx, self.layers);
            handled = true;
        }
        if handled {
            self.refresh(cx);
        }
        handled
    }

    /// Studio calls this whenever the panel is hidden, so it must not
    /// disconnect: the session is shared with `dviz_view` and the 3D window.
    /// The panel's only refresh is `sync`, which stops while it is hidden.
    fn on_disable(&mut self, _: &mut Cx) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reapply_preserves_constructor_layout_without_a_viewport() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let session: &'static DvizSession = Box::leak(Box::new(DvizSession::new()));
        let (mut embedded, mut standalone) = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            crate::DvizPlugin.register(vm);
            let value = script_eval!(vm, {
                use mod.prelude.widgets.*
                Label{text: "Test viewport"}
            });
            let viewport = WidgetRef::script_from_value(vm, value);
            let embedded = DvizNavPanel::create_with_viewport(vm, session, viewport);
            let standalone = DvizNavPanel::create(vm, session);
            assert!(vm.take_errors().is_empty());
            (embedded, standalone)
        });
        let embedded_uid = embedded.root.widget_uid();
        let standalone_uid = standalone.root.widget_uid();
        // Temporarily unmount the viewport without changing the panel's layout.
        let viewport = embedded.viewport.take().expect("embedded viewport");
        let mount = embedded.root.widget(&cx, ids!(viewport_mount));
        mount.borrow_mut::<View>().unwrap().children.clear();
        cx.widget_tree_mark_dirty(mount.widget_uid());

        cx.with_vm(|vm| {
            embedded.reapply(vm);
            standalone.reapply(vm);
            assert!(vm.take_errors().is_empty());
        });
        embedded.mount_viewport(&mut cx);
        assert_eq!(embedded.root.widget_uid(), embedded_uid);
        assert!(!embedded
            .root
            .widget(&cx, ids!(navigation_columns))
            .is_empty());
        assert!(embedded.root.widget(&cx, ids!(toolbar)).is_empty());
        let mount = embedded.root.widget(&cx, ids!(viewport_mount));
        assert!(mount.borrow::<View>().unwrap().children.is_empty());
        assert_eq!(standalone.root.widget_uid(), standalone_uid);
        assert!(!standalone.root.widget(&cx, ids!(toolbar)).is_empty());
        assert!(standalone
            .root
            .widget(&cx, ids!(navigation_columns))
            .is_empty());

        embedded.viewport = Some(viewport.clone());
        embedded.mount_viewport(&mut cx);
        assert_eq!(
            embedded.root.widget(&cx, ids!(viewport)).widget_uid(),
            viewport.widget_uid()
        );
    }

    #[test]
    fn embedded_tools_require_status_from_the_command_target() {
        use std::sync::Arc;

        let mut snapshot = DvizSession::new().snapshot();
        snapshot.connected = true;
        snapshot.has_token = true;
        snapshot.robots.push("tracer".into());
        snapshot.current_robots.push("tracer".into());
        let fresh = Arc::new(NavScene {
            status: Some(NavStatus {
                armed: true,
                loc_ok: true,
                cmd_goal_enabled: true,
                ..NavStatus::default()
            }),
            status_at: Some(Instant::now()),
            ..NavScene::default()
        });
        snapshot.unscoped_nav = Some(fresh.clone());
        assert!(snapshot.navigation_scene().is_some());
        assert!(!embedded_availability(&snapshot).allows(ToolKind::PoseEstimate));
        assert!(!embedded_availability(&snapshot).allows(ToolKind::Goal));
        snapshot.robot_nav.insert("tracer".into(), fresh);
        assert!(embedded_availability(&snapshot).allows(ToolKind::PoseEstimate));
        assert!(embedded_availability(&snapshot).allows(ToolKind::Goal));
    }

    fn example() -> NavStatus {
        NavStatus {
            loc_ok: true,
            armed: false,
            estop: false,
            gate_reason: "disarmed".into(),
            chassis_mode: Some("disarmed".into()),
            goal_id: Some("C1".into()),
            goal_state: Some("ACTIVE".into()),
            v: Some(0.2),
            ..NavStatus::default()
        }
    }

    #[test]
    fn status_text_examples() {
        let status = example();
        let fresh = Some(Duration::from_millis(300));
        assert_eq!(
            nav_status_text(Some(&status), fresh),
            "Localization OK · Gate disarmed (disarmed) · Chassis disarmed · Goal C1 ACTIVE · 0.20 m/s"
        );
        assert_eq!(nav_status_text(None, None), "Waiting for nav status");
        assert_eq!(
            nav_status_text(Some(&status), Some(Duration::from_millis(3100))),
            "Stale 3.1 s · Localization OK · Gate disarmed (disarmed) · Chassis disarmed · Goal C1 ACTIVE · 0.20 m/s"
        );
    }

    #[test]
    fn status_text_shows_reasons_and_leaves_out_what_is_missing() {
        let status = NavStatus {
            loc_ok: false,
            loc_reason: "no_initialpose".into(),
            armed: true,
            estop: true,
            gate_reason: "wifi\nestop".into(),
            chassis_armed: Some(true),
            ..NavStatus::default()
        };
        assert_eq!(
            nav_status_text(Some(&status), Some(Duration::ZERO)),
            "Localization not trusted (no_initialpose) · Gate E-STOP (wifi estop) · Chassis armed"
        );
        let armed = NavStatus {
            loc_ok: true,
            armed: true,
            chassis_mode: Some("CAN".into()),
            chassis_reason: Some("ok".into()),
            goal_id: Some("g7".into()),
            goal_reason: Some("blocked".into()),
            v: Some(-0.054),
            ..NavStatus::default()
        };
        assert_eq!(
            nav_status_text(Some(&armed), Some(Duration::ZERO)),
            "Localization OK · Gate armed · Chassis CAN (ok) · Goal g7 (blocked) · -0.05 m/s"
        );
    }

    /// A part whose input stopped (the bridge lists it in `stale`) shows
    /// "(no data)" instead of its last value; the goal is never stale.
    #[test]
    fn stale_parts_show_no_data() {
        let status = NavStatus {
            stale: vec![
                "localization".into(),
                "gate".into(),
                "chassis".into(),
                "speed".into(),
            ],
            ..example()
        };
        assert_eq!(
            nav_status_text(Some(&status), Some(Duration::ZERO)),
            "Localization (no data) · Gate (no data) · Chassis (no data) · Goal C1 ACTIVE · Speed (no data)"
        );
        // A part never received is stale too, and shown, even without fields.
        let only_gate = NavStatus {
            armed: true,
            gate_reason: "armed".into(),
            stale: vec!["localization".into(), "chassis".into(), "speed".into()],
            ..NavStatus::default()
        };
        assert_eq!(
            nav_status_text(Some(&only_gate), Some(Duration::ZERO)),
            "Localization (no data) · Gate armed (armed) · Chassis (no data) · Speed (no data)"
        );
        // A name the panel does not know is ignored.
        let odd = NavStatus {
            stale: vec!["goal".into(), "x".into()],
            ..example()
        };
        assert_eq!(
            nav_status_text(Some(&odd), Some(Duration::ZERO)),
            "Localization OK · Gate disarmed (disarmed) · Chassis disarmed · Goal C1 ACTIVE · 0.20 m/s"
        );
    }

    /// The chassis part from a real chassis state: "RC" from the vehicle-neutral
    /// `rc` flag, otherwise the raw control mode as a number (-1: no feedback), the
    /// node's arm state and reason, the battery and a non-zero error code.
    #[test]
    fn chassis_control_mode_battery_and_error() {
        let chassis = |control: Option<i32>,
                       rc: Option<bool>,
                       mode: &str,
                       reason: &str,
                       battery: Option<f32>,
                       error: Option<i32>| {
            let status = NavStatus {
                loc_ok: true,
                chassis_mode: Some(mode.into()),
                chassis_reason: Some(reason.into()),
                chassis_control_mode: control,
                chassis_rc: rc,
                battery_v: battery,
                chassis_error_code: error,
                ..NavStatus::default()
            };
            nav_status_text(Some(&status), Some(Duration::ZERO))
        };
        // Tracer: {"armed": false, "battery_v": 25.6, "control_mode": 3, "error_code": 4,
        //  "mode": "disarmed", "reason": "boot", "rc": true, "vehicle_state": 2}
        assert_eq!(
            chassis(Some(3), Some(true), "disarmed", "boot", Some(25.6), Some(4)),
            "Localization OK · Gate disarmed · Chassis RC, disarmed (boot) · 25.6 V · error 0x4"
        );
        assert_eq!(
            chassis(Some(1), Some(false), "armed", "", Some(25.14), Some(0)),
            "Localization OK · Gate disarmed · Chassis mode 1, armed · 25.1 V"
        );
        // No feedback from the base: the node reports battery 0, error 0 (and no rc).
        assert_eq!(
            chassis(Some(-1), None, "disarmed", "boot", Some(0.0), Some(0)),
            "Localization OK · Gate disarmed · Chassis no feedback, disarmed (boot)"
        );
        assert_eq!(
            chassis(Some(0), Some(false), "disarmed", "rc_override", Some(24.0), None),
            "Localization OK · Gate disarmed · Chassis mode 0, disarmed (rc_override) · 24.0 V"
        );
        // Without rc nothing is read into the code (a driver that cannot tell, or
        // an older bridge): the number only.
        assert_eq!(
            chassis(Some(3), None, "disarmed", "boot", Some(25.6), None),
            "Localization OK · Gate disarmed · Chassis mode 3, disarmed (boot) · 25.6 V"
        );
        // An older bridge sends no control mode: as before.
        assert_eq!(
            chassis(None, None, "disarmed", "boot", None, None),
            "Localization OK · Gate disarmed · Chassis disarmed (boot)"
        );
    }

    /// The Hunter SE reports control_mode 2 while the remote has taken over (on the
    /// Tracer 2 is UART): the panel says RC from `rc`, never UART.
    #[test]
    fn hunter_on_the_remote_shows_rc_not_uart() {
        let status = NavStatus {
            loc_ok: true,
            chassis_mode: Some("disarmed".into()),
            chassis_reason: Some("rc_override".into()),
            chassis_control_mode: Some(2),
            chassis_rc: Some(true),
            battery_v: Some(26.5),
            chassis_error_code: Some(0),
            ..NavStatus::default()
        };
        let text = nav_status_text(Some(&status), Some(Duration::ZERO));
        assert_eq!(
            text,
            "Localization OK · Gate disarmed · Chassis RC, disarmed (rc_override) · 26.5 V"
        );
        assert!(!text.contains("UART"));
        // Back in command mode: rc false, the raw code.
        let back = NavStatus { chassis_control_mode: Some(1), chassis_rc: Some(false), ..status };
        assert!(nav_status_text(Some(&back), Some(Duration::ZERO)).contains("Chassis mode 1, disarmed"));
    }

    /// Not connected, the line says so and where to connect, instead of
    /// waiting for a status that cannot come.
    #[test]
    fn connection_state_comes_before_the_nav_status() {
        assert_eq!(
            connection_text(false, None, None).as_deref(),
            Some(
                "Not connected — set Mode and Endpoint on the Visualization tab and press Connect"
            )
        );
        assert_eq!(
            connection_text(false, Some(Duration::from_secs(5)), None).as_deref(),
            Some("Listening, no peer found yet — enter the robot's endpoint on the Visualization tab")
        );
        assert_eq!(
            connection_text(false, None, Some("connect tcp/1.2.3.4:7450: timed out\nretry")).as_deref(),
            Some("Not connected (error: connect tcp/1.2.3.4:7450: timed out retry) — check Mode and Endpoint on the Visualization tab and press Connect")
        );
        assert_eq!(connection_text(true, None, Some("old")), None);
        assert_eq!(connection_text(true, None, None), None);
    }

    /// The command and tool-reason lines carry the theme as text; E-STOP and
    /// Disarm on both their ground and text.
    #[test]
    fn themed_includes_command_labels() {
        let themed = |id: LiveId| {
            THEMED
                .iter()
                .find(|(path, _)| *path == [id])
                .map(|(_, t)| *t)
        };
        for id in [live_id!(command), live_id!(tool_reason)] {
            assert!(
                themed(id) == Some(Themed::Text),
                "{id} is not themed as text"
            );
        }
        for id in [live_id!(estop), live_id!(disarm)] {
            assert!(
                themed(id) == Some(Themed::Both),
                "{id} is not themed on both draws"
            );
        }
    }

    /// A tool's hint replaces the reason line for 2 s, then the line goes
    /// back to why the tools are off (empty when both work).
    #[test]
    fn tool_hint_shows_for_two_seconds() {
        let t0 = Instant::now();
        let off = Availability {
            pose: Ok(()),
            goal: Err("robot not armed (arm it on the robot)"),
            goal_warning: None,
        };
        let hint = Some(("drag to set the heading", t0));
        let at = |ms| t0 + Duration::from_millis(ms);
        assert_eq!(
            tool_reason_text(hint, &off, at(0)),
            "drag to set the heading"
        );
        assert_eq!(
            tool_reason_text(hint, &off, at(1999)),
            "drag to set the heading"
        );
        assert_eq!(
            tool_reason_text(hint, &off, at(2000)),
            "2D Goal Pose off: robot not armed (arm it on the robot)"
        );
        assert_eq!(
            tool_reason_text(None, &off, at(0)),
            "2D Goal Pose off: robot not armed (arm it on the robot)"
        );
        let on = Availability {
            pose: Ok(()),
            goal: Ok(()),
            goal_warning: None,
        };
        assert_eq!(tool_reason_text(hint, &on, at(2500)), "");
    }

    /// The availability the panel computes from a snapshot: the session's
    /// connection, robots and token, and the nav status with its age.
    #[test]
    fn availability_from_the_snapshot() {
        let mut snapshot = SessionSnapshot::default();
        assert_eq!(
            availability_text(&snapshot_availability(&snapshot)),
            "Pose / goal tools off: not connected"
        );
        snapshot.connected = true;
        snapshot.robots = vec!["tracer".into()];
        snapshot.has_token = true;
        snapshot.nav.status = Some(NavStatus {
            loc_ok: true,
            armed: false,
            cmd_goal_enabled: true,
            ..NavStatus::default()
        });
        snapshot.nav.status_at = Some(Instant::now());
        assert_eq!(
            availability_text(&snapshot_availability(&snapshot)),
            "Goals will be refused: robot not armed (arm it on the robot)"
        );
        assert!(snapshot_availability(&snapshot).allows(ToolKind::Goal));
        snapshot.robots.push("tracer_sim".into());
        assert_eq!(
            availability_text(&snapshot_availability(&snapshot)),
            "Pose / goal tools off: more than one robot on this connection"
        );
    }

    /// The status and command lines' shaders compile for the desktop
    /// backends (no GPU is needed: this is the fork's own shader compiler).
    #[test]
    fn line_shaders_compile() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            crate::view_panel::script_mod(vm);
            script_mod(vm);
            assert!(vm.take_errors().is_empty());
            let sources = [
                ("status glsl", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.DvizNavStatus.draw_text, "glsl", false)})),
                ("status metal", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.DvizNavStatus.draw_text, "metal", false)})),
                ("command glsl", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.DvizNavCommand.draw_text, "glsl", false)})),
                ("command metal", script_eval!(vm, {mod.shader.test_compile_draw_source(mod.widgets.DvizNavCommand.draw_text, "metal", false)})),
            ];
            for (name, value) in sources {
                let source = vm
                    .heap()
                    .string_with(value, |_, text| text.to_string())
                    .unwrap_or_else(|| panic!("{name}: no source"));
                // An undefined widget gives "no shader object", not an error.
                assert!(
                    !source.is_empty()
                        && !source.starts_with("ERRORS")
                        && !source.starts_with("no shader"),
                    "{name}: {source}"
                );
            }
            assert!(vm.take_errors().is_empty());
        });
    }

    #[test]
    fn status_older_than_two_seconds_is_stale() {
        assert!(status_is_stale(Some(Duration::from_millis(2100))));
        assert!(!status_is_stale(Some(Duration::from_millis(1900))));
        assert!(status_is_stale(None));
        // Exactly 2 s is not yet older than 2 s.
        assert!(!status_is_stale(Some(Duration::from_secs(2))));
        let text = nav_status_text(Some(&example()), Some(Duration::from_secs(2)));
        assert!(!text.starts_with("Stale"), "{text}");
    }

    #[test]
    fn emergency_button_uses_shared_estop_tokens() {
        let layout_src = include_str!("nav_panel/console_layout.rs");
        let idx = layout_src
            .find("let Emergency =")
            .expect("Emergency button definition in console_layout.rs");
        let block: String = layout_src[idx..].chars().take(900).collect();
        assert!(block.contains("mod.widgets.nx.ESTOP_BG_L"));
        assert!(block.contains("mod.widgets.nx.ESTOP_BG_D"));
        assert!(block.contains("mod.widgets.nx.ESTOP_FG"));
    }
}
