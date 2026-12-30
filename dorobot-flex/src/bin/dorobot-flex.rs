// DoRobot Studio: real datasets and LeRobot capture, with explicit --demo fixtures.

use dorobot_studio_core::live_status::{
    self, StripModel, StripSession, StripView, MAX_PICKER_SLOTS,
};
use dorobot_studio_plugin::{PanelContext, PanelDescriptor, PluginRegistry};
use dorobot_flex::api::{files::FileBackend, mock::MockBackend, Backend, Intent, Screen};
use dorobot_flex::api::nexus::{NexusIntent, NexusKind};
use dorobot_flex::playback_controls::PlaybackAction;
use dorobot_flex::preferences;
use dorobot_flex::workflow_guide::{self, WorkflowTarget, WorkflowTrack};
use dorobot_flex::i18n::{self, Language, Localizer};
use dorobot_flex::ui::flex_layout::FlexPanelsWidgetRefExt;
use dorobot_flex::ui::{
    eval::EvalScreenWidgetRefExt, frame, hardware::HardwareScreenWidgetRefExt,
    library::LibraryScreenWidgetRefExt, play::{self, PlayScreenWidgetRefExt},
};
use dorobot_flex::widgets::time_series_plot::TimeSeriesPlotAction;
use dorobot_flex::widgets::timeline::TimelineAction;
use makepad_urdf_player::robot_view::RobotViewWidgetRefExt;
use makepad_widgets::*;

/// Transport tick. Matches the shipping player, and is independent of the
/// dataset's own fps: it advances a clock, and every view resolves itself
/// against that clock rather than counting frames of its own.
const PLAYBACK_TIMER_FPS: f64 = 60.0;

app_main!(App, font_assets: [INTER_FONT_ASSET]);

// Focused buttons own Space/Return; playback shortcuts must not perform a
// second, unrelated action when a person activates one with the keyboard.
fn focused_control(root: &WidgetRef, cx: &Cx) -> bool {
    if cx.has_key_focus(root.area())
        && (root.borrow::<Button>().is_some() || root.borrow::<TextInput>().is_some())
    {
        return true;
    }
    let mut found = false;
    root.children(&mut |_, child| {
        if !found {
            found = focused_control(&child, cx);
        }
    });
    found
}

fn focused_text_input(root: &WidgetRef, cx: &Cx) -> bool {
    if let Some(input) = root.borrow::<TextInput>() {
        if !input.is_read_only() && cx.has_key_focus(root.area()) {
            return true;
        }
    }
    let mut found = false;
    root.try_children(&mut |_, child| {
        if !found {
            found = focused_text_input(&child, cx);
        }
    });
    found
}

/// Workaround for Makepad HAL Wayland (`wayland/input.rs`): when `zwp_text_input_v3`
/// is active (e.g. GNOME/Wayland + IBus), Chinese commits arrive via `Ime::CommitString`
/// while plain ASCII/English keys come via `wl_keyboard::Key` whose text output HAL
/// drops early. Buffer printable `KeyDown` chars and flush them as `Event::TextInput`
/// on `KeyUp`, next `KeyDown`, or after 15 ms — unless a real `Event::TextInput` arrives
/// first (which cancels the pending char to guarantee zero double-typing).
#[derive(Default)]
struct WaylandAsciiFallback {
    pending: Option<(char, std::time::Instant)>,
    shift_held: bool,
    caps_lock: bool,
}

impl WaylandAsciiFallback {
    fn enabled() -> bool {
        cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
    }

    fn reset(&mut self) {
        self.pending = None;
        self.shift_held = false;
    }

    fn on_text_input(&mut self) {
        self.pending = None;
    }

    fn is_letter(code: KeyCode) -> bool {
        matches!(
            code,
            KeyCode::KeyA
                | KeyCode::KeyB
                | KeyCode::KeyC
                | KeyCode::KeyD
                | KeyCode::KeyE
                | KeyCode::KeyF
                | KeyCode::KeyG
                | KeyCode::KeyH
                | KeyCode::KeyI
                | KeyCode::KeyJ
                | KeyCode::KeyK
                | KeyCode::KeyL
                | KeyCode::KeyM
                | KeyCode::KeyN
                | KeyCode::KeyO
                | KeyCode::KeyP
                | KeyCode::KeyQ
                | KeyCode::KeyR
                | KeyCode::KeyS
                | KeyCode::KeyT
                | KeyCode::KeyU
                | KeyCode::KeyV
                | KeyCode::KeyW
                | KeyCode::KeyX
                | KeyCode::KeyY
                | KeyCode::KeyZ
        )
    }

    fn on_key_down(&mut self, e: &KeyEvent, now: std::time::Instant) -> Option<char> {
        if e.key_code == KeyCode::Shift {
            self.shift_held = true;
            return None;
        }
        if e.key_code == KeyCode::Capslock {
            if !e.is_repeat {
                self.caps_lock = !self.caps_lock;
            }
            return None;
        }
        let flushed = self.pending.take().map(|(ch, _)| ch);
        if e.modifiers.control || e.modifiers.logo || e.modifiers.alt {
            return flushed;
        }
        let shift = e.modifiers.shift || self.shift_held;
        let uc = if Self::is_letter(e.key_code) {
            shift ^ self.caps_lock
        } else {
            shift
        };
        if let Some(ch) = e.key_code.to_char(uc).filter(|c| !c.is_control()) {
            self.pending = Some((ch, now));
        }
        flushed
    }

    fn on_key_up(&mut self, e: &KeyEvent) -> Option<char> {
        if e.key_code == KeyCode::Shift {
            self.shift_held = false;
            return None;
        }
        if e.key_code == KeyCode::Capslock {
            return None;
        }
        self.pending.take().map(|(ch, _)| ch)
    }

    fn on_timer(&mut self, now: std::time::Instant) -> Option<char> {
        if self
            .pending
            .is_some_and(|(_, at)| now.duration_since(at) >= std::time::Duration::from_millis(15))
        {
            return self.pending.take().map(|(ch, _)| ch);
        }
        None
    }
}

/// `--dataset <dir>` opens a dataset or library. Fixtures require `--demo`.
fn make_backend() -> Box<dyn Backend> {
    if std::env::var_os("RUST_LOG").is_some() {
        let _ = env_logger::try_init();
    }
    let args: Vec<String> = std::env::args().collect();
    let demo = args.iter().any(|a| a == "--demo")
        || std::env::current_exe()
            .ok()
            .is_some_and(|p| p.file_stem().is_some_and(|n| n == "ui_mock"));
    if demo {
        return Box::new(MockBackend::new());
    }
    let root = args
        .iter()
        .position(|a| a == "--dataset")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .or_else(|| std::env::var("DOROBOT_DATASETS").ok())
        .unwrap_or_else(|| dorobot_flex::runtime::datasets().display().to_string());
    let prefer = args
        .iter()
        .position(|a| a == "--open")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str);
    let mut backend = FileBackend::with_open(root, prefer);
    let profile = args
        .iter()
        .position(|a| a == "--rig")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .or_else(|| std::env::var("DOROBOT_RIG").ok());
    if let Some(p) = profile {
        backend.dispatch(Intent::ConfigureRig(p.into()));
    }
    if let Some(socket)=args.iter().position(|a|a=="--live-socket").and_then(|i|args.get(i+1)) {
        backend.connect_live(socket.into());
    }
    let mut zenoh = dorobot_flex::api::telemetry::ZenohOptions::default();
    for pair in args.windows(2) {
        match pair[0].as_str() {
            "--zenoh-connect" => zenoh.connect_endpoints.push(pair[1].clone()),
            "--zenoh-mode" => zenoh.mode.clone_from(&pair[1]),
            _ => {}
        }
    }
    backend.configure_telemetry(zenoh);
    Box::new(backend)
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    use mod.widgets.ux.*

    let WorkflowInput = TextInput{
        height: 32 min_height: 32 margin: 0.
        padding: Inset{left: 8. right: 8. top: 7. bottom: 7.}
        draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{}}
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x-1.0, self.rect_size.y-1.0, 4.0)
                sdf.fill_keep(mix(#x161618, #xFFFFFF, self.light))
                sdf.stroke(mix(mix(#x636366, #xAEAEB2, self.light), #x0A84FF, self.focus), 1.0)
                return sdf.result
            }
        }
    }
    // ---- 底部状态条（D-089）的文字件 ----
    //
    // 都是单行/限行的 Label，不建子面板：状态条要薄，不能把主画面挤掉。文字颜色
    // 与 strip 背景同源，用同一个 `light` 实例取值，明暗切换时一起走。
    let StripText = Label{width: Fit text: "" max_lines: 1 text_overflow: Ellipsis
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.ux.TEXT_META{}
            get_color: fn() { return mix(#xE6E6EC, #x1C1C1E, self.light) }
        }}
    let StripMono = Label{width: Fill text: "" max_lines: 8
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.nx.T_MONO{}
            get_color: fn() { return mix(#xC9C9D2, #x3A3A3C, self.light) }
        }}
    // 故障行：唯一允许用告警色的地方，且只在真有故障时显示。
    let StripAlert = Label{width: Fill text: "" max_lines: 1 text_overflow: Ellipsis
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.ux.TEXT_META{}
            get_color: fn() { return mix(#xFF9F0A, #xB25000, self.light) }
        }}
    let StripNote = Label{width: Fill text: "" max_lines: 2
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.ux.TEXT_META{}
            get_color: fn() { return mix(#xB0B0B8, #x5B5B63, self.light) }
        }}
    // 多行的数据区（节点行）：`StripText` 是单行省略号，用它装 nodes 只会剩下
    // 第一行，而标题写着「3 nodes」——用户会以为其余节点丢了。这里必须让它换行。
    let StripLines = Label{width: Fill text: "" max_lines: 16
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.ux.TEXT_META{}
            get_color: fn() { return mix(#xE6E6EC, #x1C1C1E, self.light) }
        }}
    // ---- 顶栏双流程引导条（方案三：胶囊切换 + 步进轨道，ST-21 / ST-17）----
    let FlowModeBtn = mod.widgets.ux.ToolButton{
        height: 24 min_height: 24
        padding: Inset{left: 10. right: 10. top: 0. bottom: 0.}
        draw_text +: {
            text_style: mod.widgets.ux.TEXT_NAV{}
            get_color: fn() {
                let idle = mix(#xA8B1C2, #x4B5565, self.light)
                return mix(idle, #xFFFFFF, self.on)
            }
        }
        draw_bg +: {
            accent: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 6.0)
                let idle = vec4(0.0, 0.0, 0.0, 0.0)
                let hov = mix(vec4(1.0, 1.0, 1.0, 0.06), vec4(0.0, 0.0, 0.0, 0.05), self.light)
                let sim_on = mix(mod.widgets.nx.SIM_ACTIVE_BG_D, mod.widgets.nx.SIM_ACTIVE_BG_L, self.light)
                let real_on = mix(mod.widgets.nx.REAL_ACTIVE_BG_D, mod.widgets.nx.REAL_ACTIVE_BG_L, self.light)
                let active_col = mix(sim_on, real_on, self.accent)
                let base = mix(mix(idle, hov, self.hover), active_col, self.on)
                let sim_focus = mix(mod.widgets.nx.SIM_FOCUS_D, mod.widgets.nx.SIM_FOCUS_L, self.light)
                let real_focus = mix(mod.widgets.nx.REAL_FOCUS_D, mod.widgets.nx.REAL_FOCUS_L, self.light)
                let focus_idle = mix(sim_focus, real_focus, self.accent)
                let focus_on = mix(mod.widgets.nx.FOCUS_ACTIVE_D, mod.widgets.nx.FOCUS_ACTIVE_L, self.light)
                let focus_col = mix(focus_idle, focus_on, self.on)
                sdf.fill_keep(base)
                sdf.stroke(mix(vec4(0.0, 0.0, 0.0, 0.0), focus_col, self.focus), 1.5)
                return sdf.result
            }
        }
    }
    let FlowStepBtn = mod.widgets.ux.ToolButton{
        height: 24 min_height: 24
        padding: Inset{left: 10. right: 10. top: 0. bottom: 0.}
        draw_text +: {
            accent: instance(0.0)
            text_style: mod.widgets.ux.TEXT_BODY{}
            get_color: fn() {
                let idle = mix(#xA8B1C2, #x4B5565, self.light)
                let hov = mix(#xE5EAF2, #x1B202B, self.light)
                let base = mix(idle, hov, self.hover)
                return mix(base, #xFFFFFF, self.on)
            }
        }
        draw_bg +: {
            accent: instance(0.0)
            done: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 11.0)
                let idle = vec4(0.0, 0.0, 0.0, 0.0)
                let hov = mix(vec4(1.0, 1.0, 1.0, 0.06), vec4(0.0, 0.0, 0.0, 0.04), self.light)
                let sim_on = mix(mod.widgets.nx.SIM_ACTIVE_BG_D, mod.widgets.nx.SIM_ACTIVE_BG_L, self.light)
                let real_on = mix(mod.widgets.nx.REAL_ACTIVE_BG_D, mod.widgets.nx.REAL_ACTIVE_BG_L, self.light)
                let active_fill = mix(sim_on, real_on, self.accent)
                let sim_done = mix(mod.widgets.nx.SIM_BG_D, mod.widgets.nx.SIM_BG_L, self.light)
                let real_done = mix(mod.widgets.nx.REAL_BG_D, mod.widgets.nx.REAL_BG_L, self.light)
                let done_fill = mix(sim_done, real_done, self.accent)
                let base = mix(mix(mix(idle, hov, self.hover), done_fill, self.done), active_fill, self.on)
                let sim_edge = mix(mod.widgets.nx.SIM_EDGE_D, mod.widgets.nx.SIM_EDGE_L, self.light)
                let real_edge = mix(mod.widgets.nx.REAL_EDGE_D, mod.widgets.nx.REAL_EDGE_L, self.light)
                let active_edge = mix(sim_edge, real_edge, self.accent)
                let edge = mix(vec4(0.0, 0.0, 0.0, 0.0), active_edge, self.done * (1.0 - self.on))
                let sim_focus = mix(mod.widgets.nx.SIM_FOCUS_D, mod.widgets.nx.SIM_FOCUS_L, self.light)
                let real_focus = mix(mod.widgets.nx.REAL_FOCUS_D, mod.widgets.nx.REAL_FOCUS_L, self.light)
                let focus_idle = mix(sim_focus, real_focus, self.accent)
                let focus_on = mix(mod.widgets.nx.FOCUS_ACTIVE_D, mod.widgets.nx.FOCUS_ACTIVE_L, self.light)
                let focus_col = mix(focus_idle, focus_on, self.on)
                sdf.fill_keep(base)
                sdf.stroke(mix(edge, focus_col, self.focus), mix(1.0, 1.5, self.focus))
                return sdf.result
            }
        }
    }
    let FlowArrow = Label{
        width: Fit height: Fit padding: Inset{left: 1. right: 1.} text: "›"
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.ux.TEXT_META{}
            get_color: fn() { return mix(#x646D7E, #x9BA5B6, self.light) }
        }
    }
    startup() do #(App::script_component(vm)){
        ui: Root{

            main_window := Window{
                window.title: "DoRobot Studio"
                window.inner_size: vec2(1536, 1024)
                pass.clear_color: mod.theme.color_bg_app

                body +: {
                    flow: Right width: Fill height: Fill
                    show_bg: true draw_bg.color: mod.theme.color_bg_app
                    sidebar := View{
                        width: 196 height: Fill flow: Down padding: 12.0 spacing: 8.0
                        show_bg: true draw_bg.color: mod.theme.color_bg_container
                        View{width: Fill height: Fit padding: Inset{left: 12. top: 8. bottom: 12.}
                            Label{padding: 0.0 text: "DoRobot Studio"
                                draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_TITLE{}}}
                        }
                        View{width: Fill height: Fit padding: Inset{left: 12. top: 4.}
                            Label{padding: 0.0 text: "Plugins"
                                draw_text +: {color: mod.theme.color_text_disabled text_style: mod.widgets.ux.TEXT_META{}}}
                        }
                        plugin_tools := View{width: Fill height: Fit flow: Down spacing: 4.}
                        View{width: Fill height: 1 show_bg: true draw_bg.color: mod.theme.color_bg_app}
                        data_workspace := mod.widgets.ux.SidebarButton{text: "Data workspace"}
                        Filler{}
                        sidebar_tools := View{width: Fill height: 32 flow: Right spacing: 4.
                            language_toggle := mod.widgets.ux.QuietButton{
                                width: 32 height: 32 padding: 0. text: "EN"
                                a11y_name: "Switch language: English / 简体中文"
                            }
                            appearance := mod.widgets.ux.QuietButton{width: Fill height: 32 text: "Light appearance"}
                        }
                    }
                    sidebar_resize := View{width: 8 height: Fill cursor: MouseCursor.ColResize}
                    workspace := View{
                        width: Fill height: Fill flow: Down
                        page_header := View{
                            width: Fill height: 36 flow: Right align: Align{y: 0.5}
                            padding: Inset{left: 16. right: 12. top: 0. bottom: 0.} spacing: 16.0
                            page_title := Label{width: Fit height: Fit padding: 0.0 text: "Library"
                                draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 14.0}} }
                            status := Label{width: Fill height: Fit padding: 0.0 max_lines: 1 text_overflow: Ellipsis text: ""
                                draw_text +: {color: mod.theme.color_text_disabled text_style: mod.widgets.ux.TEXT_META{}} }
                            help_toggle := mod.widgets.ux.QuietButton{text: "Help"}
                        }
                        flow_bar := View{
                            width: Fill height: 46 flow: Right align: Align{y: 0.5}
                            padding: Inset{left: 14. right: 14. top: 6. bottom: 6.} spacing: 12.0
                            show_bg: true
                            draw_bg +: {
                                light: instance(0.0)
                                mode: instance(0.0)
                                pixel: fn() {
                                    let bg = mix(#x1B1F27, #xFFFFFF, self.light)
                                    let line = mix(#x2D3340, #xDFE3EB, self.light)
                                    let t = step(self.rect_size.y - 1.0, self.pos.y * self.rect_size.y)
                                    return mix(bg, line, t)
                                }
                            }
                            flow_prefix := Label{
                                width: Fit height: Fit padding: Inset{left: 0. right: 2.}
                                text: "操作引导"
                                draw_text +: {
                                    light: instance(0.0)
                                    mode: instance(0.0)
                                    text_style: mod.widgets.ux.TEXT_META{}
                                    get_color: fn() {
                                        return mix(#x8A94A6, #x6E7787, self.light)
                                    }
                                }
                            }
                            flow_mode_group := View{
                                width: Fit height: 30 flow: Right align: Align{y: 0.5}
                                padding: 3. spacing: 2.
                                show_bg: true
                                draw_bg +: {
                                    light: instance(0.0)
                                    pixel: fn() {
                                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 8.0)
                                        sdf.fill(mix(#x252B36, #xECEFF4, self.light))
                                        return sdf.result
                                    }
                                }
                                flow_mode_sim := FlowModeBtn{text: "SIM" draw_bg +: {accent: 0.0}}
                                flow_mode_real := FlowModeBtn{text: "Real Robot" draw_bg +: {accent: 1.0}}
                            }
                            flow_divider := View{
                                width: 0 height: 0 visible: false
                                show_bg: true
                                draw_bg +: {
                                    light: instance(0.0)
                                    pixel: fn() { return mix(#x3B414E, #xCBD3DF, self.light) }
                                }
                            }
                            flow_step_track := View{
                                width: Fit height: 30 flow: Right align: Align{y: 0.5}
                                padding: Inset{left: 5. right: 5. top: 3. bottom: 3.} spacing: 3.
                                show_bg: true
                                draw_bg +: {
                                    light: instance(0.0)
                                    pixel: fn() {
                                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 15.0)
                                        sdf.fill_keep(mix(#x222731, #xF5F7FA, self.light))
                                        sdf.stroke(mix(#x333A48, #xDFE4EC, self.light), 1.0)
                                        return sdf.result
                                    }
                                }
                                flow_step_0 := FlowStepBtn{text: "1. Robot URDF"}
                                flow_arrow_0 := FlowArrow{}
                                flow_step_1 := FlowStepBtn{text: "2. Sim Train"}
                                flow_arrow_1 := FlowArrow{}
                                flow_step_2 := FlowStepBtn{text: "3. Policy Eval"}
                                flow_arrow_2 := FlowArrow{}
                                flow_step_3 := FlowStepBtn{text: "4. 3D Replay"}
                            }
                            Filler{}
                            flow_badge := View{
                                width: Fit height: 26 align: Align{y: 0.5}
                                padding: Inset{left: 9. right: 9. top: 0. bottom: 0.}
                                show_bg: true
                                draw_bg +: {
                                    light: instance(0.0)
                                    mode: instance(0.0)
                                    pixel: fn() {
                                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 12.0)
                                        let sim_fill = mix(mod.widgets.nx.SIM_BG_D, mod.widgets.nx.SIM_BG_L, self.light)
                                        let real_fill = mix(mod.widgets.nx.REAL_BG_D, mod.widgets.nx.REAL_BG_L, self.light)
                                        let sim_edge = mix(mod.widgets.nx.SIM_EDGE_D, mod.widgets.nx.SIM_EDGE_L, self.light)
                                        let real_edge = mix(mod.widgets.nx.REAL_EDGE_D, mod.widgets.nx.REAL_EDGE_L, self.light)
                                        sdf.fill_keep(mix(sim_fill, real_fill, self.mode))
                                        sdf.stroke(mix(sim_edge, real_edge, self.mode), 1.0)
                                        return sdf.result
                                    }
                                }
                                flow_badge_text := Label{
                                    width: Fit padding: 0.0 max_lines: 1 text_overflow: Ellipsis
                                    text: "SIM Source · Not hardware-qualified"
                                    draw_text +: {
                                        light: instance(0.0)
                                        mode: instance(0.0)
                                        text_style: mod.widgets.ux.TEXT_CHIP{}
                                        get_color: fn() {
                                            let sim_c = mix(#x8CC8FF, #x084B9C, self.light)
                                            let real_c = mix(mod.widgets.nx.REAL_FG_D, mod.widgets.nx.REAL_FG_L, self.light)
                                            return mix(sim_c, real_c, self.mode)
                                        }
                                    }
                                }
                            }
                        }
                        workspace_tabs := View{
                            width: Fill height: 42 flow: Right padding: Inset{left: 6. right: 12. bottom: 4.}
                            plugin_tabs := View{width: Fill height: Fill flow: Right spacing: 2.}
                            data_tabs := View{width: Fill height: Fill flow: Right spacing: 2.
                                tab_library := mod.widgets.ux.WorkspaceTab{text: "Library"}
                                tab_play := mod.widgets.ux.WorkspaceTab{text: "Replay"}
                                tab_eval := mod.widgets.ux.WorkspaceTab{text: "Evaluate"}
                                use_training := mod.widgets.ux.WorkspaceTab{text: "Use for training"}
                            }
                        }
                        hub_form := View{ visible: false width: Fill height: Fit flow: Right spacing: 8. padding: 12.
                            hub_repo := TextInput{width: Fill height: 44 empty_text: "Dataset repository: owner/name"}
                            hub_go := Button{ text: "Transfer" height: 44 }
                            hub_cancel := Button{ text: "Cancel" height: 44 }
                        }
                        capture_notice := mod.widgets.ux.Card{visible: false width: Fill height: 38 flow: Right padding: Inset{left: 10. right: 6. top: 3. bottom: 3.} spacing: 8. align: Align{y: 0.5}
                            capture_notice_text := Label{width: Fill padding: 0. max_lines: 1 text_overflow: Ellipsis text: "" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_BODY{}}}
                            capture_return := mod.widgets.ux.ToolButton{text: "Go to Record"}
                        }
                        workflow := mod.widgets.ux.Card{visible: false width: Fill height: Fit flow: Down padding: Inset{left: 16. right: 12. top: 10. bottom: 10.} spacing: 10.
                            source_row := View{width: Fill height: Fit flow: Right spacing: 8. align: Align{y: 0.5}
                                wf_sim := mod.widgets.ux.SegmentButton{text: "Simulation"}
                                wf_real := mod.widgets.ux.SegmentButton{text: "Real robot"}
                                wf_source := Label{width: Fill padding: Inset{left: 8.} max_lines: 1 text_overflow: Ellipsis text: "" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_TITLE{}}}
                                wf_start := mod.widgets.ux.PrimaryButton{text: "Start simulation"}
                                wf_operate := mod.widgets.ux.PrimaryButton{text: "Open controls"}
                                wf_stop := mod.widgets.ux.QuietButton{text: "Stop"}
                                wf_more := mod.widgets.ux.QuietButton{text: "More"}
                            }
                            wf_real_types := View{width: Fill height: Fit flow: Right spacing: 8.
                                wf_arm := mod.widgets.ux.SegmentButton{text: "SO-100 / SO-101"}
                                wf_nano := mod.widgets.ux.SegmentButton{text: "Adora Nano"}
                                Filler{}
                                wf_rig := mod.widgets.ux.QuietButton{text: "Load profile…"}
                                wf_edit := mod.widgets.ux.QuietButton{text: "Edit rig"}
                            }
                            wf_guide := Label{visible: false width: Fill height: Fit padding: Inset{top: 4. bottom: 4.} text: "" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_BODY{}}}
                            wf_detail := Label{width: Fill height: Fit padding: 0. text: "" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_META{}}}
                            wf_setup_actions := View{width: Fill height: Fit flow: Flow.Right{wrap: true} spacing: 8.
                                wf_next := mod.widgets.ux.PrimaryButton{text: "Record →"}
                                wf_external := mod.widgets.ux.ToolButton{text: "External stream…"}
                                wf_back := mod.widgets.ux.PrimaryButton{text: "Robot setup →"}
                            }
                            wf_rig_form := View{width: Fill height: Fit flow: Down spacing: 6.
                                View{width: Fill height: Fit flow: Right spacing: 6.
                                    Label{width: 36 padding: 0. text: "Type" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_META{}}}
                                    wf_type := WorkflowInput{width: 110 height: 32 min_height: 32 text: "so101" empty_text: "Robot type"}
                                    Label{width: 58 padding: 0. text: "Follower" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_META{}}}
                                    wf_follower := WorkflowInput{width: Fill height: 32 min_height: 32 empty_text: "Follower serial port · /dev/…"}
                                    Label{width: 50 padding: 0. text: "Leader" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_META{}}}
                                    wf_leader := WorkflowInput{width: Fill height: 32 min_height: 32 empty_text: "Leader serial port · /dev/…"}
                                }
                                View{width: Fill height: Fit flow: Right spacing: 6.
                                    Label{width: 90 padding: 0. text: "Cameras" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_BODY{}}}
                                    wf_cameras := WorkflowInput{width: Fill height: 32 min_height: 32 empty_text: "Camera indices · e.g. 0,1"}
                                    wf_create := mod.widgets.ux.PrimaryButton{text: "Use this rig"}
                                }
                            }
                            wf_capture_fields := View{width: Fill height: Fit flow: Down spacing: 6.
                                View{width: Fill height: Fit flow: Right spacing: 8. align: Align{y: 0.5}
                                    Label{width: 90 padding: 0. text: "Task" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_BODY{}}}
                                    wf_task := WorkflowInput{width: Fill height: 32 min_height: 32 empty_text: "Describe the task to capture"}
                                }
                                View{width: Fill height: Fit flow: Right spacing: 8. align: Align{y: 0.5}
                                    Label{width: 90 padding: 0. text: "Save folder" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_BODY{}}}
                                    wf_destination := WorkflowInput{width: Fill height: 32 min_height: 32 empty_text: "Absolute recording folder"}
                                    wf_browse := mod.widgets.ux.ToolButton{text: "Choose…"}
                                }
                            }
                            wf_capture := View{width: Fill height: Fit flow: Flow.Right{wrap: false} spacing: 8. align: Align{y: 0.5}
                                wf_record := mod.widgets.ux.PrimaryButton{text: "● Record"}
                                wf_finish := mod.widgets.ux.StopButton{text: "■ Stop recording"}
                                wf_save := mod.widgets.ux.PrimaryButton{text: "Save episode"}
                                wf_discard := mod.widgets.ux.ToolButton{text: "Discard take"}
                                wf_replay := mod.widgets.ux.ToolButton{text: "Replay →"}
                                wf_count := Label{width: Fill padding: 0. text: "" draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_META{}}}
                            }
                        }
                        live_bar := View{
                            visible: false width: Fill height: 40 flow: Right spacing: 8.0
                            align: Align{y: 0.5} padding: Inset{left: 6. right: 6. top: 4. bottom: 4.}
                            Label{text: "Dora source" padding: 0.0 draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_META{}}}
                            live_source := TextInput{width: Fill height: 32 min_height: 32 margin: 0.0 text: "/tmp/nano-living.sock"
                                empty_text: "Local stream socket path"
                                padding: Inset{left: 8. right: 8. top: 7. bottom: 7.}
                                draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{}}
                                draw_bg +: {border_radius: 4.0}
                            }
                            live_connect := mod.widgets.ux.ToolButton{text: "Connect"}
                            live_disconnect := mod.widgets.ux.ToolButton{text: "Disconnect"}
                            live_recording := mod.widgets.ux.ToolButton{text: "Open recording" visible: false}
                        }
                        gamepad_help := View{
                            visible: false width: Fill height: Fit flow: Right spacing: 8.0
                            align: Align{y: 0.5} padding: Inset{left: 10. right: 6. top: 4. bottom: 4.}
                            gamepad_mapping := Label{width: Fill height: Fit padding: 0.0 max_lines: 3 text_overflow: Ellipsis text: ""
                                draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_META{}}}
                            gamepad_setup := mod.widgets.ux.PrimaryButton{text: "Robot setup"}
                        }
                        setup_page := View{
                                visible: false width: Fill height: Fit flow: Down padding: 6.0
                                setup_card := mod.widgets.ux.Card{
                                    width: Fill height: Fit flow: Down padding: 8.0 spacing: 6.0
                                    setup_title := Label{width: Fill padding: 0.0 text: "Set up your robot"
                                        draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_TITLE{}} }
                                    setup_description := Label{width: Fill height: Fit padding: 0.0 text: ""
                                        draw_text +: {color: mod.theme.color_text text_style: mod.widgets.ux.TEXT_META{}} }
                                    setup_actions := View{width: Fill height: Fit flow: Flow.Right{wrap: true} spacing: 8.0
                                        setup_rig := mod.widgets.nx.Primary{height: 32 min_height: 32 padding: Inset{left: 12. right: 12. top: 0. bottom: 0.} text: "Robot setup →"}
                                        setup_rescan := mod.widgets.ux.ToolButton{text: "Check connections"}
                                        setup_replay := mod.widgets.ux.ToolButton{text: "Open replay"}
                                    }
                                }
                            }
                        pages := View{
                            width: Fill height: Fill flow: Overlay
                            page_library := LibraryScreen{}
                            page_play := PlayScreen{visible: false}
                            page_eval := EvalScreen{visible: false}

                        }
                        // D-089：整条 Studio **一个**宿主级底部状态条。放在 `pages`
                        // 之后、`workspace` 之内，所以切页面它不动，连接与选中的
                        // 运行也不动。折叠时只占一行（徽标 + 设备 + 运行摘要 +
                        // 就地故障），展开才露出运行选择器、节点与最近日志。
                        //
                        // 配色与 node_status 面板同源：成对的明暗常量 + 一个
                        // `light` 实例，因此背景和文字任何时候都配得上，不依赖
                        // 宿主的 `mod.theme.*`。
                        node_strip := View{
                            width: Fill height: Fit flow: Down visible: false
                            show_bg: true
                            draw_bg +: {
                                light: instance(0.0)
                                pixel: fn() {
                                    let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                                    sdf.rect(0.0, 0.0, self.rect_size.x, self.rect_size.y)
                                    sdf.fill(mix(#x1A1A1E, #xF2F2F7, self.light))
                                    return sdf.result
                                }
                            }
                            strip_head := View{
                                width: Fill height: 34 flow: Right spacing: 10.0
                                align: Align{y: 0.5}
                                padding: Inset{left: 14. right: 10. top: 0. bottom: 0.}
                                // 折叠状态下唯一能说明「这一条是什么」的文字。没有
                                // 它，用户看到的是一排数字与按钮，不知道入口叫节点状态。
                                strip_title := Label{width: Fit text: "Node status"
                                    draw_text +: {
                                        light: instance(0.0)
                                        text_style: mod.widgets.ux.TEXT_TITLE{}
                                        get_color: fn() { return mix(#xF2F2F5, #x1C1C1E, self.light) }
                                    }}
                                strip_badge := Label{width: Fit text: ""
                                    draw_text +: {
                                        light: instance(0.0)
                                        text_style: mod.widgets.ux.TEXT_CHIP{}
                                        get_color: fn() { return mix(#xB0B0B8, #x5B5B63, self.light) }
                                    }}
                                strip_device := Label{width: Fit text: ""
                                    draw_text +: {
                                        light: instance(0.0)
                                        text_style: mod.widgets.ux.TEXT_META{}
                                        get_color: fn() { return mix(#xB0B0B8, #x5B5B63, self.light) }
                                    }}
                                strip_run := StripText{}
                                strip_summary := StripText{}
                                strip_toggle := mod.widgets.ux.ToolButton{text: "Expand"}
                            }
                            // 故障与链路说明各占一行：一个是「这次运行里出了什么」，
                            // 一个是「这条链路本身怎么了」。混成一句会让人以为是
                            // 节点报的。
                            strip_failure := StripAlert{visible: false}
                            strip_note := StripNote{}
                            // 默认收起：一开始只占一行，不给主画面让位的事免谈。
                            strip_body := View{
                                width: Fill height: Fit flow: Down spacing: 8.0 visible: false
                                padding: Inset{left: 14. right: 10. top: 6. bottom: 10.}
                                strip_picker := View{
                                    width: Fill height: Fit flow: Right spacing: 6.0
                                    align: Align{y: 0.5}
                                    strip_pick_0 := mod.widgets.ux.ToolButton{text: "" visible: false}
                                    strip_pick_1 := mod.widgets.ux.ToolButton{text: "" visible: false}
                                    strip_pick_2 := mod.widgets.ux.ToolButton{text: "" visible: false}
                                    strip_pick_3 := mod.widgets.ux.ToolButton{text: "" visible: false}
                                    strip_overflow := StripNote{}
                                }
                                strip_nodes := StripLines{}
                                strip_logs := StripMono{}
                                strip_actions := View{
                                    width: Fill height: Fit flow: Right spacing: 8.0
                                    align: Align{y: 0.5}
                                    // 项目自己的文本框（与「任务描述」「录制目录」同一个件），
                                    // 所以底色/描边/明暗跟着宿主走；占位符不留 makepad 的
                                    // 出厂 "Your text here"，写成用户看得懂的地址提示。
                                    strip_addr := WorkflowInput{width: Fill height: 28 min_height: 28
                                        empty_text: "Board address · host:port"}
                                    strip_connect := mod.widgets.ux.ToolButton{text: "Connect"}
                                    strip_stop := mod.widgets.ux.ToolButton{text: "Disconnect"}
                                    strip_details := mod.widgets.ux.ToolButton{text: "Details"}
                                }
                            }
                        }
                    }
                    language_hint := Tooltip{
                        width: 0 height: 0
                        content +: {padding: 8.
                            tooltip_label +: {width: Fit text: "English / 简体中文"}
                        }
                    }
                }
            }
            replay_window := Window{
                window.title: "DoRobot Studio — Replay"
                window.inner_size: vec2(1280, 900)
                create_on_start: false
                body +: {flow: Down width: Fill height: Fill
                    monitor_bar := View{width: Fill height: 56 flow: Right padding: 6.0
                        monitor_title := Label{width: Fill text: "Replay · shared episode and playback" draw_text.color: mod.theme.color_text}
                        close_monitor := Button{height: 44 text: "Close window"}
                    }
                    monitor_play := PlayScreen{
                        upper +: {grid +: {persistence_key: "replay-monitor-layout.json"}}
                        panel_tools +: {new_window +: {visible: false}}
                    }
                }
            }
        }
    }
}

enum FolderRequest {
    Dataset,
    Recording,
    Download(String),
}

#[derive(Clone, Debug, PartialEq)]
struct LiveControlsSnapshot {
    selected_plugin: Option<String>,
    screen: Screen,
    nexus_record: bool,
    workflow: dorobot_studio_core::api::workflow::WorkflowState,
    recording: bool,
    has_last_take: bool,
    profile_label: String,
    record_saved: u32,
    has_nano: bool,
    nano_active: bool,
    has_live: bool,
    live_task: String,
    live_conn_phase: Option<dorobot_studio_core::api::live::ConnectionPhase>,
    live_conn_has_dataset: bool,
    rig_editing: bool,
    external_stream: bool,
    workflow_help: bool,
    workflow_more: bool,
    language: Language,
    light_bits: u64,
}

#[derive(Script, ScriptHook)]
pub struct App {
    #[live]
    ui: WidgetRef,
    #[rust]
    language: Language,
    #[rust]
    localizer: Localizer,
    /// Production backend by default; generated fixtures require explicit demo mode.
    #[rust(make_backend())]
    backend: Box<dyn Backend>,
    #[rust(dorobot_flex::plugins::builtin_plugins())]
    plugins: PluginRegistry,
    #[rust(false)]
    started: bool,
    #[rust]
    rig_editing: bool,
    #[rust]
    external_stream: bool,
    #[rust]
    workflow_help: bool,
    #[rust]
    workflow_more: bool,
    #[rust]
    playback_timer: Timer,
    #[rust]
    last_tick: Option<std::time::Instant>,
    #[rust]
    last_refresh: Option<std::time::Instant>,
    #[rust]
    hub_upload: Option<bool>,
    #[rust]
    folder_request: Option<FolderRequest>,
    #[rust]
    monitor_open: bool,
    #[rust(196.0)]
    sidebar_width: f64,
    #[rust]
    resizing_sidebar: bool,
    #[rust(Screen::Library)]
    data_screen: Screen,

    // ---- 底部状态条（D-089）----
    //
    // 连接与运行选择住在 App 里，不在任何一个插件面板里：面板随页面可见性
    // 起落，而这条链路要跨页面活着。
    #[rust]
    strip: StripSession,
    #[rust(StripView::Collapsed)]
    strip_view: StripView,
    /// 上一帧写进去的字。相同就不重写——`set_text` 会触发布局，每帧都写等于
    /// 每帧重排一次。
    #[rust]
    strip_drawn: Option<StripModel>,
    /// 上一次下发给这条的明暗值；变化时才重新推送。
    #[rust]
    strip_theme: Option<f64>,
    /// 地址框是否已经预填过。只填一次：用户清空它多半是要换地址，反复回填等于
    /// 跟他抢键盘。
    #[rust]
    strip_addr_seeded: bool,
    /// 上次写字时用的语言。切语言时模型没变，但字得重写一遍——否则底部这一条
    /// 会停在旧语言上，直到下一次数据变化才跟上。
    #[rust]
    strip_lang: Option<Language>,
    /// 当前激活的工作流轨道（仿真闭环 vs 实机 / 20T 端侧闭环）。
    #[rust(WorkflowTrack::Sim)]
    flow_track: WorkflowTrack,
    /// 上一次渲染双流程引导条的文字快照；仅在轨道/步骤/语言或样式重载变化时重设按钮文案。
    #[rust]
    flow_drawn: Option<(WorkflowTrack, Option<usize>, Language, u64)>,
    /// 上一次同步工作流与实机控制条的状态快照；未变化时跳过无谓的 `script_apply_eval!` 重绘。
    #[rust]
    live_controls_drawn: Option<LiveControlsSnapshot>,
    /// Wayland + IBus 场景下 `makepad-hal` 丢弃英文 `wl_keyboard` 字符的兜底缓冲。
    #[rust]
    wayland_ascii: WaylandAsciiFallback,
}

impl App {
    fn navigate(&mut self, screen: Screen) {
        self.plugins.follow_navigation();
        let target = if self.plugins.screen_available(screen) { screen } else { self.data_screen };
        self.backend.dispatch(Intent::Navigate(target));
    }
    fn open_panel(&mut self, panel: PanelDescriptor) {
        if let Some(screen) = panel.legacy_screen {
            self.navigate(screen);
        } else if let Err(error) = self.plugins.select(panel.id) {
            ::log::warn!("{error}");
        }
    }
    fn activate_workflow_target(&mut self, target: WorkflowTarget) {
        match target {
            WorkflowTarget::Panel(id) => {
                self.open_panel(PanelDescriptor {
                    id,
                    title: "",
                    legacy_screen: None,
                });
            }
            WorkflowTarget::Screen { screen, simulation } => {
                self.external_stream = false;
                self.backend.dispatch(Intent::SelectSimulation(simulation));
                self.navigate(screen);
            }
        }
    }
    fn sync_flow_bar(&mut self, cx: &mut Cx) {
        let mut bar = self.ui.widget(cx, ids!(flow_bar));
        if bar.is_empty() {
            return;
        }
        let (track, active_step) = workflow_guide::resolve(
            self.flow_track,
            self.plugins.selected(),
            self.backend.screen(),
            self.backend.workflow().simulation,
        );
        self.flow_track = track;

        let light = frame::light_mode();
        let mode = track.accent();
        let sim_on = if track == WorkflowTrack::Sim { 1.0 } else { 0.0 };
        let real_on = if track == WorkflowTrack::Real { 1.0 } else { 0.0 };

        script_apply_eval!(cx, bar, {
            draw_bg +: { light: #(light) mode: #(mode) }
        });
        for path in [
            ids!(flow_bar.flow_mode_group) as &[LiveId],
            ids!(flow_bar.flow_step_track),
            ids!(flow_bar.flow_divider),
        ] {
            let mut w = self.ui.widget(cx, path);
            if !w.is_empty() {
                script_apply_eval!(cx, w, { draw_bg +: { light: #(light) } });
            }
        }
        for path in [
            ids!(flow_bar.flow_arrow_0) as &[LiveId],
            ids!(flow_bar.flow_arrow_1),
            ids!(flow_bar.flow_arrow_2),
        ] {
            let mut arrow = self.ui.widget(cx, path);
            if !arrow.is_empty() {
                script_apply_eval!(cx, arrow, { draw_text +: { light: #(light) } });
            }
        }
        for (path, on, accent) in [
            (ids!(flow_bar.flow_mode_sim) as &[LiveId], sim_on, 0.0_f64),
            (ids!(flow_bar.flow_mode_real), real_on, 1.0_f64),
        ] {
            let mut btn = self.ui.widget(cx, path);
            if !btn.is_empty() {
                script_apply_eval!(cx, btn, {
                    draw_bg +: { light: #(light) on: #(on) accent: #(accent) }
                    draw_text +: { light: #(light) on: #(on) }
                });
            }
        }
        let step_paths: [&[LiveId]; workflow_guide::STEP_COUNT] = [
            ids!(flow_bar.flow_step_0),
            ids!(flow_bar.flow_step_1),
            ids!(flow_bar.flow_step_2),
            ids!(flow_bar.flow_step_3),
        ];
        for (idx, path) in step_paths.iter().enumerate() {
            let on = if active_step == Some(idx) { 1.0 } else { 0.0 };
            let done = if active_step.is_some_and(|a| idx < a) { 1.0 } else { 0.0 };
            let mut btn = self.ui.widget(cx, path);
            if !btn.is_empty() {
                script_apply_eval!(cx, btn, {
                    draw_bg +: { light: #(light) on: #(on) accent: #(mode) done: #(done) }
                    draw_text +: { light: #(light) on: #(on) accent: #(mode) }
                });
            }
        }
        let mut prefix = self.ui.widget(cx, ids!(flow_bar.flow_prefix));
        script_apply_eval!(cx, prefix, {
            draw_text +: { light: #(light) mode: #(mode) }
        });
        let mut badge = self.ui.widget(cx, ids!(flow_bar.flow_badge));
        if !badge.is_empty() {
            script_apply_eval!(cx, badge, {
                draw_bg +: { light: #(light) mode: #(mode) }
            });
        }
        let mut badge_text = self.ui.widget(cx, ids!(flow_bar.flow_badge.flow_badge_text));
        if !badge_text.is_empty() {
            script_apply_eval!(cx, badge_text, {
                draw_text +: { light: #(light) mode: #(mode) }
            });
        }

        let key = (track, active_step, self.language, cx.reload_generation);
        if self.flow_drawn == Some(key) {
            return;
        }
        self.flow_drawn = Some(key);

        self.ui
            .label(cx, ids!(flow_bar.flow_prefix))
            .set_text(cx, WorkflowTrack::guide_prefix(self.language));
        self.ui
            .button(cx, ids!(flow_bar.flow_mode_sim))
            .set_text(cx, WorkflowTrack::Sim.mode_label(self.language));
        self.ui
            .button(cx, ids!(flow_bar.flow_mode_real))
            .set_text(cx, WorkflowTrack::Real.mode_label(self.language));
        for (spec, path) in track.steps().iter().zip(step_paths.iter()) {
            self.ui.button(cx, path).set_text(cx, spec.label(self.language));
        }
        let badge_label = track.source_badge(active_step, self.language);
        self.ui
            .label(cx, ids!(flow_bar.flow_badge.flow_badge_text))
            .set_text(cx, &badge_label);
    }
    fn sync_workspace_navigation(&mut self, cx: &mut Cx) {
        if self.plugins.selected().is_none() && !self.plugins.screen_available(self.backend.screen()) {
            self.navigate(self.data_screen);
        }
        let screen = self.backend.screen();
        self.plugins.sync_navigation(cx, screen);
        let plugin = self.plugins.active_plugin(screen);
        let data = plugin.is_none() && self.plugins.selected().is_none()
            && matches!(screen, Screen::Library | Screen::Play | Screen::Eval);
        if data && matches!(screen, Screen::Library | Screen::Play | Screen::Eval) {
            self.data_screen = screen;
        }
        self.ui.label(cx, ids!(page_title)).set_text(cx, plugin.map_or("Data workspace", |p| p.title));
        let show_plugin_tabs = !data && plugin.is_some_and(|p| p.panels.len() > 1);
        self.ui.widget(cx, ids!(workspace_tabs)).set_visible(cx, data || show_plugin_tabs);
        self.ui.widget(cx, ids!(workspace_tabs.plugin_tabs)).set_visible(cx, show_plugin_tabs);
        self.ui.widget(cx, ids!(workspace_tabs.data_tabs)).set_visible(cx, data);
        let light = frame::light_mode();
        frame::sync_nav_button(cx, &self.ui.widget(cx, ids!(data_workspace)), data, light);
        let data_tabs = self.ui.widget(cx, ids!(workspace_tabs.data_tabs));
        let nexus = self.backend.nexus();
        let use_training = data_tabs.button(cx, ids!(use_training));
        use_training.set_visible(cx, nexus.is_some() && self.backend.dataset_id().is_some());
        use_training.set_enabled(cx, nexus.is_some_and(|state| state.allows(&NexusIntent::UseOpenDataset)));
        frame::sync_nav_button(cx, &data_tabs.widget(cx, ids!(use_training)), false, light);
        for (path, target) in [(ids!(tab_library) as &[LiveId], Screen::Library), (ids!(tab_play), Screen::Play), (ids!(tab_eval), Screen::Eval)] {
            frame::sync_nav_button(cx, &data_tabs.widget(cx, path), data && screen == target, light);
        }
    }
    fn sync_plugins(&mut self, cx: &mut Cx) {
        let live_controls = self.backend.screen() != Screen::Live || self.external_stream
            || self.backend.hardware().nano.is_some()
            || self.backend.live_connection().is_some_and(|c| c.phase.active());
        self.plugins.sync(cx, &PanelContext { backend: &*self.backend, language: self.language, rig_editing: self.rig_editing,
            show_help: self.workflow_help, show_details: self.workflow_more, live_controls });
    }
    fn sync_periodic_plugins(&mut self, cx: &mut Cx) -> bool {
        let live_controls = self.backend.screen() != Screen::Live || self.external_stream
            || self.backend.hardware().nano.is_some()
            || self.backend.live_connection().is_some_and(|c| c.phase.active());
        self.plugins.sync_periodic(cx, &PanelContext { backend: &*self.backend, language: self.language, rig_editing: self.rig_editing,
            show_help: self.workflow_help, show_details: self.workflow_more, live_controls })
    }
    fn localize(&mut self, cx: &mut Cx) {
        let mut protected = std::collections::HashSet::new();
        let mut protect = |path: &str| {
            let path: Vec<_> = path.split('.').map(LiveId::from_str).collect();
            let widget = self.ui.widget(cx, &path);
            if !widget.is_empty() { protected.insert(widget.widget_uid()); }
        };
        // These captions are data, not UI messages, even if a user names their
        // dataset/task "Record". Editable values are excluded by Localizer too.
        for i in 0..6 {
            let row = if i < 3 { "row_a" } else { "row_b" };
            for suffix in ["head.title", "body.name"] {
                protect(&format!("page_library.left_col.grid.{row}.card_{i}.{suffix}"));
            }
            protect(&format!("page_record.body.left.traces.tr_body.trace_{i}.jn"));
            protect(&format!("page_hardware.content.camera_a_panel.content.calib.joints.joint_{i}.jname"));
        }
        for i in 0..2 {
            for suffix in ["dev_name", "dev_detail"] {
                protect(&format!("page_library.hardware_rail.hw_body.dev_{i}.text_col.{suffix}"));
            }
            if self.backend.record().cameras.get(i).is_some() {
                protect(&format!("page_record.body.left.cams.cam_{i}.head.title"));
            }
        }
        if !self.backend.record().profile_label.is_empty() { protect("page_record.sbar.profile.label"); }
        if !self.backend.record().task.is_empty() { protect("page_record.sbar.task"); }
        if !self.backend.eval().checkpoint.is_empty() { protect("page_eval.pbar.ckpt.label"); }
        // Node status 面板的这些标签写的是**观测到的数据**（节点名、时间戳、
        // mismatch 原文、计数），不是 UI 文案。宿主的 localize 每帧都会跑一遍，
        // 若让它参与，它会把上一轮缓存下来的旧文字再写回控件——实测表现就是
        // 「连接已建立、数据已收到、界面逐字节没变」。逐条列出受保护的标签，
        // 面板自己负责这一屏的数据文字；标题与按钮仍照常随语言切换。
        // 路径必须写到实际嵌套层（面板根挂在 `pages` 下，id 即面板 id）。
        for path in [
            "pages.node_status.top.badge",
            "pages.node_status.live_state",
            "pages.node_status.source",
            "pages.node_status.detail",
            "pages.node_status.caption_state",
            "pages.node_status.notice",
            "pages.node_status.body.failure_card.failure",
            "pages.node_status.body.nodes_card.nodes_title",
            "pages.node_status.body.nodes_card.nodes",
            "pages.node_status.body.logs_card.logs_head.logs_title",
            "pages.node_status.body.logs_card.logs",
        ] {
            protect(path);
        }
        // 底部状态条同理：徽标、设备、运行短名、摘要、故障行、链路说明、节点行、
        // 日志行、选择器上的短名与溢出说明，全是**观测到的数据**。宿主每帧的
        // localize 若参与，会把上一轮缓存的旧文字写回去，屏幕上就会「连着却一直
        // 显示旧状态」。按钮文字（展开/连接/断开/详情）不在此列，仍随语言切换。
        for path in [
            "node_strip.strip_head.strip_badge",
            "node_strip.strip_head.strip_device",
            "node_strip.strip_head.strip_run",
            "node_strip.strip_head.strip_summary",
            "node_strip.strip_failure",
            "node_strip.strip_note",
            "node_strip.strip_body.strip_nodes",
            "node_strip.strip_body.strip_logs",
            "node_strip.strip_body.strip_picker.strip_overflow",
            "node_strip.strip_body.strip_picker.strip_pick_0",
            "node_strip.strip_body.strip_picker.strip_pick_1",
            "node_strip.strip_body.strip_picker.strip_pick_2",
            "node_strip.strip_body.strip_picker.strip_pick_3",
        ] {
            protect(path);
        }
        for page in ["page_play", "hardware_teleop", "monitor_play"] {
            for path in play::custom_camera_caption_paths(self.backend.playback()) {
                protect(&format!("{page}.{path}"));
            }
            protect(&format!("{page}.upper.tree.tree_head.title"));
            if self.backend.playback().live.is_none() { protect(&format!("{page}.upper.side.side_body.task_t")); }
            for i in 0..3 { protect(&format!("{page}.upper.tree.tree_body.grp_{i}")); }
        }
        // This SDK panel consumes PanelContext.language itself, including dynamic user names.
        protect("robot_manager");
        // Orchestration manages its own bilingual labels, placeholders, and dynamic statuses.
        protect("pages.orchestration");
        // Dual-workflow bar manages its own bilingual labels and active-step provenance badge.
        protect("flow_bar");
        self.localizer.apply(cx, &self.ui, self.language, &protected);
    }

    fn display_status(&self) -> &str {
        if self.plugins.selected().is_some_and(|p| p.starts_with("aisle_")) {
            return self.backend.status().filter(|s| !s.is_empty() && !s.starts_with("Choose Simulation or Real robot")).unwrap_or("AISLE · Nexus simulation");
        }
        if matches!(
            self.plugins.selected(),
            Some("hardware_live_mirror" | "nexus_setup" | "nexus_train" | "nexus_rollout" | "orchestration")
        )
            || (self.backend.screen() == Screen::Record && self.nexus_record())
        {
            return "";
        }
        let status = self.backend.status().unwrap_or("Demo · no hardware connected");
        if status.starts_with("Simulation setup") { "Ready" }
        else if status.starts_with("Real robot setup") || status.starts_with("Choose a USB serial port") { "Not connected" }
        else { status }
    }
    fn sync_workflow(&self, cx: &mut Cx) {
        let state = self.backend.workflow();
        let screen = self.backend.screen();
        let mirror = self.plugins.selected() == Some("hardware_live_mirror");
        let setup = screen == Screen::Hardware && !mirror;
        let record = screen == Screen::Record && !mirror && !self.nexus_record();
        let simulation = state.simulation;
        let pending = if simulation { state.pending() } else { self.backend.record().recording || self.backend.record().last_take.is_some() };
        let nano = self.backend.hardware().nano.is_some();
        let has_profile = !self.backend.record().profile_label.is_empty();
        let real_form = setup && !simulation && !nano && (!has_profile || self.rig_editing);
        let capture_ready = simulation && (state.ready || state.pending() || state.phase == "error" || state.dataset.is_some());
        let fields = real_form || (record && capture_ready && state.phase != "recording");
        self.ui.widget(cx, ids!(capture_notice)).set_visible(cx, pending && !record);
        self.ui.label(cx, ids!(capture_notice_text)).set_text(cx, &if simulation { format!("{} · {} frames", if state.phase == "recording" { "● Recording" } else { "Unsaved take" }, state.frames) } else if self.backend.record().recording { "● Recording".into() } else { "Unsaved take".into() });
        self.ui.widget(cx, ids!(workflow)).set_visible(cx, setup || (record && (capture_ready || (!simulation && !nano && has_profile))));
        self.ui.widget(cx, ids!(source_row)).set_visible(cx, setup);
        self.ui.widget(cx, ids!(wf_real_types)).set_visible(cx, setup && !simulation);
        for (path, selected) in [(ids!(wf_sim),simulation),(ids!(wf_real),!simulation),(ids!(wf_arm),!nano),(ids!(wf_nano),nano)] {
            let mut button = self.ui.widget(cx,path);
            let selected = if selected { 1.0 } else { 0.0 };
            script_apply_eval!(cx, button, {draw_bg +: {on: #(selected)} draw_text +: {on: #(selected)}});
        }
        self.ui.label(cx, ids!(wf_source)).set_text(cx, if simulation { "Nano · Living room" } else if nano { "Adora Nano" } else { "Arm rig" });
        self.ui.widget(cx, ids!(help_toggle)).set_visible(cx, setup || (screen == Screen::Live && self.backend.playback().live.is_some()) || (record && (capture_ready || (!simulation && !nano && has_profile))));
        self.ui.button(cx, ids!(help_toggle)).set_text(cx, if self.workflow_help { "Hide help" } else { "Help" });
        self.ui.button(cx, ids!(wf_more)).set_text(cx, if self.workflow_more { "Less" } else { "More" });
        self.ui.widget(cx, ids!(wf_guide)).set_visible(cx, self.workflow_help);
        self.ui.label(cx, ids!(wf_guide)).set_text(cx, if simulation {
            if setup { "Model zeros and limits are preset. Restart to reset.\nPS4/PS5: hold L1 to move; release to stop. R1 changes control mode." }
            else { "Captures all 3 cameras, depth, joints and scene data. 5 fps in simulation time.\nStop → Save → Replay. Discard removes only the unsaved take." }
        } else if nano { "Connect the USB serial port to drive the base. Bus test checks commands without motors.\nArm/head calibration and camera capture are unavailable with this driver." }
        else { "Connect follower, leader and cameras, then save the rig.\nCalibrate each device before recording. Press Continue only when the calibration prompt asks." });
        let detail = if simulation {
            if state.phase == "saved" || (state.phase == "idle" && ((state.active && state.ready) || (!state.active && (state.detail.starts_with("Nano · Living room") || state.detail.starts_with("Simulation stopped.") || state.detail.starts_with("Unsaved take discarded."))))) { String::new() }
            else if state.phase == "recording" { "3 cameras · 17 joints · 5 sim fps".into() }
            else { state.detail.clone() }
        } else if nano { "Base only · arms, head and cameras unavailable".into() }
        else if state.calibrated { "Calibration complete".into() }
        else { String::new() };
        self.ui.label(cx, ids!(wf_detail)).set_text(cx,&detail);
        self.ui.widget(cx, ids!(wf_detail)).set_visible(cx,!detail.is_empty() && !(record && state.phase == "recording"));
        self.ui.widget(cx, ids!(wf_back)).set_visible(cx, false);
        self.ui.widget(cx, ids!(wf_rig_form)).set_visible(cx, real_form);
        self.ui.widget(cx, ids!(wf_capture_fields)).set_visible(cx, fields);
        for path in [ids!(wf_task), ids!(wf_destination), ids!(wf_browse)] {
            self.ui.widget(cx, path).set_disabled(cx, simulation && state.pending() && state.phase != "review");
        }
        self.ui.widget(cx, ids!(wf_start)).set_visible(cx, simulation && setup && !state.active);
        self.ui.widget(cx, ids!(wf_stop)).set_visible(cx, simulation && setup && state.active);
        self.ui.button(cx, ids!(wf_stop)).set_enabled(cx, !state.pending());
        self.ui.widget(cx, ids!(wf_operate)).set_visible(cx, setup && ((simulation && state.ready) || self.backend.hardware().nano.as_ref().is_some_and(|n|n.active)));
        self.ui.widget(cx, ids!(wf_edit)).set_visible(cx, setup && !simulation && has_profile && !nano);
        self.ui.button(cx, ids!(wf_edit)).set_text(cx, if self.rig_editing { "Cancel changes" } else { "Edit rig" });
        self.ui.widget(cx, ids!(wf_rig)).set_visible(cx, !simulation && setup && !nano);
        self.ui.widget(cx, ids!(wf_next)).set_visible(cx, setup && !simulation && state.calibrated);
        self.ui.widget(cx, ids!(wf_external)).set_visible(cx, setup && self.workflow_more);
        self.ui.widget(cx, ids!(wf_setup_actions)).set_visible(cx, setup && (self.workflow_more || (!simulation && state.calibrated)));
        self.ui.widget(cx, ids!(wf_capture)).set_visible(cx, record && (capture_ready || self.backend.record().saved > 0));
        self.ui.widget(cx, ids!(wf_record)).set_visible(cx, simulation && !state.pending());
        self.ui.widget(cx, ids!(wf_finish)).set_visible(cx, simulation && state.phase == "recording");
        self.ui.widget(cx, ids!(wf_save)).set_visible(cx, simulation && state.phase == "review");
        self.ui.widget(cx, ids!(wf_discard)).set_visible(cx, simulation && matches!(state.phase.as_str(), "review" | "error"));
        self.ui.button(cx, ids!(wf_record)).set_enabled(cx, state.can_record());
        self.ui.button(cx, ids!(wf_finish)).set_enabled(cx, state.phase == "recording");
        self.ui.button(cx, ids!(wf_save)).set_enabled(cx, state.phase == "review");
        self.ui.button(cx, ids!(wf_discard)).set_enabled(cx, matches!(state.phase.as_str(), "review" | "error"));
        self.ui.widget(cx, ids!(wf_replay)).set_visible(cx, if simulation { state.dataset.is_some() && !state.pending() } else { self.backend.record().saved > 0 });
        self.ui.label(cx, ids!(wf_count)).set_text(cx, &if simulation { format!("{} frames · {:.1}s · {} saved",state.frames,state.frames as f64 / 5.,state.saved) } else { format!("{} saved episodes",self.backend.record().saved) });
        frame::apply_light(cx, &self.ui, &[
            (ids!(help_toggle),frame::Themed::Both),(ids!(wf_more),frame::Themed::Both),(ids!(workflow),frame::Themed::Bg),(ids!(capture_notice),frame::Themed::Bg),(ids!(capture_return),frame::Themed::Both),
            (ids!(wf_edit),frame::Themed::Both),(ids!(wf_arm),frame::Themed::Both),(ids!(wf_nano),frame::Themed::Both),(ids!(wf_back),frame::Themed::Both),
            (ids!(wf_type),frame::Themed::Bg),(ids!(wf_follower),frame::Themed::Bg),(ids!(wf_leader),frame::Themed::Bg),(ids!(wf_cameras),frame::Themed::Bg),(ids!(wf_task),frame::Themed::Bg),(ids!(wf_destination),frame::Themed::Bg),
            (ids!(wf_sim),frame::Themed::Both),(ids!(wf_real),frame::Themed::Both),
            (ids!(wf_start),frame::Themed::Both),(ids!(wf_stop),frame::Themed::Both),
            (ids!(wf_operate),frame::Themed::Both),(ids!(wf_rig),frame::Themed::Both),
            (ids!(wf_next),frame::Themed::Both),(ids!(wf_external),frame::Themed::Both),
            (ids!(wf_create),frame::Themed::Both),(ids!(wf_browse),frame::Themed::Both),
            (ids!(wf_record),frame::Themed::Both),(ids!(wf_finish),frame::Themed::Both),
            (ids!(wf_save),frame::Themed::Both),(ids!(wf_discard),frame::Themed::Both),(ids!(wf_replay),frame::Themed::Both),
        ],frame::light_mode());
    }
    fn nexus_record(&self) -> bool {
        self.backend.nexus().is_some_and(|state| state.kind == Some(NexusKind::Capture) && state.busy)
    }
    fn sync_live_controls(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        let connection = self.backend.live_connection();
        let record = self.backend.record();
        let playback = self.backend.playback();
        let snapshot = LiveControlsSnapshot {
            selected_plugin: self.plugins.selected().map(str::to_owned),
            screen: self.backend.screen(),
            nexus_record: self.nexus_record(),
            workflow: self.backend.workflow().clone(),
            recording: record.recording,
            has_last_take: record.last_take.is_some(),
            profile_label: record.profile_label.clone(),
            record_saved: record.saved,
            has_nano: self.backend.hardware().nano.is_some(),
            nano_active: self
                .backend
                .hardware()
                .nano
                .as_ref()
                .is_some_and(|n| n.active),
            has_live: playback.live.is_some(),
            live_task: playback.stats.task.clone(),
            live_conn_phase: connection.map(|c| c.phase),
            live_conn_has_dataset: connection.is_some_and(|c| c.dataset.is_some()),
            rig_editing: self.rig_editing,
            external_stream: self.external_stream,
            workflow_help: self.workflow_help,
            workflow_more: self.workflow_more,
            language: self.language,
            light_bits: light.to_bits(),
        };
        let drifted = self
            .ui
            .widget(cx, ids!(workflow))
            .borrow::<View>()
            .is_some_and(|v| frame::light_needs_apply(frame::read_light(cx, &v.draw_bg), light));
        if !drifted && self.live_controls_drawn.as_ref() == Some(&snapshot) {
            return;
        }
        self.live_controls_drawn = Some(snapshot);

        if self.plugins.selected().is_some() {
            for path in [ids!(workflow), ids!(live_bar), ids!(gamepad_help)] {
                self.ui.widget(cx, path).set_visible(cx, false);
            }
            return;
        }
        self.sync_workflow(cx);
        let live = self.backend.screen() == Screen::Live;
        let teleop = matches!(self.backend.screen(), Screen::Live | Screen::Record) && self.backend.playback().live.is_some();
        self.ui.flex_panels(cx, ids!(hardware_teleop.upper.grid)).set_external_source(cx, self.external_stream);
        self.ui.widget(cx, ids!(live_bar)).set_visible(cx, live && self.external_stream && self.backend.hardware().nano.is_none());
        self.ui.widget(cx, ids!(gamepad_help)).set_visible(cx, teleop && !self.external_stream);
        self.ui.widget(cx,ids!(gamepad_setup)).set_visible(cx, live);
        self.ui.widget(cx,ids!(hardware_teleop.toolbar.camera_hint)).set_visible(cx, self.workflow_help);
        if teleop {
            self.ui.button(cx, ids!(gamepad_setup)).set_text(cx, if self.backend.screen() == Screen::Record { "Robot setup" } else { "Record →" });
            let phase = &self.backend.playback().stats.task;
            let mapping = if phase.starts_with("AISLE autonomous") {
                if self.language == Language::Chinese { "AISLE · 自主仿真" } else { "AISLE · Autonomous simulation" }
            } else if phase.contains("SO-101 leader · Right arm") {
                // The runtime prefixes "Recording"/"Preview only", so match on
                // the controller words. The leader arm is not a gamepad: no
                // enable hold and no mode button, so the pad prompts below
                // would be a lie. A stopped stream holds; it is not a stop.
                if self.language == Language::Chinese {
                    "主臂跟随 · 主臂停发即保持位姿 · 无需按键"
                } else {
                    "Leader arm following · if it stops publishing, the arm holds · no buttons"
                }
            } else if phase.contains("F710 · Right arm") {
                // Pinned to the right arm (no R1 mode cycling). Releasing L1
                // stops motion but the pad keeps publishing, so the arm holds
                // instead of timing out.
                if self.language == Language::Chinese {
                    "按住 L1 移动 · 松手停动（仍在发送）· 左摇杆 J1/J2 · 右摇杆 J3/J4 · 十字键 J5 · B/A 夹爪"
                } else {
                    "Hold L1 to move · release stops motion (still publishing) · Left stick: J1/J2 · Right stick: J3/J4 · D-pad: J5 · B/A: gripper"
                }
            } else if !self.workflow_help { "Hold L1 to move · Release to stop · R1 mode" } else if phase.contains("Left arm") || phase.contains("Right arm") {
                dorobot_flex::ui::play::ARM_CONTROL_MAP
            } else if phase.contains("Head") {
                "L1: hold to move · R1: change mode · Left stick: head pan / tilt · Options: pause"
            } else {
                "Hold L1 + left stick ↑/↓ to drive · Right stick ←/→ to turn · D-pad also drives / turns · R1: change mode · Options: pause"
            };
            // Keep every control visible, including J5, when other joints
            // reach their limits. Limit/recovery feedback lives in the 3D panel.
            self.ui.label(cx, ids!(gamepad_mapping)).set_text(cx, mapping);
        }
        let connection = self.backend.live_connection();
        let active = connection.is_some_and(|c| c.phase.active());
        self.ui.button(cx, ids!(live_connect)).set_text(cx, if active { "Reconnect" } else { "Connect" });
        self.ui.button(cx, ids!(live_connect)).set_enabled(cx, connection.is_some());
        self.ui.button(cx, ids!(live_disconnect)).set_enabled(cx, active);
        self.ui.widget(cx, ids!(live_recording)).set_visible(cx, connection.is_some_and(|c| c.dataset.is_some()));
        self.ui.label(cx, ids!(monitor_title)).set_text(cx, if live || teleop { "Live · synchronized cameras and robot" } else { "Replay · shared episode and playback" });
    }

    fn hide_monitor(&mut self, cx: &mut Cx) {
        self.monitor_open = false;
        self.ui
            .window(cx, ids!(replay_window))
            .set_visible(cx, false);
    }

    fn save_session(&self) {
        if std::env::args().any(|a| a == "--demo" || a == "--live-socket") {
            return;
        }
        if let Some(path) = preferences::path() {
            let mut state =
                preferences::Session::snapshot(&*self.backend, frame::light_mode() < 0.5);
            state.sidebar_width = self.sidebar_width;
            state.language = self.language;
            if let Err(error) = preferences::save(&path, &state) {
                ::log::warn!("Could not save UI preferences: {}", error.kind());
            }
        }
    }
    /// 底栏现在真正带的 `light` 值——读 draw 实例，不是 `strip_theme` 缓存。
    ///
    /// `None` 表示这一条还没挂载，或它的 `draw_bg` 没声明 `light`：那时没有可
    /// 校正的东西，不该去写（写一个不存在的实例只会在脚本 VM 里报错）。
    fn strip_light_applied(&mut self, cx: &mut Cx) -> Option<f64> {
        let strip = self.ui.widget(cx, ids!(node_strip));
        if strip.is_empty() {
            return None;
        }
        let view = strip.borrow::<View>()?;
        frame::read_light(cx, &view.draw_bg)
    }
    /// 底部状态条：折叠一行说清现状，展开看运行、节点与最近日志。
    ///
    /// 返回「这次真的改了屏上的字」。调用方据此决定要不要 `redraw`：数据在
    /// 后台线程里更新，没人替我们申请重绘。
    fn sync_strip(&mut self, cx: &mut Cx) -> bool {
        // 别人（独立详情面板）已经连上的链路，状态条也显示：用户不必在两个地方
        // 各连一次。这里只是旁观，不会把那条连接钉住，所以详情面板点「断开」时
        // 连接真的会断。
        if !self.strip.visible() {
            self.strip.adopt_open();
        }
        self.strip.sync();
        // **始终**画这一条。它是用户唯一的入口：新启动、还没连板时也得看得见
        // 「未连接」，否则入口只存在于独立详情页，业务页上根本发现不了它。
        // 本函数每秒被调十次，只在真藏起来时才写，免掉一次脚本调用。
        let mut node_strip = self.ui.widget(cx, ids!(node_strip));
        if !node_strip.visible() {
            node_strip.set_visible(cx, true);
        }

        let light = frame::light_mode();
        // 主题变化本身也算「这一条要重画」：`apply_light` 只改绘制参数，不改任何
        // 文字，下面的 model 比较看不出来。
        //
        // 但只比「上次写了哪个值」不够。`sync_appearance` 在换主题那一帧重装样式表，
        // 重装会把 `light` 实例打回 DSL 的默认值（`instance(0.0)`，也就是深色）。
        // `sync` 里给顶栏和侧栏的 `apply_light` 每帧都跑，所以它们下一帧自己就修好
        // 了，眼睛看不到；这一条只在换主题那一帧写一次，被抹掉之后 `strip_theme`
        // 已经等于目标值，再也不会重写——底栏就永久停在深色，直到下次换主题再被抹
        // 一次。实测正是：初始浅色正常、深色正常、切回浅色后一直是 (26,26,30)。
        //
        // 所以比的是控件现在**真正画出来的**值。
        let applied = self.strip_light_applied(cx);
        let drifted = frame::light_needs_apply(applied, light);
        let toggled = self.strip_theme != Some(light);
        let theme_changed = toggled || drifted;
        if theme_changed {
            self.strip_theme = Some(light);
            // 给宿主留一行可核对的日志：主题目标值、写之前控件实际的实例值、
            // 以及这次是「换主题」还是「被重装抹掉了」。正常换一次主题只应出现
            // 一到两行；如果每帧都在刷，说明有别的路径在持续重装样式表。
            ::log::info!(
                "strip theme: light={light} applied_before={applied:?} \
                 toggled={toggled} drifted={drifted} -> rewrite"
            );
            frame::apply_light(
                cx,
                &self.ui,
                &[
                    (ids!(node_strip), frame::Themed::Bg),
                    (ids!(node_strip.strip_failure), frame::Themed::Text),
                    (ids!(node_strip.strip_note), frame::Themed::Text),
                    (ids!(node_strip.strip_head.strip_title), frame::Themed::Text),
                    (ids!(node_strip.strip_head.strip_badge), frame::Themed::Text),
                    (ids!(node_strip.strip_head.strip_device), frame::Themed::Text),
                    (ids!(node_strip.strip_head.strip_run), frame::Themed::Text),
                    (ids!(node_strip.strip_head.strip_summary), frame::Themed::Text),
                    (ids!(node_strip.strip_body.strip_picker.strip_overflow), frame::Themed::Text),
                    (ids!(node_strip.strip_body.strip_nodes), frame::Themed::Text),
                    (ids!(node_strip.strip_body.strip_logs), frame::Themed::Text),
                    (ids!(node_strip.strip_head.strip_toggle), frame::Themed::Both),
                    (ids!(node_strip.strip_body.strip_actions.strip_connect), frame::Themed::Both),
                    (ids!(node_strip.strip_body.strip_actions.strip_stop), frame::Themed::Both),
                    (ids!(node_strip.strip_body.strip_actions.strip_details), frame::Themed::Both),
                    // 地址框是项目的 `WorkflowInput`：它只声明了 `draw_bg.light`，
                    // 因此只推 Bg。少了这一条，亮色下就是这个面板唯一的深底黑字。
                    (ids!(node_strip.strip_body.strip_actions.strip_addr), frame::Themed::Bg),
                    (ids!(node_strip.strip_body.strip_picker.strip_pick_0), frame::Themed::Both),
                    (ids!(node_strip.strip_body.strip_picker.strip_pick_1), frame::Themed::Both),
                    (ids!(node_strip.strip_body.strip_picker.strip_pick_2), frame::Themed::Both),
                    (ids!(node_strip.strip_body.strip_picker.strip_pick_3), frame::Themed::Both),
                ],
                light,
            );
        }

        // 地址框预填：整条会话只填一次，且只在它是空的时候。绝不覆盖用户正在
        // 敲的字，也不在他清空之后又把旧地址塞回去。
        if !self.strip_addr_seeded {
            if let Some(address) = self.strip.address() {
                let empty = self
                    .ui
                    .text_input(cx, ids!(node_strip.strip_body.strip_actions.strip_addr))
                    .text()
                    .is_empty();
                if empty {
                    self.ui
                        .text_input(cx, ids!(node_strip.strip_body.strip_actions.strip_addr))
                        .set_text(cx, &address);
                }
                self.strip_addr_seeded = true;
            }
        }

        let model = self.strip.model_with(self.strip_view, self.strip.error());
        // 模型没变、语言也没变，才跳过：`set_text` 会触发布局，每帧重写等于每帧
        // 重排一次；但切语言时必须重写，否则这一条会停在旧语言上。
        if self.strip_drawn.as_ref() == Some(&model) && self.strip_lang == Some(self.language) {
            // 文字没变也可能要重画：主题刚换过。此时一个 label 都不必重写，
            // 但必须请一次重绘，让新底色真的画出来。
            return theme_changed;
        }
        self.strip_drawn = Some(model.clone());
        self.strip_lang = Some(self.language);

        // 观测数据（节点行、日志行、设备名、运行名、地址）一律原样写；只有界面
        // 措辞过词典。词典认不出的句子原样返回，所以这里给整段也行——代价只是
        // 那句保持英文，不会变成半句中文。
        let language = self.language;
        let write = |cx: &mut Cx, path: &[LiveId], text: &str| {
            self.ui
                .label(cx, path)
                .set_text(cx, &i18n::text(language, text));
        };
        write(cx, ids!(node_strip.strip_head.strip_badge), &model.badge);
        write(cx, ids!(node_strip.strip_head.strip_device), &model.device);
        write(cx, ids!(node_strip.strip_head.strip_run), &model.run_label);
        write(cx, ids!(node_strip.strip_head.strip_summary), &model.summary);
        write(
            cx,
            ids!(node_strip.strip_body.strip_picker.strip_overflow),
            model.picker_overflow.as_deref().unwrap_or(""),
        );
        // 展开/收起是界面文字，不是观测数据：这里自己过一遍词典，否则 `localize`
        // 把它译成中文、下一次模型变化又写回英文，按钮会在两种语言间跳。
        self.ui
            .button(cx, ids!(node_strip.strip_head.strip_toggle))
            .set_text(cx, &i18n::text(self.language, self.strip_view.toggle_label()));

        // 故障就地一行，不抢焦点、不遮挡主画面；链路自己的说明另起一行。
        let failure = self.ui.label(cx, ids!(node_strip.strip_failure));
        failure.set_visible(cx, model.failure.is_some());
        failure.set_text(
            cx,
            &i18n::text(language, model.failure.as_deref().unwrap_or("")),
        );
        write(
            cx,
            ids!(node_strip.strip_note),
            model.note.as_deref().unwrap_or(""),
        );

        // 展开区：没展开就整块收起，不占高度。
        self.ui
            .widget(cx, ids!(node_strip.strip_body))
            .set_visible(cx, self.strip_view.is_expanded());

        let picker: [&[LiveId]; MAX_PICKER_SLOTS] = [
            ids!(node_strip.strip_body.strip_picker.strip_pick_0),
            ids!(node_strip.strip_body.strip_picker.strip_pick_1),
            ids!(node_strip.strip_body.strip_picker.strip_pick_2),
            ids!(node_strip.strip_body.strip_picker.strip_pick_3),
        ];
        // 板名与运行共用这四格：同一时刻只会有一种。板还没定时没有任何运行可
        // 选，所以两边不会打架。
        let boards_only = !model.boards.is_empty();
        for (index, path) in picker.iter().enumerate() {
            let mut button = self.ui.widget(cx, path);
            if boards_only {
                match model.boards.get(index) {
                    Some(board) => {
                        button.set_visible(cx, true);
                        button.set_text(cx, &format!("· {board}"));
                    }
                    None => button.set_visible(cx, false),
                }
                continue;
            }
            let slot = model.picker.get(index);
            button.set_visible(cx, slot.is_some());
            if let Some(slot) = slot {
                // 标记跟着数据走：选中的 `▶`、有失败的 `▲`。两者可以同时出现。
                let mark = match (slot.selected, slot.failed) {
                    (true, true) => "▶ ▲",
                    (true, false) => "▶",
                    (false, true) => "▲",
                    (false, false) => "·",
                };
                button.set_text(cx, &format!("{mark} {}", slot.label));
            }
        }

        let nodes = match (&model.nodes_empty, model.nodes.is_empty()) {
            (Some(empty), true) => i18n::text(language, empty),
            // 节点行一半是观测数据、一半是界面措辞：`● f071_sink · Failed · exit 1`
            // 里节点名、退出码原样，`Failed` / `unknown` / `events` 要跟着界面语言走。
            // 逐行过词典——词典只吃下整行模板（参数按不透明处理），节点名不会被翻，
            // 也拼不出半句中文；认不出的行原样返回。
            _ => model
                .nodes
                .iter()
                .map(|line| i18n::text(language, line))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        // 日志行整块是板的原文，一个字都不翻。
        self.ui
            .label(cx, ids!(node_strip.strip_body.strip_nodes))
            .set_text(cx, &nodes);
        let logs = match (&model.logs_empty, model.logs.is_empty()) {
            (Some(empty), true) => i18n::text(language, empty),
            _ => model.logs.join("\n"),
        };
        self.ui
            .label(cx, ids!(node_strip.strip_body.strip_logs))
            .set_text(cx, &logs);
        true
    }

    /// Repaint every screen from the current backend snapshot.
    fn sync(&mut self, cx: &mut Cx) {
        self.ui
            .label(cx, ids!(main_window.body.workspace.page_header.status))
            .set_text(
                cx,
                self.display_status(),
            );
        self.ui
            .widget(cx, ids!(hub_form))
            .set_visible(cx, self.hub_upload.is_some());
        if self.started {
            self.save_session();
        }
        let light = frame::light_mode();
        // A JIT reapply can retain the previous globe's loaded SVG.
        if let Some(mut button) = self.ui.widget(cx, ids!(language_toggle)).borrow_mut::<Button>() {
            button.draw_icon.svg = None;
            button.draw_icon.svg_doc = None;
        }
        self.ui.button(cx, ids!(language_toggle)).set_text(cx, match self.language {
            Language::English => "EN",
            Language::Chinese => "CN",
        });
        dorobot_ux::sync_appearance(cx, light > 0.5);
        self.ui.button(cx, ids!(appearance)).set_text(
            cx,
            if light > 0.5 {
                "Light appearance"
            } else {
                "Dark appearance"
            },
        );
        self.sync_workspace_navigation(cx);
        self.sync_flow_bar(cx);
        frame::theme_chrome(cx, &self.ui, light);
        frame::apply_light(
            cx,
            &self.ui,
            &[
                (ids!(appearance), frame::Themed::Both),
                (ids!(language_toggle), frame::Themed::Both),
                (ids!(setup_card), frame::Themed::Bg),
                (ids!(setup_rescan), frame::Themed::Both),
                (ids!(setup_replay), frame::Themed::Both),
                (ids!(live_connect), frame::Themed::Both),
                (ids!(live_disconnect), frame::Themed::Both),
                (ids!(live_recording), frame::Themed::Both),
                (ids!(gamepad_setup), frame::Themed::Both),
            ],
            light,
        );

        if let Some(mut sidebar) = self.ui.widget(cx, ids!(sidebar)).borrow_mut::<View>() {
            sidebar.walk.width = Size::Fixed(self.sidebar_width);
        }
        self.sync_live_controls(cx);

        self.ui
            .library_screen(cx, ids!(page_library))
            .sync(cx, self.backend.library());


        self.ui
            .play_screen(cx, ids!(page_play))
            .sync(cx, self.backend.playback());
        if matches!(self.backend.screen(), Screen::Live | Screen::Record) && self.backend.playback().live.is_some() {
            self.ui.play_screen(cx, ids!(hardware_teleop)).sync(cx, self.backend.playback());
        }
        self.ui
            .eval_screen(cx, ids!(page_eval))
            .sync(cx, self.backend.eval());

        if self.monitor_open {
            self.ui
                .play_screen(cx, ids!(monitor_play))
                .sync(cx, self.backend.playback());
        }
        // 底部状态条不属于任何页面：它在 `pages` 之外，所以每帧都同步一次，
        // 切页面时它的连接与选中运行原地不动。
        if self.sync_strip(cx) {
            self.ui.redraw(cx);
        }
        // Overlay flow: exactly one page is visible at a time.
        let screen = self.backend.screen();
        let nexus_record = self.nexus_record();
        let setup = match screen {
            Screen::Record if nexus_record => false,
            Screen::Record => if self.backend.workflow().simulation { !self.backend.workflow().active } else { self.backend.record().profile_label.is_empty() || self.backend.hardware().nano.is_some() },
            Screen::Hardware => false,
            Screen::Live => !self.external_stream && self.backend.hardware().nano.is_none() && !self.backend.live_connection().is_some_and(|c|c.phase.active()),
            Screen::Eval => self.backend.eval().checkpoint.is_empty(),
            Screen::Play => self.backend.playback().episodes.is_empty(),
            _ => false,
        };
        self.ui.widget(cx, ids!(setup_page)).set_visible(cx, setup);
        if setup {
            let live_empty = screen == Screen::Live;
            let simulation_empty = screen == Screen::Record && self.backend.workflow().simulation;
            let nano_record = screen == Screen::Record && self.backend.hardware().nano.is_some();
            let evaluating = screen == Screen::Eval;
            let no_recordings = screen == Screen::Play;
            self.ui.button(cx, ids!(setup_replay)).set_text(
                cx,
                if no_recordings {
                    "Open library"
                } else {
                    "Open replay"
                },
            );
            self.ui.label(cx, ids!(setup_title)).set_text(
                cx,
                if live_empty { "No live session running" } else if simulation_empty { "Start a simulation to record" } else if nano_record { "Recording unavailable for the Nano base driver" } else if no_recordings {
                    "Choose a recording to replay"
                } else if evaluating {
                    "No rollout running"
                } else {
                    "Connect a robot to get started"
                },
            );
            self.ui.label(cx, ids!(setup_description)).set_text(cx, if live_empty { "Start a simulation or connect your robot in Robot setup." } else if simulation_empty { "Start Nano in Robot setup, then record its cameras and motion." } else if nano_record { "This driver supports the base only. Use Simulation to capture Nano’s cameras and arms." } else if no_recordings {
                "Choose a dataset from Library."
            } else if evaluating {
                "No policy runner connected. Recorded motion is available in Replay."
            } else {
                "Choose a rig profile, then check connections before recording. No hardware is connected."
            });
            self.ui
                .widget(cx, ids!(setup_rig))
                .set_visible(cx, !evaluating && !no_recordings);
            self.ui
                .widget(cx, ids!(setup_rescan))
                .set_visible(cx, !evaluating && !no_recordings && !simulation_empty && !nano_record && !live_empty);
        }
        for (path, s) in [
            (ids!(page_library) as &[LiveId], Screen::Library),
            (ids!(page_hardware), Screen::Hardware),
            (ids!(page_record), Screen::Record),
            (ids!(page_play), Screen::Play),
            (ids!(page_eval), Screen::Eval),
        ] {
            self.ui.widget(cx, path).set_visible(cx, s == screen || (s == Screen::Play && screen == Screen::Live));
        }
        if screen == Screen::Record && !nexus_record && (self.backend.workflow().simulation || self.backend.hardware().nano.is_some()) { self.ui.widget(cx, ids!(page_record)).set_visible(cx,false); }
        let teleop = (screen == Screen::Live || (screen == Screen::Record && !nexus_record)) && self.backend.playback().live.is_some();
        self.ui.widget(cx, ids!(hardware_teleop)).set_visible(cx, teleop);
        if teleop { self.ui.widget(cx, ids!(page_play)).set_visible(cx, false); self.ui.widget(cx, ids!(page_record)).set_visible(cx, false); }
        if setup && screen == Screen::Live { self.ui.widget(cx, ids!(page_play)).set_visible(cx,false); self.ui.widget(cx, ids!(hardware_teleop)).set_visible(cx,false); }
        if self.backend.hardware().nano.is_some() && screen == Screen::Live {
            self.ui.widget(cx, ids!(page_hardware)).set_visible(cx,true);
            self.ui.widget(cx, ids!(page_play)).set_visible(cx,false);
            self.ui.widget(cx, ids!(hardware_teleop)).set_visible(cx,false);
        }
        if self.plugins.selected().is_some() {
            for path in [ids!(page_library) as &[LiveId], ids!(page_play), ids!(page_eval), ids!(setup_page), ids!(workflow), ids!(help_toggle), ids!(live_bar), ids!(gamepad_help)] {
                self.ui.widget(cx, path).set_visible(cx, false);
            }
        }
        self.sync_plugins(cx);
        self.localize(cx);
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::*;

    fn app_with_disabled_control() -> App {
        let backend = Box::new(MockBackend::new());
        let mut plugins = dorobot_flex::plugins::builtin_plugins();
        plugins.set_enabled("dorobot.control", false, &*backend).unwrap();
        App {
            ui: WidgetRef::default(), language: Language::English, localizer: Localizer::default(),
            backend, plugins, started: false, rig_editing: false, external_stream: false,
            workflow_help: false, workflow_more: false, playback_timer: Timer::default(),
            last_tick: None, last_refresh: None, hub_upload: None, folder_request: None,
            monitor_open: false, sidebar_width: 196.0, resizing_sidebar: false, data_screen: Screen::Play,
            // 产品路径靠 `#[rust(..)]` 的默认值构造，测试这里是字面量，必须逐个写明；
            // 否则 `--tests` 构建缺字段，而 `--bin` 构建照样通过。
            strip: StripSession::new(), strip_view: StripView::Collapsed,
            strip_drawn: None, strip_theme: None, strip_addr_seeded: false, strip_lang: None,
            flow_track: WorkflowTrack::Sim, flow_drawn: None, live_controls_drawn: None,
            wayland_ascii: WaylandAsciiFallback::default(),
        }
    }

    #[test]
    fn wayland_ascii_fallback_flushes_english_keys_without_double_typing_ime() {
        let mut fb = WaylandAsciiFallback::default();
        let t0 = std::time::Instant::now();
        let key = |code, shift| KeyEvent {
            key_code: code,
            is_repeat: false,
            modifiers: KeyModifiers { shift, ..Default::default() },
            time: 0.0,
        };
        // Typing "G1" quickly flushes 'G' on next KeyDown and '1' on KeyUp.
        assert_eq!(fb.on_key_down(&key(KeyCode::Shift, true), t0), None);
        assert_eq!(fb.on_key_down(&key(KeyCode::KeyG, true), t0), None);
        assert_eq!(fb.on_key_up(&key(KeyCode::Shift, false)), None);
        assert_eq!(fb.on_key_down(&key(KeyCode::Key1, false), t0), Some('G'));
        assert_eq!(fb.on_key_up(&key(KeyCode::Key1, false)), Some('1'));
        assert_eq!(fb.on_key_up(&key(KeyCode::Key1, false)), None);

        // CapsLock toggles uppercase letters without shifting digits.
        assert_eq!(fb.on_key_down(&key(KeyCode::Capslock, false), t0), None);
        assert_eq!(fb.on_key_down(&key(KeyCode::KeyA, false), t0), None);
        assert_eq!(fb.on_key_up(&key(KeyCode::KeyA, false)), Some('A'));
        assert_eq!(fb.on_key_down(&key(KeyCode::Key1, false), t0), None);
        assert_eq!(fb.on_key_up(&key(KeyCode::Key1, false)), Some('1'));
        assert_eq!(fb.on_key_down(&key(KeyCode::Capslock, false), t0), None);

        // If a real Event::TextInput arrives (e.g. IME commit or X11/macOS), pending char is cancelled.
        assert_eq!(fb.on_key_down(&key(KeyCode::KeyA, false), t0), None);
        fb.on_text_input();
        assert_eq!(fb.on_key_up(&key(KeyCode::KeyA, false)), None);

        // Control shortcuts never enqueue characters.
        let ctrl_c = KeyEvent {
            key_code: KeyCode::KeyC,
            is_repeat: false,
            modifiers: KeyModifiers { control: true, ..Default::default() },
            time: 0.0,
        };
        assert_eq!(fb.on_key_down(&ctrl_c, t0), None);
        assert_eq!(fb.on_key_up(&ctrl_c), None);
    }

    #[test]
    fn disabled_plugin_navigation_returns_to_the_recent_data_page() {
        let mut app = app_with_disabled_control();
        app.navigate(Screen::Live);
        assert_eq!(app.backend.screen(), Screen::Play);
    }

    #[test]
    fn disabled_plugin_current_screen_is_replaced_before_syncing_navigation() {
        let mut app = app_with_disabled_control();
        app.backend.dispatch(Intent::Navigate(Screen::Hardware));
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            let value = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{
                    data_workspace := mod.widgets.ux.QuietButton{}
                    page_title := Label{}
                    workspace_tabs := View{
                        plugin_tabs := View{}
                        data_tabs := View{
                            tab_library := mod.widgets.ux.WorkspaceTab{}
                            tab_play := mod.widgets.ux.WorkspaceTab{}
                            tab_eval := mod.widgets.ux.WorkspaceTab{}
                        }
                    }
                }
            });
            app.ui = WidgetRef::script_from_value(vm, value);
        });
        app.sync_workspace_navigation(&mut cx);
        assert_eq!(app.backend.screen(), Screen::Play);
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn dual_workflow_bar_syncs_sim_and_real_without_vm_errors() {
        let backend = Box::new(MockBackend::new());
        let plugins = dorobot_flex::plugins::builtin_plugins();
        let mut app = App {
            ui: WidgetRef::default(), language: Language::Chinese, localizer: Localizer::default(),
            backend, plugins, started: false, rig_editing: false, external_stream: false,
            workflow_help: false, workflow_more: false, playback_timer: Timer::default(),
            last_tick: None, last_refresh: None, hub_upload: None, folder_request: None,
            monitor_open: false, sidebar_width: 196.0, resizing_sidebar: false, data_screen: Screen::Library,
            strip: StripSession::new(), strip_view: StripView::Collapsed,
            strip_drawn: None, strip_theme: None, strip_addr_seeded: false, strip_lang: None,
            flow_track: WorkflowTrack::Sim, flow_drawn: None, live_controls_drawn: None,
            wayland_ascii: WaylandAsciiFallback::default(),
        };
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            let value = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{
                    flow_bar := View{
                        show_bg: true
                        draw_bg +: { light: instance(0.0) mode: instance(0.0) }
                        flow_prefix := Label{ draw_text +: { light: instance(0.0) mode: instance(0.0) } }
                        flow_mode_sim := mod.widgets.ux.ToolButton{ draw_bg +: { accent: instance(0.0) } }
                        flow_mode_real := mod.widgets.ux.ToolButton{ draw_bg +: { accent: instance(1.0) } }
                        flow_divider := View{ show_bg: true draw_bg +: { light: instance(0.0) } }
                        flow_step_0 := mod.widgets.ux.ToolButton{ draw_bg +: { accent: instance(0.0) done: instance(0.0) } draw_text +: { accent: instance(0.0) } }
                        flow_arrow_0 := Label{ draw_text +: { light: instance(0.0) } }
                        flow_step_1 := mod.widgets.ux.ToolButton{ draw_bg +: { accent: instance(0.0) done: instance(0.0) } draw_text +: { accent: instance(0.0) } }
                        flow_arrow_1 := Label{ draw_text +: { light: instance(0.0) } }
                        flow_step_2 := mod.widgets.ux.ToolButton{ draw_bg +: { accent: instance(0.0) done: instance(0.0) } draw_text +: { accent: instance(0.0) } }
                        flow_arrow_2 := Label{ draw_text +: { light: instance(0.0) } }
                        flow_step_3 := mod.widgets.ux.ToolButton{ draw_bg +: { accent: instance(0.0) done: instance(0.0) } draw_text +: { accent: instance(0.0) } }
                        flow_badge := View{
                            show_bg: true
                            draw_bg +: { light: instance(0.0) mode: instance(0.0) }
                            flow_badge_text := Label{ draw_text +: { light: instance(0.0) mode: instance(0.0) } }
                        }
                    }
                }
            });
            app.ui = WidgetRef::script_from_value(vm, value);
        });

        // Switch to REAL Step 1 (Rig Setup) and verify simulation=false + Chinese REAL badge.
        app.flow_track = WorkflowTrack::Real;
        app.activate_workflow_target(WorkflowTrack::Real.steps()[0].target);
        app.sync_flow_bar(&mut cx);
        assert_eq!(app.flow_track, WorkflowTrack::Real);
        assert_eq!(app.backend.screen(), Screen::Hardware);
        assert!(!app.backend.workflow().simulation);
        assert_eq!(app.ui.label(&cx, ids!(flow_bar.flow_prefix)).text(), "操作引导");
        assert!(app.ui.label(&cx, ids!(flow_bar.flow_badge.flow_badge_text)).text().contains("真机模式 · 第 1/4 步"));

        // Switch to SIM Step 2 (Training Lab) in English and verify SIM badge.
        app.language = Language::English;
        app.flow_track = WorkflowTrack::Sim;
        app.activate_workflow_target(WorkflowTrack::Sim.steps()[1].target);
        app.sync_flow_bar(&mut cx);
        assert_eq!(app.flow_track, WorkflowTrack::Sim);
        assert_eq!(app.plugins.selected(), Some("robotics_training_lab"));
        assert_eq!(app.ui.label(&cx, ids!(flow_bar.flow_prefix)).text(), "Guide");
        assert!(app.ui.label(&cx, ids!(flow_bar.flow_badge.flow_badge_text)).text().contains("SIM · Step 2/4"));

        // Re-sync REAL badge under light appearance (`light=1.0`) as well and assert shared tokens.
        frame::set_light_mode(1.0);
        app.flow_track = WorkflowTrack::Real;
        app.activate_workflow_target(WorkflowTrack::Real.steps()[0].target);
        app.sync_flow_bar(&mut cx);
        frame::set_light_mode(0.0);

        let flex_src = include_str!("dorobot-flex.rs");
        let (prod_src, _) = flex_src.split_once("#[cfg(test)]").unwrap_or((flex_src, ""));
        assert!(
            !prod_src.contains("#xC97A00"),
            "low-contrast dark amber must not reappear in production UI"
        );
        for token in [
            "mod.widgets.nx.REAL_ACTIVE_BG_D",
            "mod.widgets.nx.REAL_ACTIVE_BG_L",
            "mod.widgets.nx.REAL_BG_D",
            "mod.widgets.nx.REAL_BG_L",
            "mod.widgets.nx.REAL_EDGE_D",
            "mod.widgets.nx.REAL_EDGE_L",
            "mod.widgets.nx.REAL_FG_D",
            "mod.widgets.nx.REAL_FG_L",
            "mod.widgets.nx.SIM_ACTIVE_BG_D",
            "mod.widgets.nx.SIM_ACTIVE_BG_L",
            "mod.widgets.nx.SIM_BG_D",
            "mod.widgets.nx.SIM_BG_L",
            "mod.widgets.nx.SIM_EDGE_D",
            "mod.widgets.nx.SIM_EDGE_L",
        ] {
            assert!(
                prod_src.contains(token),
                "dorobot-flex production DSL missing token {token}"
            );
        }

        cx.with_vm(|vm| {
            let hot = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{ estop := mod.widgets.nx.HotBtn{ text: "E-STOP" } }
            });
            let _ = WidgetRef::script_from_value(vm, hot);
            assert!(vm.take_errors().is_empty());
        });
    }

    #[test]
    fn flow_buttons_wire_all_focus_and_mode_tokens_with_wcag_1411_contrast() {
        fn parse_dsl_rgb(prod: &str, name: &str) -> [f64; 3] {
            let prefix = format!("mod.widgets.nx.{name} = #x");
            let line = prod
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with(&prefix))
                .unwrap_or_else(|| panic!("missing DSL token {prefix}"));
            let hex = line[prefix.len()..].split_whitespace().next().unwrap_or("");
            let v = u32::from_str_radix(hex, 16).expect("valid 6-digit hex");
            [
                ((v >> 16) & 0xFF) as f64 / 255.0,
                ((v >> 8) & 0xFF) as f64 / 255.0,
                (v & 0xFF) as f64 / 255.0,
            ]
        }
        fn hex(v: u32) -> [f64; 3] {
            [
                ((v >> 16) & 0xFF) as f64 / 255.0,
                ((v >> 8) & 0xFF) as f64 / 255.0,
                (v & 0xFF) as f64 / 255.0,
            ]
        }
        fn mix_rgb(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
            [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
            ]
        }
        fn lum(c: [f64; 3]) -> f64 {
            fn lin(x: f64) -> f64 {
                if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            }
            0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
        }
        fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
            let (la, lb) = (lum(a), lum(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }

        let flex_src = include_str!("dorobot-flex.rs");
        let (flex_prod, _) = flex_src
            .split_once("#[cfg(test)]")
            .expect("flex test marker");
        let tokens_src = include_str!("../../../crates/dorobot-ux/src/tokens.rs");
        let (tokens_prod, _) = tokens_src
            .split_once("#[cfg(test)]")
            .expect("tokens test marker");

        for sym in [
            "mod.widgets.nx.REAL_ACTIVE_BG_D",
            "mod.widgets.nx.REAL_ACTIVE_BG_L",
            "mod.widgets.nx.REAL_BG_D",
            "mod.widgets.nx.REAL_BG_L",
            "mod.widgets.nx.REAL_EDGE_D",
            "mod.widgets.nx.REAL_EDGE_L",
            "mod.widgets.nx.REAL_FG_D",
            "mod.widgets.nx.REAL_FG_L",
            "mod.widgets.nx.REAL_FOCUS_D",
            "mod.widgets.nx.REAL_FOCUS_L",
            "mod.widgets.nx.SIM_ACTIVE_BG_D",
            "mod.widgets.nx.SIM_ACTIVE_BG_L",
            "mod.widgets.nx.SIM_BG_D",
            "mod.widgets.nx.SIM_BG_L",
            "mod.widgets.nx.SIM_EDGE_D",
            "mod.widgets.nx.SIM_EDGE_L",
            "mod.widgets.nx.SIM_FOCUS_D",
            "mod.widgets.nx.SIM_FOCUS_L",
            "mod.widgets.nx.FOCUS_ACTIVE_D",
            "mod.widgets.nx.FOCUS_ACTIVE_L",
        ] {
            assert!(
                flex_prod.contains(sym),
                "dorobot-flex production DSL missing {sym}"
            );
        }

        let real_act_d = parse_dsl_rgb(tokens_prod, "REAL_ACTIVE_BG_D");
        let real_act_l = parse_dsl_rgb(tokens_prod, "REAL_ACTIVE_BG_L");
        let real_bg_d = parse_dsl_rgb(tokens_prod, "REAL_BG_D");
        let real_bg_l = parse_dsl_rgb(tokens_prod, "REAL_BG_L");
        let real_edge_d = parse_dsl_rgb(tokens_prod, "REAL_EDGE_D");
        let real_edge_l = parse_dsl_rgb(tokens_prod, "REAL_EDGE_L");
        let real_focus_d = parse_dsl_rgb(tokens_prod, "REAL_FOCUS_D");
        let real_focus_l = parse_dsl_rgb(tokens_prod, "REAL_FOCUS_L");
        let sim_act_d = parse_dsl_rgb(tokens_prod, "SIM_ACTIVE_BG_D");
        let sim_act_l = parse_dsl_rgb(tokens_prod, "SIM_ACTIVE_BG_L");
        let sim_edge_d = parse_dsl_rgb(tokens_prod, "SIM_EDGE_D");
        let sim_edge_l = parse_dsl_rgb(tokens_prod, "SIM_EDGE_L");
        let sim_focus_d = parse_dsl_rgb(tokens_prod, "SIM_FOCUS_D");
        let sim_focus_l = parse_dsl_rgb(tokens_prod, "SIM_FOCUS_L");
        let focus_active_d = parse_dsl_rgb(tokens_prod, "FOCUS_ACTIVE_D");
        let focus_active_l = parse_dsl_rgb(tokens_prod, "FOCUS_ACTIVE_L");

        let mut evaluated = 0usize;
        for (theme, light) in [("dark", 0.0f64), ("light", 1.0f64)] {
            let bar_bg = mix_rgb(hex(0x1C1C1E), hex(0xF5F5F7), light);
            let focus_on = mix_rgb(focus_active_d, focus_active_l, light);
            for (acc_name, acc) in [("SIM", 0.0f64), ("REAL", 1.0f64)] {
                let focus_idle = mix_rgb(
                    mix_rgb(sim_focus_d, sim_focus_l, light),
                    mix_rgb(real_focus_d, real_focus_l, light),
                    acc,
                );
                // FlowModeBtn states
                let m_idle = mix_rgb(hex(0x232730), hex(0xFFFFFF), light);
                let m_hov = mix_rgb(hex(0x2D3340), hex(0xF1F4F8), light);
                let m_edge_idle = mix_rgb(hex(0x3D4350), hex(0xCED6E0), light);
                let m_act = mix_rgb(
                    mix_rgb(sim_act_d, sim_act_l, light),
                    mix_rgb(real_act_d, real_act_l, light),
                    acc,
                );
                for on in [0.0f64, 1.0f64] {
                    for hov in [0.0f64, 1.0f64] {
                        let base = mix_rgb(mix_rgb(m_idle, m_hov, hov), m_act, on);
                        let edge = mix_rgb(m_edge_idle, m_act, on);
                        let fcol = mix_rgb(focus_idle, focus_on, on);
                        assert!(
                            contrast(fcol, base) >= 3.0
                                && contrast(fcol, bar_bg) >= 3.0
                                && contrast(fcol, edge) >= 3.0,
                            "FlowModeBtn WCAG 1.4.11 failure ({theme} {acc_name} on={on} hov={hov}): \
                            fill={:.2} bar={:.2} edge={:.2}",
                            contrast(fcol, base),
                            contrast(fcol, bar_bg),
                            contrast(fcol, edge)
                        );
                        evaluated += 1;
                    }
                }
                // FlowStepBtn states
                let s_idle = mix_rgb(hex(0x22262E), hex(0xFFFFFF), light);
                let s_edge_idle = mix_rgb(hex(0x373C48), hex(0xD4DBE5), light);
                let s_act_fill = mix_rgb(
                    mix_rgb(hex(0x193757), hex(0xD7E9FF), light),
                    mix_rgb(real_bg_d, real_bg_l, light),
                    acc,
                );
                let s_done_fill = mix_rgb(
                    mix_rgb(hex(0x1C2B3C), hex(0xEEF5FF), light),
                    mix_rgb(hex(0x2B2011), hex(0xFFF8EB), light),
                    acc,
                );
                let s_act_edge = mix_rgb(
                    mix_rgb(sim_edge_d, sim_edge_l, light),
                    mix_rgb(real_edge_d, real_edge_l, light),
                    acc,
                );
                for on in [0.0f64, 1.0f64] {
                    for done in [0.0f64, 1.0f64] {
                        for hov in [0.0f64, 1.0f64] {
                            let base = mix_rgb(
                                mix_rgb(s_idle, s_done_fill, done),
                                s_act_fill,
                                on.max(hov * 0.45),
                            );
                            let edge = mix_rgb(s_edge_idle, s_act_edge, on.max(done * 0.35));
                            let fcol = mix_rgb(focus_idle, focus_on, on);
                            assert!(
                                contrast(fcol, base) >= 3.0
                                    && contrast(fcol, bar_bg) >= 3.0
                                    && contrast(fcol, edge) >= 3.0,
                                "FlowStepBtn WCAG 1.4.11 failure ({theme} {acc_name} on={on} done={done} hov={hov}): \
                                fill={:.2} bar={:.2} edge={:.2}",
                                contrast(fcol, base),
                                contrast(fcol, bar_bg),
                                contrast(fcol, edge)
                            );
                            evaluated += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(evaluated, 48);
    }

    #[test]
    fn live_controls_snapshot_distinguishes_connection_phases() {
        use dorobot_studio_core::api::live::ConnectionPhase;

        let base = LiveControlsSnapshot {
            selected_plugin: None,
            screen: Screen::Live,
            nexus_record: false,
            workflow: dorobot_studio_core::api::workflow::WorkflowState::default(),
            recording: false,
            has_last_take: false,
            profile_label: String::new(),
            record_saved: 0,
            has_nano: false,
            nano_active: false,
            has_live: false,
            live_task: String::new(),
            live_conn_phase: Some(ConnectionPhase::Connecting),
            live_conn_has_dataset: false,
            rig_editing: false,
            external_stream: true,
            workflow_help: false,
            workflow_more: false,
            language: Language::English,
            light_bits: 0.0_f64.to_bits(),
        };
        let streaming = LiveControlsSnapshot {
            live_conn_phase: Some(ConnectionPhase::Streaming),
            ..base.clone()
        };
        let failed = LiveControlsSnapshot {
            live_conn_phase: Some(ConnectionPhase::Error),
            ..base.clone()
        };
        assert_ne!(base, streaming);
        assert_ne!(base, failed);
        assert_ne!(streaming, failed);
    }
}

impl MatchEvent for App {
    fn handle_startup(&mut self, cx: &mut Cx) {
        self.plugins.mount(cx, &self.ui.widget(cx, ids!(pages))).expect("插件界面挂载失败");
        self.plugins.mount_toolbox(cx, &self.ui.widget(cx, ids!(plugin_tools))).expect("插件工具箱挂载失败");
        self.plugins.mount_tabs(cx, &self.ui.widget(cx, ids!(workspace_tabs.plugin_tabs))).expect("插件标签栏挂载失败");
        let args: Vec<String> = std::env::args().collect();
        self.external_stream = args.iter().any(|a| a == "--live-socket");
        let saved = if args.iter().any(|a| a == "--demo" || a == "--live-socket") {
            None
        } else {
            preferences::path().and_then(|p| preferences::load(&p))
        };
        self.language = args.iter().position(|a| a == "--language").and_then(|i| args.get(i + 1))
            .map(|value| Language::parse(value))
            .unwrap_or_else(|| saved.as_ref().map_or(Language::English, |s| s.language));
        if let Some(saved) = &saved {
            if saved.sidebar_width.is_finite() {
                self.sidebar_width = saved.sidebar_width.clamp(176.0, 320.0);
            }
            saved.restore(
                &mut *self.backend,
                !args.iter().any(|a| a == "--open" || a == "--dataset"),
            );
        }
        // Match the iOS sheet on first draw; --dark selects its dark appearance.
        frame::set_light_mode(
            if args.iter().any(|a| a == "--dark") || saved.as_ref().is_some_and(|s| s.dark) {
                0.0
            } else {
                1.0
            },
        );

        // Optional deep-link so the diff runner can shoot one screen per launch.
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--screen") {
            if let Some(name) = args.get(i + 1) {
                let target = match name.as_str() {
                    "record" => Some(Screen::Record),
                    "play" if args.iter().any(|a| a == "--live-socket") => Some(Screen::Live),
                    "play" => Some(Screen::Play),
                    "live" => Some(Screen::Live),
                    "hardware" => Some(Screen::Hardware),
                    "eval" => Some(Screen::Eval),
                    "library" => Some(Screen::Library),
                    _ => None,
                };
                if let Some(t) = target {
                    self.navigate(t);
                } else if let Some(panel) = match name.as_str() {
                    "aisle-task" => Some("aisle_task"),
                    "aisle-scene" => Some("aisle_scene"),
                    "aisle-run" => Some("aisle_run"),
                    "aisle-evidence" => Some("aisle_evidence"),
                    "nexus-setup" => Some("nexus_setup"),
                    "nexus-training" => Some("nexus_train"),
                    "nexus-inference" => Some("nexus_rollout"),
                    _ => None,
                } {
                    if let Err(error) = self.plugins.select(panel) { ::log::warn!("{error}"); }
                }
            }
        }
        // --light lets the visual-diff runner shoot both themes.
        if args.iter().any(|a| a == "--light") {
            frame::set_light_mode(1.0);
        }
        if let Some(connection) = self.backend.live_connection() {
            self.ui.text_input(cx, ids!(live_source)).set_text(cx, &connection.source);
        }
        let flow = self.backend.workflow();
        self.ui.text_input(cx, ids!(wf_task)).set_text(cx, &flow.task);
        self.ui.text_input(cx, ids!(wf_destination)).set_text(cx, &flow.destination);
        self.sync(cx);
        self.started = true;
        self.playback_timer = cx.start_interval(1.0 / PLAYBACK_TIMER_FPS);
    }

    fn handle_timer(&mut self, cx: &mut Cx, event: &TimerEvent) {
        if self.playback_timer.is_timer(event).is_none() {
            return;
        }
        let now = std::time::Instant::now();
        let dt = self
            .last_tick
            .replace(now)
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        let live_before=self.backend.playback().live.as_ref().map(|v|(v.sequence,v.connected,v.finished));
        let was_live=self.backend.playback().live.is_some();
        let screen_before = self.backend.screen();
        let nexus_record_before = self.nexus_record();
        let nexus_busy_before = self.backend.nexus().is_some_and(|state| state.busy);
        self.backend.poll();
        let nexus_finished = nexus_busy_before && !self.backend.nexus().is_some_and(|state| state.busy);
        if nexus_record_before && !self.nexus_record() && self.backend.screen() == Screen::Record
            && self.plugins.selected().is_none()
        {
            if let Err(error) = self.plugins.select("nexus_setup") { ::log::warn!("{error}"); }
        }
        if nexus_finished || screen_before != self.backend.screen() || nexus_record_before != self.nexus_record() {
            self.sync(cx);
        } else if self.plugins.wants_periodic_sync() {
            self.sync_periodic_plugins(cx);
        } else if matches!(
            self.plugins.selected(),
            Some("hardware_live_mirror" | "page_dora_cli")
        ) || self.plugins.wants_frame()
        {
            // The dora debug panel polls a background CLI worker and a stream
            // ring; timer-driven sync keeps Echo/Hz output and one-shot results
            // flowing without waiting for another UI event. `wants_frame` lets
            // background-subscribed plugins (like node_status) sync on demand.
            self.sync_plugins(cx);
        } else {
            let nexus_panel = match self.plugins.selected() {
                Some(panel @ ("aisle_task" | "aisle_scene" | "aisle_run" | "aisle_evidence" | "nexus_setup" | "nexus_train" | "nexus_rollout")) => Some(LiveId::from_str(panel)),
                None if self.backend.screen() == Screen::Record && self.nexus_record() => Some(live_id!(page_record)),
                _ => None,
            };
            if let Some(panel) = nexus_panel {
                self.sync_plugins(cx);
                if self.language == Language::Chinese {
                    let panel = self.ui.widget(cx, &[panel]);
                    self.localizer.apply_panel(cx, &panel, self.language);
                }
            }
        }
        let live_after=self.backend.playback().live.as_ref().map(|v|(v.sequence,v.connected,v.finished));
        if live_before!=live_after || (was_live && live_after.is_none()) {
            self.ui.play_screen(cx, ids!(page_play)).sync(cx, self.backend.playback());
            if matches!(self.backend.screen(), Screen::Live | Screen::Record) && self.backend.playback().live.is_some() {
                self.ui.play_screen(cx, ids!(hardware_teleop)).sync(cx, self.backend.playback());
            }
            if self.monitor_open { self.ui.play_screen(cx, ids!(monitor_play)).sync(cx, self.backend.playback()); }
            if was_live != live_after.is_some() { self.sync(cx); }
            self.ui.redraw(cx);
        }
        if self
            .last_refresh
            .is_none_or(|t| t.elapsed().as_millis() >= 100)
        {
            self.last_refresh = Some(now);
            // 状态条的数据来自后台线程，跟「哪一页在前台」无关。如果只在 `sync()`
            // 里刷新，它就只有切屏/切换 nexus 时才动一次——实测表现是遥操页连上
            // 板后一直停在 Connecting，切到数采页才突然变 LIVE。10 Hz 同步一次，
            // 只有内容真的变了才重绘。
            if self.sync_strip(cx) {
                self.ui.redraw(cx);
            }
            self.sync_live_controls(cx);
            self.ui.play_screen(cx, ids!(page_play)).adapt_layout(cx);
            if matches!(self.backend.screen(), Screen::Live | Screen::Record) && self.backend.playback().live.is_some() {
                self.ui.play_screen(cx, ids!(hardware_teleop)).adapt_layout(cx);
            }
            if self.monitor_open {
                self.ui.play_screen(cx, ids!(monitor_play)).adapt_layout(cx);
            }
            if std::env::var_os("DOROBOT_UX_REPORT").is_some() {
                self.localize(cx);
                let play = self.backend.playback();
                let robot_widget = self
                    .ui
                    .widget(cx, if matches!(self.backend.screen(), Screen::Live | Screen::Record) && play.live.is_some() { ids!(hardware_teleop.upper.grid.robot_panel.stage_3d) } else { ids!(page_play.upper.grid.robot_panel.stage_3d) });
                let robot_probe = robot_widget.borrow::<makepad_urdf_player::robot_view::RobotView>().map(|rv| {
                    let links: std::collections::BTreeMap<_,_> = rv.robot().map(|robot|
                        robot.links.iter().enumerate().filter(|(_,link)|
                            ["left_tool_mount", "right_tool_mount", "head_tilt"].contains(&link.name.as_str()))
                        .map(|(i,link)| (link.name.clone(),robot.link_transforms[i].to_cols_array())).collect()
                    ).unwrap_or_default();
                    serde_json::json!({"names":rv.movable_joint_names(), "base_transform":rv.robot().map(|robot| robot.base_pose.to_cols_array()), "camera_target":rv.camera_target(), "camera_distance":rv.view_distance(), "colors":rv.robot().map(|robot| robot.links.iter().map(|link| (link.name.clone(),link.color)).collect::<std::collections::BTreeMap<_,_>>()), "links":links, "scene_items":rv.external_counts().1, "scene_transforms":rv.external_items().iter().map(|i| i.transform).collect::<Vec<_>>()})
                });
                let hardware_widget = self.ui.widget(cx, ids!(page_hardware.content.robot_panel.content.mirror.viewport));
                let hardware_colors = hardware_widget.borrow::<makepad_urdf_player::robot_view::RobotView>().map(|rv| {
                    rv.robot().map(|robot| robot.links.iter().map(|link| (link.name.clone(), link.color)).collect::<std::collections::BTreeMap<_,_>>()).unwrap_or_default()
                });
                let signals = self.ui.play_screen(cx, ids!(page_play)).signal_probe(cx);
                let monitor_signals = self.ui.play_screen(cx, ids!(monitor_play)).signal_probe(cx);
                let mut probe = serde_json::json!({
                        "screen": self.backend.screen().label(), "dark": frame::light_mode() < 0.5,
                        "workflow": {"calibrated":self.backend.workflow().calibrated,"nano":self.backend.hardware().nano.as_ref().map(|n|serde_json::json!({"active":n.active,"mock":n.mock,"phase":n.phase,"acks":n.acks})),"simulation":self.backend.workflow().simulation,"active":self.backend.workflow().active,"ready":self.backend.workflow().ready,"phase":self.backend.workflow().phase,"frames":self.backend.workflow().frames,"saved":self.backend.workflow().saved,"dataset":self.backend.workflow().dataset,"detail":self.backend.workflow().detail},
                        "episode": play.selected, "replay_frame":play.frame_index(), "playing": play.is_playing, "time": play.current_time,
                        "recorded_joints": play.joints_now(),
                        "signals": signals,
                        "live":play.live.as_ref().map(|v|serde_json::json!({"sequence":v.sequence,"connected":v.connected,"finished":v.finished,"cameras":v.images.keys().collect::<Vec<_>>()})),
                        "connection":self.backend.live_connection().map(|c|serde_json::json!({"phase":c.phase.label(),"preview_fps":c.preview_fps,"frame_age_ms":c.frame_age_ms,"received_frames":c.received_frames,"recording_ready":c.dataset.is_some()})),
                        "base_pose":play.scene.as_ref().and_then(|s|s.frames.get(play.frame_index() as usize)).and_then(|f|f.base_pose.clone()),
                        "monitor_signals": monitor_signals,
                        "robot_probe": robot_probe,
                        "hardware_colors": hardware_colors,
                        "hardware_layout": self.ui.flex_panels(cx, ids!(page_hardware.content)).snapshot(),
                        "hardware_camera_layout": self.ui.flex_panels(cx, ids!(hardware_teleop.upper.grid)).snapshot(),
                        "control_model": self.ui.widget(cx, ids!(hardware_teleop.control_3d)).borrow::<makepad_urdf_player::robot_view::RobotView>().map(|v| serde_json::json!({"joints":v.joint_angles(),"highlights":v.control_highlights(),"angles":v.view_angles(),"distance":v.view_distance()})),
                        "hardware_joints_done": self.backend.hardware().joints_done(),
                        "nano_base": self.backend.hardware().nano.as_ref().map(|n| serde_json::json!({"active":n.active,"mock":n.mock,"phase":n.phase,"detail":n.detail,"command_ticks":n.command_ticks,"acks":n.acks})),
                        "hardware_joints_total": self.backend.hardware().joints.len(),
                        "hardware_steps": self.backend.hardware().steps.iter().map(|step| format!("{:?}", step.state)).collect::<Vec<_>>(),
                        "scene_objects": play.scene.as_ref().map(|s| s.objects.len()),
                        "viewer_joints": self.ui.robot_view(cx, ids!(page_play.upper.grid.robot_panel.stage_3d)).joint_angles(),
                        "speed": play.speed, "frames": play.stats.frames, "tag": play.selected.and_then(|id| play.episodes.iter().find(|e| e.index == id)).map(|e| format!("{:?}", e.tag)),
                        "monitor_open": self.monitor_open, "monitor_window": self.ui.window(cx, ids!(replay_window)).window_id().map(|w|w.id()),
                        "monitor_layout": self.ui.flex_panels(cx, ids!(monitor_play.upper.grid)).snapshot(),
                        "panel_layout": self.ui.flex_panels(cx, ids!(page_play.upper.grid)).snapshot(),
                        "recording": self.backend.record().recording, "saved": self.backend.record().saved, "discarded": self.backend.record().discarded,
                        "language": self.language.code(), "untranslated": self.localizer.untranslated(),
                        "folder_pending": self.folder_request.is_some(), "status": self.backend.status(), "hub_open": self.hub_upload.is_some(), "robot_animating": self.ui.robot_view(cx, ids!(page_play.stage_3d)).is_animating(), "signals_visible": self.ui.widget(cx, ids!(page_play.timeline.tl_body.lanes)).visible()});
                if self.plugins.selected() == Some("aisle_run") {
                    let camera = self.ui.widget(cx, ids!(aisle_run.camera));
                    probe["aisle_camera_label_draw_ns"] = serde_json::json!(camera
                        .borrow::<dorobot_flex::widgets::video_player::VideoPlayer>()
                        .and_then(|v| v.label_draw_ns()));
                }
                probe["aisle_panel"] = serde_json::json!(self.plugins.selected());
                probe["aisle_source_root"] = serde_json::json!(dorobot_flex::runtime::root().canonicalize().ok());
                probe["aisle"] = serde_json::json!(self.backend.aisle().map(|w|serde_json::json!({"robot":w.robot.name(),"busy":w.busy(),"worker_pid":w.worker_pid(),"workers_open":w.workers_open,"background_period_s":w.background_period_s,"observation_clock":w.observation_clock.name(),"fleet":w.fleet,"worker_observation":w.worker_observation,"status":w.status,"scene_joints":w.scene["joint_count"],"progress":w.progress,"controller":w.plan,"selected":w.selected,"live":w.live,"compliant":w.compliant,"impact":w.impact,"rgb_timing":w.rgb_timing.name(),"compact_visuals":w.compact_visuals,"target_motion":w.target_motion.name(),"onboard_context":w.onboard_context,"room_editor":w.room_editor,"show_device":w.show_device,"preflight":w.preflight,"show_evaluation":w.show_evaluation,"evaluation":w.evaluation,"failure_index":w.failure_index,"room_draft":w.room_draft_info,"room_draft_path":w.room_draft_path,"room_info":w.room_info,"room_path":w.room_path,"layout_seed":w.layout_seed,"revision":w.revision_index(),"controller_diff":w.controller_diff,"dataset":w.dataset,"room_baseline":w.room_baseline,"room_pair_note":w.room_pair_note,"transfer_comparison":w.transfer_comparison,"decision_observation":w.decision,"result":w.evidence})));
                if self.plugins.selected() == Some("aisle_scene") {
                    let view = self.ui.widget(cx, ids!(aisle_scene.robot));
                    probe["aisle_joint_highlights"] = serde_json::json!(
                        view.borrow::<makepad_urdf_player::robot_view::RobotView>()
                            .map(|robot| robot.control_highlights())
                    );
                }
                dorobot_flex::ux_probe::write(cx,&self.ui,probe,
                    &[
                        "page_record.body.right.session",
                        "page_record.body.right.session.ss_body.cues",
                        "page_record.body.left.cams.camera_empty",
                        "page_record.body.left.cams.camera_empty.detail",
                        "page_record.body.left.cams.cam_0.stage",
                        "page_record.body.left.cams.cam_0.stage.waiting",
                        "page_record.review",
                        "page_record.review.rv_body.no_thumbnails",
                        "page_library.left_col.grid.row_a.card_0",
                        "page_play.timeline.tl_body.tl.track_area",
                        "page_play.timeline.tl_body.controls.speed_btn",
                        "page_hardware.content.camera_a_panel.content.calib.joints.joint_0.readout",
                        "main_window.body.workspace.page_header.status",
                        "main_window.body.workspace.page_header.page_title",
                        "main_window.body.workspace.page_header",
                        "flow_bar",
                        "flow_bar.flow_mode_sim",
                        "flow_bar.flow_mode_real",
                        "flow_bar.flow_step_0",
                        "flow_bar.flow_step_1",
                        "flow_bar.flow_step_2",
                        "flow_bar.flow_step_3",
                        "flow_bar.flow_badge",
                        "flow_bar.flow_badge.flow_badge_text",
                        "page_play.toolbar",
                        "page_play.timeline",
                        "page_play.timeline.tl_head",
                        "workspace_tabs.plugin_tabs.plugin_tab_aisle_task", "workspace_tabs.plugin_tabs.plugin_tab_aisle_scene", "workspace_tabs.plugin_tabs.plugin_tab_aisle_run", "workspace_tabs.plugin_tabs.plugin_tab_aisle_evidence",
                        "aisle_task.nano", "aisle_task.g1", "aisle_task.instruction", "aisle_task.reference", "aisle_task.onboard", "aisle_task.author_inputs", "aisle_task.review_controller", "aisle_task.controller_changes", "aisle_task.diff_scroll", "aisle_task.codex", "aisle_task.octos", "aisle_task.older", "aisle_task.newer", "aisle_task.revise", "aisle_task.revise_codex", "aisle_scene.standard", "aisle_scene.compliant", "aisle_scene.level", "aisle_scene.impact", "aisle_scene.still", "aisle_scene.slide_pos", "aisle_scene.slide_neg", "aisle_scene.original_visuals", "aisle_scene.compact_visuals", "aisle_scene.on_time", "aisle_scene.late_rgb", "aisle_scene.frozen_rgb", "aisle_scene.layout0", "aisle_scene.layout1", "aisle_scene.layout2", "aisle_scene.seed_input", "aisle_scene.apply_seed", "aisle_scene.inspect", "aisle_scene.room_mode", "aisle_scene.robot_mode", "aisle_scene.survey_path", "aisle_scene.joint_card", "aisle_scene.joint_mode", "aisle_scene.joint_query", "aisle_scene.joint_count", "aisle_scene.joint_name", "aisle_scene.joint_detail", "aisle_scene.joint_previous", "aisle_scene.joint_next", "aisle_scene.room_detail", "aisle_scene.import_survey", "aisle_scene.photo_octos", "aisle_scene.photo_codex", "aisle_scene.apply_draft", "aisle_scene.discard_draft", "aisle_scene.geometry", "aisle_scene.save_geometry", "aisle_scene.survey_card", "aisle_scene.room_ambient", "aisle_scene.room_friction", "aisle_scene.save_environment", "aisle_scene.default_room", "aisle_run.camera_label", "aisle_run.local_run", "aisle_run.workers", "aisle_run.node", "aisle_run.connect", "aisle_run.refresh", "aisle_run.clock", "aisle_run.period", "aisle_run.sample_job", "aisle_run.queue_stream", "aisle_run.queue_background", "aisle_run.older_job", "aisle_run.newer_job", "aisle_run.cancel_job", "aisle_run.fetch_job", "aisle_run.start_run", "aisle_run.stop_run", "aisle_evidence.room_baseline", "aisle_evidence.room_details", "aisle_evidence.status", "aisle_evidence.summary_title", "aisle_evidence.detail", "aisle_evidence.verdict", "aisle_evidence.device_mode", "aisle_evidence.device_replay", "aisle_evidence.device_listen", "aisle_evidence.device_stop", "aisle_evidence.device_endpoint", "aisle_evidence.device_folder", "aisle_evidence.trial_mode", "aisle_evidence.evaluation_mode", "aisle_evidence.archive_path", "aisle_evidence.baseline_path", "aisle_evidence.compare_archives", "aisle_evidence.verify_archive", "aisle_evidence.earlier_failure", "aisle_evidence.later_failure", "aisle_evidence.previous", "aisle_evidence.next", "aisle_evidence.folder", "aisle_evidence.export", "aisle_evidence.replay", "aisle_evidence.decision_rgb", "aisle_evidence.previous_change", "aisle_evidence.current_change", "aisle_evidence.train_reach", "aisle_evidence.train_grasp",
                        "data_workspace", "plugin_tools", "plugin_tabs", "data_tabs",
                        "workspace_tabs.plugin_tabs.plugin_tab_page_hardware", "workspace_tabs.plugin_tabs.plugin_tab_hardware_teleop", "workspace_tabs.plugin_tabs.plugin_tab_page_record",
                        "workspace_tabs.data_tabs.tab_library", "workspace_tabs.data_tabs.tab_play", "workspace_tabs.data_tabs.tab_eval",
                        "appearance",
                        "language_toggle", "wf_task", "wf_destination",
                        "page_library.left_col.header.page_title", "page_library.left_col.grid.row_a.card_0.body.name",
                        "page_play.upper.side.side_body.task_t", "monitor_play.toolbar.panels_btn",
                        "sidebar",
                        "sidebar_resize",
                        "workflow", "source_row", "wf_rig_form", "wf_capture_fields", "wf_capture", "help_toggle", "wf_more", "wf_source", "capture_notice", "capture_return", "wf_edit", "wf_arm", "wf_nano", "wf_back", "wf_sim", "wf_real", "wf_start", "wf_stop", "wf_operate", "wf_rig", "wf_next", "wf_external", "wf_type", "wf_follower", "wf_leader", "wf_cameras", "wf_create", "wf_task", "wf_destination", "wf_browse", "wf_record", "wf_finish", "wf_save", "wf_discard", "wf_replay", "wf_guide", "wf_detail", "wf_count",
                        "setup_rig",
                        "setup_rescan",
                        "setup_replay",
                        "setup_page",
                        "page_play.timeline.tl_body.controls.frame_lbl",
                        "monitor_play.timeline.tl_body.controls.frame_lbl",
                        "new_window",
                        "close_monitor",
                        "monitor_play.panels_btn",
                        "monitor_play.layout_reset",
                        "monitor_play.play_btn",
                        "monitor_play.signals_btn",
                        "monitor_play.signal_prev",
                        "monitor_play.signal_next",
                        "monitor_play.upper.grid.robot_panel",
                        "monitor_play.upper.grid.error_panel",
                        "monitor_play.timeline.tl_body.controls.transport",
                        "panels_btn",
                        "panel_tools",
                        "robot_toggle",
                        "camera_a_toggle",
                        "camera_b_toggle",
                        "camera_c_toggle",
                        "error_toggle",
                        "layout_reset",
                        "layout_cycle",
                        "page_play.upper.grid",
                        "robot_panel",
                        "camera_a_panel",
                        "camera_b_panel",
                        "camera_c_panel",
                        "error_panel",
                        "stage_3d",
                        "stage_a",
                        "stage_b",
                        "stage_c",
                        "stage_plot",
                        "robot_panel.head",
                        "robot_panel.head.maximize",
                        "robot_panel.head.close",
                        "error_panel.head",
                        "error_panel.head.maximize",
                        "error_panel.head.close",
                        "camera_a_panel.head",
                        "camera_a_panel.head.maximize",
                        "camera_a_panel.head.close",
                        "camera_b_panel.head",
                        "camera_c_panel.head",
                        "camera_b_panel.head.maximize",
                        "camera_c_panel.head.maximize",
                        "camera_b_panel.head.close",
                        "camera_c_panel.head.close",
                        "page_hardware.content.camera_a_panel.content.calib.actions.btn_continue",
                        "page_hardware.content.camera_a_panel.content.calib.actions.btn_restart",
                        "page_hardware.hardware_reset",
                        "page_hardware.hardware_fit",
                        "page_hardware.stepper",
                        "page_hardware.layout_tools",
                        "page_hardware.content",
                        "page_hardware.content.robot_panel",
                        "page_hardware.content.robot_panel.head",
                        "page_hardware.content.robot_panel.head.maximize",
                        "page_hardware.content.robot_panel.head.close",
                        "page_hardware.content.robot_panel.content.mirror.viewport",
                        "page_hardware.content.camera_a_panel",
                        "page_hardware.content.camera_a_panel.head",
                        "page_hardware.content.camera_a_panel.head.maximize",
                        "page_hardware.content.camera_a_panel.head.close",
                        "page_hardware.content.camera_a_panel.content.calib.banner",
                        "page_hardware.content.camera_a_panel.content.calib.banner.ring",
                        "page_hardware.content.camera_a_panel.content.calib.banner.btext.instruction",
                        "page_hardware.content.camera_a_panel.content.calib.banner.btext.subline",
                        "page_hardware.content.camera_a_panel.content.calib.rows",
                        "page_hardware.content.camera_a_panel.content.calib.rows.joint_0.readout",
                        "page_hardware.content.camera_a_panel.content.calib.rows.joint_5.readout",
                        "page_hardware.stepper.step_0.dot",
                        "page_hardware.stepper.step_1.dot",
                        "page_hardware.stepper.step_2.dot",
                        "page_hardware.stepper.step_3.dot",
                        "page_hardware.stepper.step_4.dot",
                        "page_hardware.stepper.step_0.dot.num",
                        "page_hardware.stepper.step_1.dot.num",
                        "page_hardware.stepper.step_2.dot.num",
                        "page_hardware.stepper.step_3.dot.num",
                        "page_hardware.stepper.step_4.dot.num",
                        "page_eval.pbar.btn_stop",
                        "page_record.transport.btn_record",
                        "page_record.transport.btn_save",
                        "page_record.transport.btn_discard",
                        "page_record.transport.btn_rerecord",
                        "page_play.upper.side.side_body.btn_del",
                        "page_play.upper.side.side_body.btn_push",
                        "episodes_btn",
                        "details_btn",
                        "signals_btn",
                        "view_mode_btn",
                        "monitor_play.view_mode_btn",
                        "signal_prev",
                        "signal_next",
                        "page_play.timeline.tl_body.lanes.content.lane_0",
                        "page_play.timeline.tl_body.lanes.content.lane_5",
                        "page_play.upper.tree.tree_body.row_0",
                        "page_play.upper.tree.tree_body.row_1",
                        "page_play.upper.tree.tree_body.row_2",
                        "page_play.upper.side.side_body.btn_good",
                        "page_play.upper.side.side_body.btn_bad",
                        "page_play.timeline.tl_body.controls.transport",
                        "speed_btn",
                        "monitor_play.speed_btn",
                        "play_btn",
                        "step_back_btn",
                        "step_fwd_btn",
                        "page_play.timeline.tl_body.tl",
                        "page_library.left_col.header.btn_pull",
                        "page_library.left_col.header.btn_open",
                        "hub_repo",
                        "live_bar",
                        "live_source",
                        "live_connect",
                        "live_disconnect",
                        "live_recording",
                        "gamepad_help",
                        "gamepad_mapping",
                        "gamepad_setup",
                        "page_hardware.supported_robots.nano_select",
                        "page_hardware.supported_robots.simulation_select",
                        "page_hardware.supported_robots.rig_select",
                        "page_hardware.content.camera_a_panel.content.calib.nano_controls",
                        "page_hardware.content.camera_a_panel.content.calib.nano_controls.driver_state",
                        "page_hardware.content.camera_a_panel.content.calib.nano_controls.serial_row.port",
                        "page_hardware.content.camera_a_panel.content.calib.nano_controls.serial_row.scan",
                        "page_hardware.content.camera_a_panel.content.calib.nano_controls.connection_row.connect",
                        "page_hardware.content.camera_a_panel.content.calib.nano_controls.connection_row.test",
                        "page_hardware.content.camera_a_panel.content.calib.nano_controls.connection_row.stop",
                        "hardware_teleop",
                        "hardware_teleop.upper.grid.robot_panel",
                        "hardware_teleop.upper.grid.camera_a_panel",
                        "hardware_teleop.upper.grid.camera_b_panel",
                        "hardware_teleop.upper.grid.camera_c_panel",
                        "hardware_teleop.toolbar.signals_btn",
                        "hardware_teleop.toolbar.panels_btn",
                        "hardware_teleop.toolbar.camera_hint",
                        "hardware_teleop.panel_tools.layout_reset",
                        "hardware_teleop.panel_tools.layout_cycle",
                        "hardware_teleop.upper.grid.camera_a_panel.head.maximize",
                        "hardware_teleop.upper.grid.camera_b_panel.head.maximize",
                        "hardware_teleop.upper.grid.camera_c_panel.head.maximize",
                        "hardware_teleop.upper.grid.robot_panel.head.maximize",
                        "hardware_teleop.upper.grid.error_panel",
                        "hardware_teleop.upper.grid.error_panel.head.maximize",
                        "hardware_teleop.upper.grid.error_panel.control_body.control_3d",
                        "hardware_teleop.upper.grid.error_panel.control_body.control_feedback",
                        "hardware_teleop.upper.grid.error_panel.control_body.control_angles",
                        "hardware_teleop.panel_tools.error_toggle",
                        "hub_cancel",
                        "page_play.upper.side",
                        "page_play.upper.tree",
                    ],
                );
            }
            let header_status = i18n::text(self.language, self.display_status());
            self.ui
                .label(cx, ids!(main_window.body.workspace.page_header.status))
                .set_text(cx, &header_status);
            match self.backend.screen() {
                Screen::Library => self
                    .ui
                    .library_screen(cx, ids!(page_library))
                    .sync(cx, self.backend.library()),
                _ => {}
            }
            self.sync_plugins(cx);
        }
        if !self.backend.playback().is_playing {
            return;
        }
        let st = self.backend.playback();
        let next = st.current_time + st.speed * dt;
        // Stop at the tail rather than wrapping: the last frame is a result
        // worth looking at.
        if next >= st.stats.duration_s {
            self.backend.dispatch(Intent::Seek(st.stats.duration_s));
            self.backend.dispatch(Intent::TogglePlay);
            self.sync(cx);
        } else {
            self.backend.dispatch(Intent::Seek(next));
            // Only the playhead moved, so only the views it drives are
            // touched; a full sync here does not fit in a 60Hz frame.
            self.ui
                .play_screen(cx, ids!(page_play))
                .tick(cx, self.backend.playback());
            if self.monitor_open {
                self.ui
                    .play_screen(cx, ids!(monitor_play))
                    .tick(cx, self.backend.playback());
            }
        }
        self.ui.redraw(cx);
    }

    fn handle_key_down(&mut self, cx: &mut Cx, e: &KeyEvent) {
        if e.modifiers.logo || e.modifiers.control {
            let target = match e.key_code {
                KeyCode::Key1 => Some(Screen::Hardware),
                KeyCode::Key2 => Some(Screen::Live),
                KeyCode::Key3 => Some(Screen::Record),
                KeyCode::Key4 => Some(Screen::Play),
                KeyCode::Key5 => Some(Screen::Library),
                KeyCode::Key6 => Some(Screen::Eval),
                _ => None,
            };
            if let Some(target) = target {
                self.navigate(target);
                self.sync(cx);
                return;
            }
        }
        if e.key_code == KeyCode::Escape && self.hub_upload.is_some() {
            self.hub_upload = None;
            self.sync(cx);
            return;
        }
        if self.hub_upload.is_some() {
            return;
        }

        if self.plugins.selected().is_some() { return; }
        if e.key_code == KeyCode::Space && focused_control(&self.ui, cx) {
            return;
        }
        let intent = if self.backend.screen() == Screen::Play {
            match e.key_code {
                KeyCode::Space => Some(Intent::TogglePlay),
                KeyCode::ArrowLeft => Some(Intent::StepFrames(-1)),
                KeyCode::ArrowRight => Some(Intent::StepFrames(1)),
                KeyCode::Home => Some(Intent::Seek(0.0)),
                KeyCode::End => Some(Intent::Seek(self.backend.playback().stats.duration_s)),
                KeyCode::KeyZ if e.modifiers.control || e.modifiers.logo => {
                    Some(Intent::UndoExclude)
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(intent) = intent {
            self.backend.dispatch(intent);
            self.sync(cx);
        }
    }

    fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) {
        let previous_screen = self.backend.screen();
        let previous_job = self.backend.nexus().and_then(|state| state.job_dir.clone());
        let opening_saved = (self.plugins.selected() == Some("nexus_setup")
            && self.ui.button(cx, ids!(nexus_setup.open_saved)).clicked(actions))
            || (self.plugins.selected() == Some("aisle_evidence") && self.ui.button(cx, ids!(aisle_evidence.replay)).clicked(actions));
        let mut dirty = self.plugins.handle_actions(cx, actions, &mut *self.backend);
        if dirty {
            if self.backend.screen() != previous_screen || (opening_saved && self.backend.screen() == Screen::Play) {
                self.plugins.follow_navigation();
            }
            if let Some(state) = self.backend.nexus() {
                if state.job_dir != previous_job {
                    match state.kind {
                        Some(NexusKind::Capture) => self.plugins.follow_navigation(),
                        Some(NexusKind::Rollout) => {
                            if let Err(error) = self.plugins.select("nexus_rollout") { ::log::warn!("{error}"); }
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Some(panel) = self.plugins.toolbox_selection(cx, actions).or_else(|| self.plugins.tab_selection(actions)) {
            self.open_panel(panel);
            dirty = true;
        }
        // ---- 顶栏双流程引导条（SIM 仿真闭环 / REAL 实机与 20T 端侧闭环）----
        if self.ui.button(cx, ids!(flow_bar.flow_mode_sim)).clicked(actions) {
            self.flow_track = WorkflowTrack::Sim;
            self.external_stream = false;
            self.backend.dispatch(Intent::SelectSimulation(true));
            self.activate_workflow_target(WorkflowTrack::Sim.steps()[0].target);
            dirty = true;
        }
        if self.ui.button(cx, ids!(flow_bar.flow_mode_real)).clicked(actions) {
            self.flow_track = WorkflowTrack::Real;
            self.external_stream = false;
            self.backend.dispatch(Intent::SelectSimulation(false));
            self.activate_workflow_target(WorkflowTrack::Real.steps()[0].target);
            dirty = true;
        }
        for (index, path) in [
            ids!(flow_bar.flow_step_0) as &[LiveId],
            ids!(flow_bar.flow_step_1),
            ids!(flow_bar.flow_step_2),
            ids!(flow_bar.flow_step_3),
        ]
        .into_iter()
        .enumerate()
        {
            if self.ui.button(cx, path).clicked(actions) {
                let track = self.flow_track;
                if track == WorkflowTrack::Real {
                    self.backend.dispatch(Intent::SelectSimulation(false));
                }
                self.activate_workflow_target(track.steps()[index].target);
                dirty = true;
            }
        }
        // ---- 底部状态条（D-089）----
        //
        // 四个动作都在业务页上直接可做：展开/收起、连一条新链路、断开、跳到
        // 详情。详情带上用户**明确选中的那条** flow，不交给详情页自己去挑第一条。
        if self
            .ui
            .button(cx, ids!(node_strip.strip_head.strip_toggle))
            .clicked(actions)
        {
            self.strip_view = self.strip_view.toggled();
            self.strip_drawn = None;
            dirty = true;
        }
        if self
            .ui
            .button(cx, ids!(node_strip.strip_body.strip_actions.strip_connect))
            .clicked(actions)
        {
            let address = self
                .ui
                .text_input(cx, ids!(node_strip.strip_body.strip_actions.strip_addr))
                .text();
            if self.strip.connect(&address).is_ok() {
                self.strip_view = StripView::Expanded;
            }
            self.strip_drawn = None;
            dirty = true;
        }
        if self
            .ui
            .button(cx, ids!(node_strip.strip_body.strip_actions.strip_stop))
            .clicked(actions)
        {
            self.strip.disconnect();
            // 断开就不再有任何「去详情看某条运行」的待办：留着它，详情页一打开
            // 就会替用户重新连上，等于没断。
            live_status::clear_details();
            self.strip_drawn = None;
            dirty = true;
        }
        // 运行选择：每一格都带上它自己的 `dataflow_id`，不猜。
        for (index, path) in [
            ids!(node_strip.strip_body.strip_picker.strip_pick_0) as &[LiveId],
            ids!(node_strip.strip_body.strip_picker.strip_pick_1),
            ids!(node_strip.strip_body.strip_picker.strip_pick_2),
            ids!(node_strip.strip_body.strip_picker.strip_pick_3),
        ]
        .into_iter()
        .enumerate()
        {
            if !self.ui.button(cx, path).clicked(actions) {
                continue;
            }
            let model = self.strip.model(self.strip_view);
            // 板还没定时，这四格是**板名**：点一下就把设备名补进地址再连，
            // 等于用户亲手点明了是哪一块，不是我们替他挑的。
            if let Some(board) = model.boards.get(index).cloned() {
                if let Some(target) = self.strip.address().and_then(|address| {
                    let parsed = live_status::Address::parse(&address)?;
                    Some(
                        live_status::Address {
                            robot: Some(board),
                            ..parsed
                        }
                        .canonical(),
                    )
                }) {
                    self.ui
                        .text_input(cx, ids!(node_strip.strip_body.strip_actions.strip_addr))
                        .set_text(cx, &target);
                    if self.strip.connect(&target).is_ok() {
                        self.strip_view = StripView::Expanded;
                    }
                }
                self.strip_drawn = None;
                dirty = true;
                continue;
            }
            // 选的是**这一格**记着的 id：界面上的文字只是短名，不能反查回去。
            if let Some(flow) = model.picker.get(index).and_then(|slot| slot.flow.clone()) {
                self.strip.select(&flow);
            }
            self.strip_drawn = None;
            dirty = true;
        }
        if self
            .ui
            .button(cx, ids!(node_strip.strip_body.strip_actions.strip_details))
            .clicked(actions)
        {
            // 把眼下这条**连同它此刻的事实**点过去：详情页认它，不认自己的
            // 「第一条」；发布者已经退出时也照旧看得到那一屏，不必重新连接。
            if let Some(request) = self.strip.details_request() {
                live_status::request_details(request);
            }
            self.open_panel(PanelDescriptor {
                id: "node_status",
                title: "Node status & logs",
                legacy_screen: None,
            });
            dirty = true;
        }
        if self.ui.button(cx,ids!(help_toggle)).clicked(actions) { self.workflow_help = !self.workflow_help; dirty = true; }
        if self.ui.button(cx,ids!(wf_more)).clicked(actions) { self.workflow_more = !self.workflow_more; dirty = true; }
        if self.ui.text_input(cx, ids!(wf_task)).changed(actions).is_some() || self.ui.text_input(cx, ids!(wf_destination)).changed(actions).is_some() {
            self.backend.dispatch(Intent::SetCapturePreferences { task: self.ui.text_input(cx, ids!(wf_task)).text(), destination: self.ui.text_input(cx, ids!(wf_destination)).text() });
            dirty = true;
        }
        for (path, intent) in [
            (ids!(capture_return), Intent::Navigate(Screen::Record)),
            (ids!(wf_arm), Intent::SelectNanoBase(false)), (ids!(wf_nano), Intent::SelectNanoBase(true)),
            (ids!(wf_sim), Intent::SelectSimulation(true)), (ids!(wf_real), Intent::SelectSimulation(false)),
            (ids!(wf_start), Intent::StartSimulation), (ids!(wf_stop), Intent::StopSimulation),
            (ids!(wf_back), Intent::Navigate(Screen::Hardware)), (ids!(wf_operate), Intent::Navigate(Screen::Live)), (ids!(wf_next), Intent::Navigate(Screen::Record)),
            (ids!(wf_replay), Intent::OpenSavedRecording),
        ] { if self.ui.button(cx,path).clicked(actions) {
            if matches!(intent, Intent::Navigate(_)) { self.plugins.follow_navigation(); }
            if matches!(intent, Intent::StartSimulation | Intent::SelectSimulation(_) | Intent::SelectNanoBase(_)) {
                self.external_stream = false;
            }
            if let Intent::SelectSimulation(sim) = intent {
                self.flow_track = if sim { WorkflowTrack::Sim } else { WorkflowTrack::Real };
            }
            self.backend.dispatch(intent); dirty = true;
        } }
        for (path, action) in [(ids!(wf_record), "record"), (ids!(wf_finish), "stop"), (ids!(wf_save), "save"), (ids!(wf_discard), "discard")] {
            if self.ui.button(cx,path).clicked(actions) {
                self.backend.dispatch(Intent::SimulationCapture { action: action.into(), task: self.ui.text_input(cx,ids!(wf_task)).text(), destination: self.ui.text_input(cx,ids!(wf_destination)).text() }); dirty = true;
            }
        }
        if self.ui.button(cx,ids!(wf_external)).clicked(actions) { self.external_stream = true; self.navigate(Screen::Live); dirty = true; }
        if self.ui.button(cx,ids!(wf_rig)).clicked(actions) {
            cx.open_select_file_dialog(FileDialog::new().set_id(live_id!(rig_profile)).set_title(i18n::text(self.language, "Choose a rig profile")).add_filter(i18n::text(self.language, "Rig profile"),vec!["json".into()]));
        }
        if self.ui.button(cx,ids!(wf_browse)).clicked(actions) {
            self.folder_request = Some(FolderRequest::Recording);
            cx.open_select_folder_dialog(FileDialog::new().set_id(live_id!(dataset_folder)).set_title(i18n::text(self.language, "Choose recording folder")));
        }
        if self.ui.button(cx,ids!(wf_edit)).clicked(actions) { self.rig_editing = !self.rig_editing; dirty = true; }
        if self.ui.button(cx,ids!(wf_create)).clicked(actions) {
            let previous = self.backend.rig_profile();
            self.backend.dispatch(Intent::CreateRig { robot_type:self.ui.text_input(cx,ids!(wf_type)).text(), follower:self.ui.text_input(cx,ids!(wf_follower)).text(), leader:self.ui.text_input(cx,ids!(wf_leader)).text(), cameras:self.ui.text_input(cx,ids!(wf_cameras)).text(), task:self.ui.text_input(cx,ids!(wf_task)).text(), destination:self.ui.text_input(cx,ids!(wf_destination)).text() });
            if self.backend.rig_profile() != previous { self.rig_editing = false; }
            dirty = true;
        }

        if self.ui.button(cx, ids!(gamepad_setup)).clicked(actions) {
            self.navigate(if self.backend.screen() == Screen::Record { Screen::Hardware } else { Screen::Record });
            dirty = true;
        }
        if self.ui.button(cx, ids!(live_connect)).clicked(actions) {
            let source = self.ui.text_input(cx, ids!(live_source)).text();
            self.backend.dispatch(Intent::ConnectLive(source.trim().into()));
            dirty = true;
        }
        if self.ui.button(cx, ids!(live_disconnect)).clicked(actions) {
            self.backend.dispatch(Intent::DisconnectLive);
            dirty = true;
        }
        if self.ui.button(cx, ids!(live_recording)).clicked(actions) {
            self.backend.dispatch(Intent::OpenLiveRecording);
            dirty = true;
        }
        // The HAL opens Cocoa panels on its main thread and returns asynchronously.
        // Keep the original operation until either selection or cancellation arrives.
        for action in actions {
            if let Some(dialog) = action.downcast_ref::<FileDialogAction>() {
                match dialog {
                    FileDialogAction::FileSelected { id, paths }
                        if *id == live_id!(rig_profile) =>
                    {
                        if let Some(path) = paths.first() {
                            self.backend.dispatch(Intent::ConfigureRig(path.clone()));
                            self.backend.dispatch(Intent::NewRecordingSession);
                            dirty = true;
                        }
                    }
                    FileDialogAction::FolderSelected(path) => {
                        match self.folder_request.take() {
                            Some(FolderRequest::Recording) => { self.ui.text_input(cx,ids!(wf_destination)).set_text(cx, &path.to_string_lossy()); self.backend.dispatch(Intent::SetCapturePreferences { task:self.ui.text_input(cx,ids!(wf_task)).text(), destination:path.to_string_lossy().into_owned() }); },
                            Some(FolderRequest::Dataset) => {
                                self.backend.dispatch(Intent::OpenFolder(path.clone()))
                            }
                            Some(FolderRequest::Download(repo)) => {
                                let name = repo.split('/').last().unwrap_or("dataset");
                                if !name.is_empty()
                                    && name != "."
                                    && name != ".."
                                    && !name.contains('\\')
                                {
                                    let destination = Some(path.join(name));
                                    self.backend
                                        .dispatch(Intent::HubTransfer { repo, destination });
                                    self.hub_upload = None;
                                }
                            }
                            None => {}
                        }
                        dirty = true;
                    }
                    FileDialogAction::FolderCancelled => {
                        self.folder_request = None;
                    }
                    _ => {}
                }
            }
        }
        if self
            .ui
            .button(cx, ids!(page_play.new_window))
            .clicked(actions) || self.ui.button(cx, ids!(hardware_teleop.new_window)).clicked(actions)
        {
            self.monitor_open = true;
            self.ui.window(cx, ids!(replay_window)).show(cx);
            dirty = true;
        }
        if self.ui.button(cx, ids!(close_monitor)).clicked(actions) {
            self.hide_monitor(cx);
        }
        for page in [ids!(page_play) as &[LiveId], ids!(monitor_play), ids!(hardware_teleop)] {
            let root = self.ui.widget(cx, page);
            let play = self.ui.play_screen(cx, page);
            let grid = root.flex_panels(cx, ids!(upper.grid));
            if root.button(cx, ids!(view_mode_btn)).clicked(actions) {
                play.toggle_room_view(cx, self.backend.playback());
                self.ui.redraw(cx);
            }
            if root.button(cx, ids!(panels_btn)).clicked(actions) {
                let tools = root.widget(cx, ids!(panel_tools));
                tools.set_visible(cx, !tools.visible());
                self.ui.redraw(cx);
            }
            for (id, panel) in [
                (ids!(robot_toggle), 0),
                (ids!(camera_a_toggle), 1),
                (ids!(camera_b_toggle), 2),
                (ids!(error_toggle), 3),
                (ids!(camera_c_toggle), 4),
            ] {
                if root.button(cx, id).clicked(actions) {
                    grid.toggle_panel(cx, panel);
                }
            }
            if root.button(cx, ids!(layout_reset)).clicked(actions) {
                grid.reset(cx);
            }
            if root.button(cx, ids!(speed_btn)).clicked(actions) {
                let speed = self.backend.playback().speed;
                let next = if speed < 0.5 {
                    0.5
                } else if speed < 1.0 {
                    1.0
                } else if speed < 2.0 {
                    2.0
                } else {
                    0.25
                };
                self.backend.dispatch(Intent::SetSpeed(next));
                dirty = true;
            }
            if root.button(cx, ids!(layout_cycle)).clicked(actions) {
                grid.cycle_layout(cx);
            }
            for (id, step) in [(ids!(signal_prev), -1), (ids!(signal_next), 1)] {
                if root.button(cx, id).clicked(actions) {
                    play.shift_signals(cx, step);
                }
            }
            for (id, pane) in [
                (ids!(episodes_btn), "episodes"),
                (ids!(details_btn), "details"),
                (ids!(signals_btn), "signals"),
            ] {
                if root.button(cx, id).clicked(actions) {
                    play.toggle_pane(cx, pane);
                }
            }
        }

        if self.ui.button(cx, ids!(setup_replay)).clicked(actions) {
            let target = if self.backend.screen() == Screen::Play {
                Screen::Library
            } else {
                Screen::Play
            };
            self.navigate(target);
            dirty = true;
        }
        if self.ui.button(cx, ids!(setup_rescan)).clicked(actions) {
            self.backend.dispatch(Intent::WizardRestartStep);
            dirty = true;
        }
        if self.ui.button(cx, ids!(data_workspace)).clicked(actions) {
            self.navigate(self.data_screen);
            dirty = true;
        }
        let data_tabs = self.ui.widget(cx, ids!(workspace_tabs.data_tabs));
        if data_tabs.visible() && data_tabs.button(cx, ids!(use_training)).clicked(actions) {
            self.backend.dispatch(Intent::Nexus(NexusIntent::UseOpenDataset));
            if let Err(error) = self.plugins.select("nexus_train") { ::log::warn!("{error}"); }
            dirty = true;
        }
        for (path, screen) in [(ids!(tab_library) as &[LiveId], Screen::Library), (ids!(tab_play), Screen::Play), (ids!(tab_eval), Screen::Eval)] {
            if data_tabs.visible() && data_tabs.button(cx, path).clicked(actions) {
                self.navigate(screen);
                dirty = true;
            }
        }

        if self.ui.button(cx, ids!(language_toggle)).clicked(actions) {
            self.language = match self.language {
                Language::English => Language::Chinese,
                Language::Chinese => Language::English,
            };
            dirty = true;
        }
        if self.ui.button(cx, ids!(appearance)).clicked(actions) {
            frame::toggle_light_mode();
            dirty = true;
        }

        if self
            .ui
            .button(cx, ids!(page_library.left_col.header.btn_new))
            .clicked(actions)
            || self.ui.button(cx, ids!(setup_rig)).clicked(actions)
        {
            self.navigate(Screen::Hardware); dirty = true;
        }
        if self
            .ui
            .button(cx, ids!(page_library.left_col.header.btn_pull))
            .clicked(actions)
        {
            self.hub_upload = Some(false);
            dirty = true;
        }

        if self
            .ui
            .button(cx, ids!(page_library.left_col.header.btn_open))
            .clicked(actions)
        {
            if self.folder_request.is_none() {
                self.folder_request = Some(FolderRequest::Dataset);
                cx.open_select_folder_dialog(
                    FileDialog::new().set_title(i18n::text(self.language, "Open LeRobot dataset or dataset library")),
                );
            }
        }
        if self.ui.button(cx, ids!(page_eval.pbar.btn_stop)).clicked(actions) {
            self.backend.dispatch(Intent::StopRollout);
            dirty = true;
        }

        if self
            .ui
            .button(cx, ids!(hub_form.hub_cancel))
            .clicked(actions)
        {
            self.hub_upload = None;
            dirty = true;
        }
        if self.ui.button(cx, ids!(hub_form.hub_go)).clicked(actions) {
            let repo = self
                .ui
                .widget(cx, ids!(hub_form.hub_repo))
                .text()
                .trim()
                .to_string();
            if !repo.is_empty() {
                if self.hub_upload == Some(true) {
                    self.backend.dispatch(Intent::HubTransfer {
                        repo,
                        destination: None,
                    });
                    self.hub_upload = None;
                } else if self.folder_request.is_none() {
                    self.folder_request = Some(FolderRequest::Download(repo));
                    cx.open_select_folder_dialog(
                        FileDialog::new().set_title(i18n::text(self.language, "Choose download parent folder")),
                    );
                }
                dirty = true;
            }
        }

        // Library: open the clicked dataset.
        let lib = self.ui.library_screen(cx, ids!(page_library));
        if lib.clicked_setup(cx, actions) {
            self.navigate(Screen::Hardware);
            dirty = true;
        }
        if let Some(id) = lib.clicked_dataset(cx, actions, self.backend.library()) {
            self.backend.dispatch(Intent::OpenDataset(id));
            dirty = true;
        }

        // Transport: the Timeline widget owns scrub, play/pause and step, and
        // reports them as actions rather than mutating anything itself.
        for a in actions {
            if let Some(a) = a.as_widget_action() {
                match a.cast::<PlaybackAction>() {
                    PlaybackAction::Play | PlaybackAction::Pause => {
                        self.backend.dispatch(Intent::TogglePlay);
                        dirty = true;
                    }
                    PlaybackAction::StepForward => {
                        self.backend.dispatch(Intent::StepFrames(1));
                        dirty = true;
                    }
                    PlaybackAction::StepBackward => {
                        self.backend.dispatch(Intent::StepFrames(-1));
                        dirty = true;
                    }
                    PlaybackAction::None => {}
                }
                match a.cast::<TimelineAction>() {
                    TimelineAction::Play | TimelineAction::Pause => {
                        self.backend.dispatch(Intent::TogglePlay);
                        dirty = true;
                    }
                    TimelineAction::Seek(t) => {
                        self.backend.dispatch(Intent::Seek(t));
                        dirty = true;
                    }
                    TimelineAction::StepForward => {
                        self.backend.dispatch(Intent::StepFrames(1));
                        dirty = true;
                    }
                    TimelineAction::StepBackward => {
                        self.backend.dispatch(Intent::StepFrames(-1));
                        dirty = true;
                    }
                    TimelineAction::SpeedChanged(v) => {
                        self.backend.dispatch(Intent::SetSpeed(v));
                        dirty = true;
                    }
                    TimelineAction::ScrubEnd | TimelineAction::None => {}
                }
                // Dragging the plot cursor scrubs too, so the trace and the
                // video stay one control.
                if let TimeSeriesPlotAction::CursorMoved(t) = a.cast::<TimeSeriesPlotAction>() {
                    self.backend.dispatch(Intent::Seek(t));
                    dirty = true;
                }
            }
        }

        for page in [ids!(page_play) as &[LiveId], ids!(monitor_play), ids!(hardware_teleop)] {
            // Play: episode selection and curation.
            let play = self.ui.play_screen(cx, page);
            if let Some(ep) = play.clicked_episode(cx, actions) {
                self.backend.dispatch(Intent::SelectEpisode(ep));
                dirty = true;
            }
            if let Some(sel) = self.backend.playback().selected {
                if let Some(intent) = play.curation_intent(cx, actions, sel) {
                    if matches!(intent, Intent::PushToHub) {
                        self.hub_upload = Some(true);
                    } else {
                        self.backend.dispatch(intent);
                    }
                    dirty = true;
                }
            }
        }

        if dirty {
            self.sync(cx);
            self.ui.redraw(cx);
        }
    }
}

impl AppMain for App {
    fn script_mod(vm: &mut ScriptVm) -> ScriptValue {
        dorobot_studio_core::register_ui(vm);
        dorobot_flex::plugins::builtin_plugins().register_widgets(vm);
        self::script_mod(vm)
    }

    fn handle_event(&mut self, cx: &mut Cx, event: &Event) {
        let closes_main_window = match event {
            Event::Shutdown => true,
            Event::WindowClosed(e) => {
                Some(e.window_id) == self.ui.window(cx, ids!(main_window)).window_id()
            }
            _ => false,
        };
        if closes_main_window {
            // Panel Drop does not run on every shutdown path, so kill the
            // tracked stream groups explicitly. Limit this to the main window:
            // closing an auxiliary window must not stop a running Echo.
            dorobot_plugin_dora_cli::shutdown_streams();
        }
        if matches!(event, Event::Shutdown) {
            self.plugins.shutdown();
            self.backend.shutdown();
        }
        if matches!(event, Event::Shutdown | Event::WindowClosed(_)) {
            self.save_session();
        }
        match event {
            Event::MouseDown(e)
                if Some(e.window_id) == self.ui.window(cx, ids!(main_window)).window_id() =>
            {
                self.resizing_sidebar = self
                    .ui
                    .widget(cx, ids!(sidebar_resize))
                    .area()
                    .rect(cx)
                    .contains(e.abs);
            }
            Event::MouseMove(e) if self.resizing_sidebar => {
                self.sidebar_width = e.abs.x.clamp(176.0, 320.0);
                if let Some(mut sidebar) = self.ui.widget(cx, ids!(sidebar)).borrow_mut::<View>() {
                    sidebar.walk.width = Size::Fixed(self.sidebar_width);
                }
                self.ui.redraw(cx);
            }
            Event::MouseUp(_) if self.resizing_sidebar => {
                self.resizing_sidebar = false;
                self.save_session();
            }
            _ => {}
        }
        if let Event::WindowCloseRequested(e) = event {
            if Some(e.window_id) == self.ui.window(cx, ids!(replay_window)).window_id() {
                e.accept_close.set(false);
                self.hide_monitor(cx);
            }
        }
        self.match_event(cx, event);
        self.ui.handle_event(cx, event, &mut Scope::empty());
        if WaylandAsciiFallback::enabled() {
            let now = std::time::Instant::now();
            let synth_char = match event {
                Event::TextInput(_) => {
                    self.wayland_ascii.on_text_input();
                    None
                }
                Event::MouseDown(_) | Event::WindowLostFocus(_) => {
                    self.wayland_ascii.reset();
                    None
                }
                Event::KeyDown(e) => {
                    if focused_text_input(&self.ui, cx) {
                        self.wayland_ascii.on_key_down(e, now)
                    } else {
                        self.wayland_ascii.reset();
                        None
                    }
                }
                Event::KeyUp(e) => {
                    if focused_text_input(&self.ui, cx) {
                        self.wayland_ascii.on_key_up(e)
                    } else {
                        self.wayland_ascii.reset();
                        None
                    }
                }
                Event::Timer(_) => {
                    if focused_text_input(&self.ui, cx) {
                        self.wayland_ascii.on_timer(now)
                    } else {
                        self.wayland_ascii.reset();
                        None
                    }
                }
                _ => None,
            };
            if let Some(ch) = synth_char {
                let synth = Event::TextInput(TextInputEvent {
                    input: ch.to_string(),
                    ..Default::default()
                });
                self.ui.handle_event(cx, &synth, &mut Scope::empty());
            }
        }
        if let Event::MouseMove(e) = event {
            let anchor = self.ui.widget(cx, ids!(language_toggle)).area().rect(cx);
            let mut hint = self.ui.tooltip(cx, ids!(language_hint));
            if Some(e.window_id) == self.ui.window(cx, ids!(main_window)).window_id() && anchor.contains(e.abs) {
                hint.set_text(cx, match self.language {
                    Language::English => "Switch to 简体中文",
                    Language::Chinese => "切换为 English",
                });
                hint.show_anchored(cx, makepad_widgets::tooltip::TooltipAnchor {
                    rect: anchor, side: makepad_widgets::tooltip::TooltipPosition::Top,
                    gap: 6.0, natural_width: None,
                });
            } else {
                hint.hide(cx);
            }
        }
        if matches!(event, Event::LiveEdit | Event::ScriptReapply) && self.started {
            self.live_controls_drawn = None;
            self.plugins.reapply(cx);
            let pages = self.ui.widget(cx, ids!(pages));
            let toolbox = self.ui.widget(cx, ids!(plugin_tools));
            let tabs = self.ui.widget(cx, ids!(workspace_tabs.plugin_tabs));
            if let Err(error) = self.plugins.mount(cx, &pages)
                .and_then(|_| self.plugins.mount_toolbox(cx, &toolbox))
                .and_then(|_| self.plugins.mount_tabs(cx, &tabs)) {
                ::log::error!("插件重载失败：{error}");
            }
            // Refresh material-only edits without reopening meshes or losing
            // the recorded pose. All Nano views use the same URDF palette.
            for (path, model) in [
                (ids!(page_hardware.content.robot_panel.content.mirror.viewport) as &[LiveId], self.backend.hardware().robot_urdf.as_ref()),
                (ids!(page_play.upper.grid.robot_panel.stage_3d), self.backend.playback().robot_urdf.as_ref()),
                (ids!(hardware_teleop.upper.grid.robot_panel.stage_3d), self.backend.playback().robot_urdf.as_ref()),
                (ids!(hardware_teleop.upper.grid.error_panel.control_body.control_3d), self.backend.playback().robot_urdf.as_ref()),
                (ids!(monitor_play.upper.grid.robot_panel.stage_3d), self.backend.playback().robot_urdf.as_ref()),
            ] {
                if let Some((urdf, _)) = model {
                    let widget = self.ui.widget(cx, path);
                    if let Some(mut viewer) = widget.borrow_mut::<makepad_urdf_player::robot_view::RobotView>() {
                        if let Err(error) = viewer.reload_materials(cx, urdf) {
                            ::log::warn!("Could not refresh robot materials: {error}");
                        }
                    };
                }
            }
            self.ui
                .play_screen(cx, ids!(page_play))
                .restore_panel_design(cx);
            self.ui.play_screen(cx, ids!(hardware_teleop)).restore_panel_design(cx);
            self.ui.hardware_screen(cx, ids!(page_hardware)).restore_view_distance(cx);
            self.sync(cx);
        }
        // Scrolling the episode window produces no action, so it is picked up
        // here rather than in handle_actions, which would not run for it.
        let play_scrolled = self.ui.play_screen(cx, ids!(page_play)).take_scrolled();
        let monitor_scrolled = self.ui.play_screen(cx, ids!(monitor_play)).take_scrolled();
        let hardware_scrolled = self.ui.play_screen(cx, ids!(hardware_teleop)).take_scrolled();
        if play_scrolled || monitor_scrolled || hardware_scrolled {
            self.sync(cx);
            self.ui.redraw(cx);
        }
        if self.started && matches!(event, Event::Timer(_)) { self.localize(cx); }
    }
}
