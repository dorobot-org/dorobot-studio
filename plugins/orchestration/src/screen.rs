use crate::connection::{
    background, poll, ArrivedGesture, ArrivedState, ControlAction, ControlLink, ControlUpdate,
    GateEvent, KeptTake, RecorderAnswer, RecorderLink,
};
use crate::live_preview::{LiveThumbnails, THUMB_SLOTS};
use crate::live_view::{LiveView, LiveViewConfig, LiveViewStatus};
use crate::safety::{driver_silent, recoverable, safety, teleop_stopped, Tone};
use crate::safety::{Arm, Facts, RobotMemory, Safety};
use dorobot_studio_core::{
    api::Backend,
    arp_backend::{
        new_stop_id, ArpError, ArpState, ArpWsClient, RobotCapabilities, TeleopMode, VerbSet,
    },
    collection_task_client::{build_reviewer_url, CloudTaskClient, CollectionTask, TaskFilters},
    guided_session::{
        GestureContext, GuidedCollectionSession, GuidedState, RecorderCmd, RecorderState,
        RecorderStatus, SafetyState, TrackingState, TrackingStatus, XrGestureEvent,
    },
    i18n::Language,
    robot_state::{
        local_time, plain_text, EnableRefused, GatePhase, GateState, HandbackReport, ModeLost,
        RobotStateMsg,
    },
    ui::frame::light_mode,
};
use dorobot_studio_plugin::{
    makepad_draw::{
        a11y_tree,
        event::{DigitId, TouchPoint, TouchState},
    },
    *,
};
use std::{
    collections::{HashMap, VecDeque},
    process::Command,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const RECORDER_ACK_TIMEOUT: Duration = Duration::from_secs(5);
/// What the control status says before the gateway's error, in English and Chinese.
const STILL_ESTOPPED: [&str; 2] = ["Emergency stop still active.", "急停仍然有效。"];
const ESTOP_INCOMPLETE: [&str; 2] = [
    "E-stop confirmation incomplete. Check the robot and gateway.",
    "急停确认未完成。请检查机器人和网关。",
];
/// `ArpError::StopUnconfirmed` in Chinese.
const NOT_CONFIRMED_YET: &str =
    "机器人当时还没有确认停止。等急停旁边那一行显示机器人已确认停止，再点站立 / 复位";
pub(crate) const ROBOT_STATE_FRESH: Duration = Duration::from_secs(2);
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

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Section = Label{
        draw_text +:{
            light:instance(0.0)
            text_style:mod.widgets.ux.TEXT_TITLE{}
            get_color:fn(){ return mix(#xFFFFFF, #x1C1C1E, self.light) }
        }
    }
    let Detail = Label{
        width:Fill max_lines:0
        draw_text +:{
            light:instance(0.0)
            text_style:mod.widgets.ux.TEXT_META{}
            get_color:fn(){ return mix(#xFFFFFF, #x3A3A44, self.light) }
        }
    }
    let Row = View{width:Fill height:Fit flow:Right spacing:8.0 align:Align{y:0.5}}
    let ThumbFrame = View{
        width:280.0 height:210.0 show_bg:true
        align:Align{x:0.5 y:0.5}
        draw_bg +:{color:#x18181D}
    }
    let ThumbName = Detail{
        width:Fill height:20.0 max_lines:1 text_overflow:Ellipsis
        padding:Inset{left:0.0 right:0.0 top:0.0 bottom:0.0}
        align:Align{x:0.0 y:0.5}
    }
    let ThumbRate = Detail{
        width:80.0 height:20.0 max_lines:1 text_overflow:Ellipsis
        padding:Inset{left:0.0 right:0.0 top:0.0 bottom:0.0}
        align:Align{x:1.0 y:0.5}
    }
    let ThumbFooter = View{
        width:280.0 height:20.0 flow:Right spacing:6.0
        padding:Inset{left:4.0 right:4.0 top:0.0 bottom:0.0}
        align:Align{y:0.5}
    }
    let ThumbCard = View{
        width:288.0 height:244.0 flow:Down spacing:6.0 padding:4.0 visible:false
        show_bg:true
        draw_bg +:{
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.rect(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0)
                sdf.fill_keep(vec4(0.5, 0.5, 0.55, 0.06))
                sdf.stroke(vec4(0.5, 0.5, 0.55, 0.28), 1.0)
                return sdf.result
            }
        }
    }
    // A row of buttons that goes on in the next line where the page is too narrow.
    let Buttons = View{width:Fill height:Fit flow:Flow.Right{wrap:true} spacing:8.0 align:Align{y:0.5}}
    let Action = mod.widgets.ux.ToolButton{
        draw_text +:{
            light:instance(0.0)
            is_disabled:instance(0.0)
            active:instance(0.0)
            accent_kind:instance(0.0)
            get_color:fn(){
                let enabled_idle = mix(#xFFFFFF, #x1C1C1E, self.light)
                let enabled_hover = mix(#xFFFFFF, #x0055B3, self.light)
                let enabled_color = mix(enabled_idle, enabled_hover, self.hover)
                let disabled_color = mix(#xB4B4C2, #x787882, self.light)
                let non_active = mix(enabled_color, disabled_color, self.is_disabled)
                let active_color = mix(#xFFFFFF, #xE4EDF8, self.is_disabled)
                return mix(non_active, active_color, self.active)
            }
        }
        draw_bg +:{
            light:instance(0.0)
            is_disabled:instance(0.0)
            active:instance(0.0)
            accent_kind:instance(0.0)
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                // Clickable (enabled, inactive)
                let en_idle = mix(#x32323D, #xFFFFFF, self.light)
                let en_hover = mix(#x40404E, #xEDF4FF, self.light)
                let en_down = mix(#x243A52, #xD6E7FF, self.light)
                let en_fill = mix(mix(en_idle, en_hover, self.hover), en_down, self.down)
                let en_edge = mix(mix(#x747488, #xB0B0C0, self.light), mix(#x64B5FF, #x0066CC, self.light), max(self.hover, self.focus))

                // Disabled (flat recessed box, crisp readable label)
                let dis_fill = mix(#x15151A, #xEFEFF4, self.light)
                let dis_edge = mix(#x32323E, #xD8D8E0, self.light)

                // Active / Engaged (blue for connected/held/enabled, green for recording).
                // When an engaged control is also disabled (not clickable again), mute its fill
                // slightly and suppress hover highlight so it reads as latched state, not clickable.
                let blue_fill = mix(#x0A84FF, #x0066CC, self.light)
                let green_fill = mix(#x28A745, #x1B8A4B, self.light)
                let act_raw = mix(blue_fill, green_fill, self.accent_kind)
                let act_base = mix(act_raw, dis_fill, 0.22 * self.is_disabled)
                let act_hover = mix(act_base, #xFFFFFF, 0.10)
                let act_fill = mix(act_base, act_hover, self.hover * (1.0 - self.is_disabled))
                let act_raw_edge = mix(mix(#x409CFF, #x0052A3, self.light), mix(#x34C759, #x15703C, self.light), self.accent_kind)
                let act_edge = mix(act_raw_edge, dis_edge, 0.30 * self.is_disabled)

                let base_fill = mix(en_fill, dis_fill, self.is_disabled)
                let base_edge = mix(en_edge, dis_edge, self.is_disabled)
                let fill = mix(base_fill, act_fill, self.active)
                let edge = mix(base_edge, act_edge, self.active)

                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                sdf.fill_keep(fill)
                sdf.stroke(mix(edge, mix(#x64B5FF, #x0060CC, self.light), self.focus * (1.0 - self.is_disabled)), 1.0)
                return sdf.result
            }
        }
    }
    let Field = TextInput{
        width:Fill height:32.0
        padding:Inset{left:8.0 right:8.0 top:6.0 bottom:6.0}
        draw_text +:{
            light:instance(0.0)
            text_style:mod.widgets.ux.TEXT_BODY{}
            get_color:fn(){
                let ink = mix(#xFFFFFF, #x1C1C1E, self.light)
                let placeholder = mix(#xC8C8D4, #x6E6E78, self.light)
                let placeholder_focus = mix(#xE2E2EC, #x555560, self.light)
                let disabled = mix(#xA8A8B6, #x8E8E93, self.light)
                let ph = mix(placeholder, placeholder_focus, max(self.hover, self.focus))
                return mix(mix(ink, ph, self.empty), disabled, self.disabled)
            }
        }
        draw_bg +:{
            light:instance(0.0)
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                sdf.fill_keep(mix(#x18181D, #xFFFFFF, self.light))
                sdf.stroke(mix(mix(#x525260, #xC6C6CE, self.light), mix(#x0A84FF, #x0066CC, self.light), self.focus), 1.0)
                return sdf.result
            }
        }
        draw_selection +:{
            light:instance(0.0)
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.0, 0.0, self.rect_size.x, self.rect_size.y, 3.0)
                sdf.fill(mix(#x285A9E, #xB3D7FF, self.light))
                return sdf.result
            }
        }
        draw_cursor +:{
            light:instance(0.0)
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.0, 0.0, self.rect_size.x, self.rect_size.y, 0.5)
                let caret = mix(#xFFFFFF, #x0066CC, self.light)
                sdf.fill(mix(#x00000000, caret, (1.0 - self.blink) * self.focus))
                return sdf.result
            }
        }
    }
    let PopupItemDark = mod.widgets.PopupMenuItem{
        width:Fill height:30.0 min_height:30.0
        align:Align{x:0.0 y:0.5}
        padding:Inset{left:26.0 right:14.0 top:0.0 bottom:0.0}
        draw_text +:{
            text_style:mod.widgets.ux.TEXT_BODY{}
            get_color:fn(){
                let idle = #xF2F2F7
                let hov = #xFFFFFF
                let act = #xFFFFFF
                return mix(mix(mix(idle, hov, self.hover), act, self.active), #x8E8E98, self.disabled)
            }
        }
        draw_bg +:{
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(1.0, 1.0, self.rect_size.x - 2.0, self.rect_size.y - 2.0, 4.0)
                let hov = mix(#x00000000, #x323240, self.hover)
                let act = mix(#x0A84FF, #x2896FF, self.hover)
                let fill = mix(hov, act, self.active)
                sdf.fill(fill)
                let c = vec2(12.0, 0.5 * self.rect_size.y)
                sdf.move_to(c.x - 3.5, c.y + 0.0)
                sdf.line_to(c.x - 1.0, c.y + 2.8)
                sdf.line_to(c.x + 3.8, c.y - 2.8)
                sdf.stroke(mix(#x00000000, #xFFFFFF, self.active), 1.4)
                return sdf.result
            }
        }
    }
    let PopupItemLight = mod.widgets.PopupMenuItem{
        width:Fill height:30.0 min_height:30.0
        align:Align{x:0.0 y:0.5}
        padding:Inset{left:26.0 right:14.0 top:0.0 bottom:0.0}
        draw_text +:{
            text_style:mod.widgets.ux.TEXT_BODY{}
            get_color:fn(){
                let idle = #x1C1C1E
                let hov = #x0055B3
                let act = #xFFFFFF
                return mix(mix(mix(idle, hov, self.hover), act, self.active), #x8E8E93, self.disabled)
            }
        }
        draw_bg +:{
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(1.0, 1.0, self.rect_size.x - 2.0, self.rect_size.y - 2.0, 4.0)
                let hov = mix(#x00000000, #xEDF4FF, self.hover)
                let act = mix(#x0066CC, #x0055B3, self.hover)
                let fill = mix(hov, act, self.active)
                sdf.fill(fill)
                let c = vec2(12.0, 0.5 * self.rect_size.y)
                sdf.move_to(c.x - 3.5, c.y + 0.0)
                sdf.line_to(c.x - 1.0, c.y + 2.8)
                sdf.line_to(c.x + 3.8, c.y - 2.8)
                sdf.stroke(mix(#x00000000, #xFFFFFF, self.active), 1.4)
                return sdf.result
            }
        }
    }
    mod.widgets.OrchestrationPopupDark = mod.widgets.PopupMenuFlat{
        width:150.0 height:Fit
        padding:Inset{left:4.0 right:4.0 top:4.0 bottom:4.0}
        draw_bg +:{
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                sdf.fill_keep(#x202028)
                sdf.stroke(#x0A84FF, 1.0)
                return sdf.result
            }
        }
        menu_item:PopupItemDark{}
    }
    mod.widgets.OrchestrationPopupLight = mod.widgets.PopupMenuFlat{
        width:150.0 height:Fit
        padding:Inset{left:4.0 right:4.0 top:4.0 bottom:4.0}
        draw_bg +:{
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                sdf.fill_keep(#xFFFFFF)
                sdf.stroke(#x0066CC, 1.0)
                return sdf.result
            }
        }
        menu_item:PopupItemLight{}
    }
    // `OrchestrationPage` limits the height, so an open list stays clear of the E-Stop bar.
    let Choice = DropDown{
        height:32.0
        padding:Inset{left:10.0 right:26.0 top:6.0 bottom:6.0}
        popup_menu_position:PopupMenuPosition.BelowInput
        popup_menu:mod.widgets.OrchestrationPopupDark{}
        draw_bg +:{
            light:instance(0.0)
            pixel:fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let base = mix(#x282832, #xFFFFFF, self.light)
                let hover = mix(#x343442, #xF2F6FA, self.light)
                let open_bg = mix(#x202028, #xFFFFFF, self.light)
                let edge = mix(#x626274, #xB6B6C4, self.light)
                let accent = mix(#x0A84FF, #x0066CC, self.light)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                let fill = mix(mix(base, hover, self.hover), open_bg, self.active)
                sdf.fill_keep(fill)
                sdf.stroke(mix(edge, accent, max(self.focus, self.active)), 1.0)
                let x = self.rect_size.x - 13.0
                let y = self.rect_size.y * 0.5
                let dir = mix(1.0, -1.0, self.active)
                sdf.move_to(x - 3.5, y - 1.8 * dir)
                sdf.line_to(x, y + 1.8 * dir)
                sdf.line_to(x + 3.5, y - 1.8 * dir)
                sdf.stroke(mix(mix(#xD0D0DC, #x555562, self.light), accent, self.active), 1.2)
                return sdf.result
            }
        }
        draw_text +:{
            light:instance(0.0)
            text_style:mod.widgets.ux.TEXT_BODY{}
            get_color:fn(){
                let ink = mix(#xFFFFFF, #x1C1C1E, self.light)
                return mix(ink, mix(#xA8A8B6, #x787882, self.light), self.disabled)
            }
        }
    }
    // What the tester must know: a warning, with `alarm` like an active E-stop, with `plain` like
    // the other details.
    let Safety = Label{
        width:Fill max_lines:0
        draw_text +:{
            light:instance(0.0)
            alarm:instance(0.0)
            plain:instance(0.0)
            text_style:mod.widgets.ux.TEXT_NAV{}
            get_color:fn(){
                let dark = mix(#xFF9F0A, #xFF453A, self.alarm)
                let light = mix(#x996300, #xD70015, self.alarm)
                let plain_color = mix(#xFFFFFF, #x1C1C1E, self.light)
                return mix(mix(dark, light, self.light), plain_color, self.plain)
            }
        }
    }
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

    // E-Stop, its recovery hint and the safety line are outside the scroll view: never scrolled
    // away. E-Stop comes first, so the texts beside it never move it; the hint comes before the
    // line, so that one never moves the hint.
    mod.widgets.OrchestrationPage = #(OrchestrationPage::register_widget(vm)) {
        width:Fill height:Fill flow:Down
        estop_bar := View{
            width:Fill height:Fit flow:Right spacing:8.0
            padding:Inset{left:18.0 right:18.0 top:11.0 bottom:11.0}
            estop := ButtonDanger{width:72.0 height:32.0 text:"E-Stop"}
            View{
                width:Fill height:Fit flow:Down spacing:4.0
                recover_hint := mod.widgets.OrchestrationRecoverHint{
                    visible:false
                    recover_hint_text := Safety{}
                }
                safety_line := Safety{visible:false}
                release_stop_line := Safety{visible:false}
            }
        }
        ScrollYView{
            width:Fill height:Fill flow:Down padding:18.0 spacing:11.0
            cloud_section := Section{text:"Cloud Tasks"}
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
            Buttons{
                arp_connect := Action{text:"Connect Robot"}
                lease := Action{text:"Claim Control"}
                reset := Action{text:"Stand / Reset"}
                mode := Choice{width:150.0 labels:["Simulation", "G1 arm SDK"]}
                enable := Action{text:"Enable Teleop"}
                release := Action{text:"Release Control"}
                handback := Action{text:"Return arm" visible:false}
            }
            release_warning := Detail{text:"Release Control puts the robot into damped mode." visible:false}
            control_status := Detail{}
            arm_status := Detail{visible:false}
            Row{
                tracking_lamp := Lamp{}
                tracking_text := Detail{text:"Waiting for XR tracking"}
                source := Field{empty_text:"XR source ID (optional)"}
                calibrate := Action{text:"Calibrate XR"}
            }

            guided_section := Section{text:"Guided Episode"}
            step := Label{
                width:Fill max_lines:0
                draw_text +:{
                    light:instance(0.0)
                    text_style:mod.widgets.ux.TEXT_TITLE{}
                    get_color:fn(){ return mix(#xFFFFFF, #x1C1C1E, self.light) }
                }
            }
            step_list := Detail{}
            Buttons{
                abnormal := CheckBox{
                    text:"Abnormal episode"
                    draw_text +:{
                        light:instance(0.0)
                        get_color:fn(){ return mix(#xFFFFFF, #x1C1C1E, self.light) }
                    }
                }
                start := Action{text:"Start Recording"}
                mark := Action{text:"Mark Step"}
                stop := Action{text:"Stop Recording"}
                retry := Action{text:"Retry Recorder Command"}
                abandon := Action{text:"Abandon Wait"}
            }
            recorder_timeout := Detail{visible:false}
            recorder_status := Detail{}
            gesture_refusal := Detail{visible:false}
            thumbs := View{
                width:Fill height:Fit flow:Flow.Right{wrap:true} spacing:12.0 visible:false
                thumb_card0 := ThumbCard{
                    ThumbFrame{thumb0 := Image{width:280.0 height:210.0 fit:ImageFit.Smallest visible:false}}
                    ThumbFooter{
                        thumb_label0 := ThumbName{}
                        thumb_rate0 := ThumbRate{}
                    }
                }
                thumb_card1 := ThumbCard{
                    ThumbFrame{thumb1 := Image{width:280.0 height:210.0 fit:ImageFit.Smallest visible:false}}
                    ThumbFooter{
                        thumb_label1 := ThumbName{}
                        thumb_rate1 := ThumbRate{}
                    }
                }
                thumb_card2 := ThumbCard{
                    ThumbFrame{thumb2 := Image{width:280.0 height:210.0 fit:ImageFit.Smallest visible:false}}
                    ThumbFooter{
                        thumb_label2 := ThumbName{}
                        thumb_rate2 := ThumbRate{}
                    }
                }
                thumb_card3 := ThumbCard{
                    ThumbFrame{thumb3 := Image{width:280.0 height:210.0 fit:ImageFit.Smallest visible:false}}
                    ThumbFooter{
                        thumb_label3 := ThumbName{}
                        thumb_rate3 := ThumbRate{}
                    }
                }
            }
            Row{
                live_view := Action{text:"Open Live View"}
                live_view_status := Detail{}
            }
            preview_section := Section{text:"Episode Preview"}
            Row{
                camera := Choice{width:150.0 labels:["All cameras"]}
                scrub := Slider{
                    width:Fill height:32.0
                    min:0.0 max:1.0 default:0.0
                    text_input:TextInput{visible:false width:0.0 height:0.0}
                    draw_bg +:{
                        light:instance(0.0)
                        pixel:fn(){
                            let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                            let cy = self.rect_size.y * 0.5
                            let pad = 8.0
                            let track_w = max(1.0, self.rect_size.x - pad * 2.0)
                            let track_h = 4.0
                            // Track
                            sdf.box(pad, cy - track_h * 0.5, track_w, track_h, 2.0)
                            let track_en = mix(#x343440, #xDCDCE4, self.light)
                            let track_dis = mix(#x22222A, #xE8E8EE, self.light)
                            sdf.fill(mix(track_en, track_dis, self.disabled))
                            // Active progress fill (only when enabled & > 0)
                            let fill_w = self.slide_pos * track_w * (1.0 - self.disabled)
                            if fill_w > 0.5 {
                                sdf.box(pad, cy - track_h * 0.5, max(track_h, fill_w), track_h, 2.0)
                                sdf.fill(mix(#x0A84FF, #x0066CC, self.light))
                            }
                            // Handle knob
                            let kx = pad + self.slide_pos * track_w
                            let kr = mix(mix(5.5, 6.5, max(self.hover, self.drag)), 4.5, self.disabled)
                            let accent = mix(#x0A84FF, #x0066CC, self.light)
                            sdf.circle(kx, cy, kr)
                            sdf.fill_keep(mix(mix(#xF5F5F7, #xFFFFFF, self.light), mix(#x3A3A46, #xD0D0DA, self.light), self.disabled))
                            sdf.stroke(mix(accent, mix(#x4E4E5E, #xBDBDC8, self.light), self.disabled), 1.4)
                            return sdf.result
                        }
                    }
                }
                frame_count := Detail{width:Fit}
            }
            preview := Image{width:320.0 height:240.0 visible:false}
            Row{
                upload := Action{text:"Keep & Upload"}
                discard := Action{text:"Discard & Retry"}
                review := Action{text:"Open in Cloud Reviewer"}
            }
            kept_take := View{
                visible:false width:Fill height:Fit flow:Down spacing:4.0
                kept_take_text := Detail{}
                // Read-only text can still be selected and copied.
                kept_take_command := TextInput{
                    width:Fill height:Fit flow:Flow.Right{wrap:true}
                    is_multiline:true is_read_only:true empty_text:""
                }
            }
            message := Detail{}
        }
    }
}

/// The recovery hint. Its draw pass records the prompt it showed: a click on E-Stop confirms a
/// prompt only when a draw pass before its press showed that same prompt (P0-C).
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

/// What an event did to E-Stop.
#[derive(Clone, Debug, Default)]
enum EstopAction {
    #[default]
    None,
    /// It was pressed: stop, whatever comes next.
    Stop,
    /// A clean click, begun with the hint for this recovery prompt on screen, ended on it.
    Confirm(String),
}

/// A mouse button or finger that is down.
struct Pointer {
    digit: DigitId,
    /// It pressed E-Stop, and nothing has ended that press since.
    on_estop: bool,
    /// The recovery prompt it confirms if it is let go on E-Stop with nothing in between.
    confirms: Option<String>,
}

/// Every drop-down of the page.
const LISTS: [&[LiveId]; 3] = [ids!(task_picker), ids!(mode), ids!(camera)];
// Makepad keeps an open list this far from the window's edges.
const LIST_MARGIN: f64 = 4.0;

/// The page. It looks at every event before its widgets do, and keeps two rules:
/// - A pointer that lands on E-Stop stops the robot in that very event. Makepad would give the
///   press to an open list, a coasting page or a widget that another finger holds, and tells of a
///   click only at the release. So the page reads the raw event and leaves nothing to the button
///   but its looks and its keys.
/// - At most one list is open, the one that opened last, and none while a pointer holds E-Stop or
///   the page is hidden. Makepad tells a drop-down that a finger holds of every other pointer that
///   lands, wherever that is, and it opens. One menu draws all the lists: two in a frame can panic.
#[derive(Script, ScriptHook, Widget)]
pub struct OrchestrationPage {
    #[deref]
    view: View,
    #[rust]
    pointers: Vec<Pointer>,
    /// The height of the window the page was last drawn in.
    #[rust]
    window_height: f64,
    /// The drop-down whose list was height-limited last, with its max height.
    #[rust]
    limited: Option<(WidgetUid, f64)>,
    /// Per-dropdown cache of (flush width, light theme, reload generation) last applied to
    /// `popup_menu` while the list was closed. Updating `popup_menu` only while closed preserves
    /// Makepad's open-popup scroll position (so a selected row stays in view).
    #[rust]
    popup_sized: HashMap<WidgetUid, (f64, bool, u64)>,
}

impl OrchestrationPage {
    /// Drop the pointers that lifted without an event for it.
    fn drop_lifted_unseen(&mut self, event: &Event) {
        let mouse: DigitId = live_id!(mouse).into();
        match event {
            // It is pressed again.
            Event::MouseDown(down) if down.button.is_primary() => {
                self.pointers.retain(|pointer| pointer.digit != mouse);
            }
            // An update lists every finger that is down.
            Event::TouchUpdate(update) => self.pointers.retain(|pointer| {
                let is_it = |touch: &TouchPoint| {
                    pointer.digit == live_id_num!(touch, touch.uid).into()
                        && touch.state != TouchState::Start
                };
                pointer.digit == mouse || update.touches.iter().any(is_it)
            }),
            _ => {}
        }
    }

    /// Follow the pointers through an event. Returns whether one landed on E-Stop, drawn at
    /// `estop`, and the recovery prompt that one let go on it confirms.
    fn follow(&mut self, cx: &Cx, event: &Event, estop: Option<Rect>) -> (bool, Option<String>) {
        let over = |at: Vec2d| estop.is_some_and(|rect| rect.contains(at));
        let mouse: DigitId = live_id!(mouse).into();
        // Where pointers land, and whether the platform said so.
        let mut landed: Vec<(DigitId, Vec2d, bool)> = Vec::new();
        let mut lifted: Vec<(DigitId, Option<Vec2d>)> = Vec::new();
        // An open menu, of this page or another, may hide the hint: nothing is confirmed then.
        let is_covered = cx.fingers.sweep_lock_area().is_some();
        if is_covered {
            self.spoil(|_| true);
        }
        match event {
            Event::MouseDown(down) => {
                self.spoil(|_| true);
                if down.button.is_primary() {
                    landed.push((mouse, down.abs, true));
                }
            }
            Event::MouseUp(up) => {
                self.spoil(|digit| digit != mouse);
                if up.button.is_primary() {
                    lifted.push((mouse, Some(up.abs)));
                }
            }
            Event::FingerCancel(cancel) => {
                self.spoil(|digit| digit == cancel.digit_id);
                // Another widget that takes a press over sends one too, with the pointer still down.
                if cx.fingers.press_taken_away(cancel.digit_id) {
                    self.forget(|digit| digit == cancel.digit_id);
                }
            }
            Event::TouchUpdate(update) => {
                for touch in &update.touches {
                    let digit = live_id_num!(touch, touch.uid).into();
                    let known = self.pointers.iter().any(|pointer| pointer.digit == digit);
                    match touch.state {
                        TouchState::Start => landed.push((digit, touch.abs, true)),
                        // It landed where the page gets no events.
                        TouchState::Stable if !known => self.pointers.push(Pointer {
                            digit,
                            on_estop: false,
                            confirms: None,
                        }),
                        // Of all that a finger does within a frame, only the last is reported: a tap
                        // comes as its end alone, and a finger that lands and moves as a move.
                        _ if !known => landed.push((digit, touch.abs, false)),
                        _ => {}
                    }
                    match touch.state {
                        TouchState::Stop => lifted.push((digit, Some(touch.abs))),
                        TouchState::Cancel => lifted.push((digit, None)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        if !landed.is_empty() {
            self.spoil(|_| true);
        }
        let is_clean = landed.len() == 1 && !is_covered && !self.holds_estop();
        let mut pressed = false;
        for (digit, at, seen) in landed {
            let on_estop = over(at);
            pressed |= on_estop;
            let confirms = if on_estop && seen && is_clean {
                self.drawn_prompt(cx)
            } else {
                None
            };
            self.pointers.push(Pointer {
                digit,
                on_estop,
                confirms,
            });
        }
        let mut confirmed = None;
        for (digit, at) in lifted {
            let index = self.pointers.iter().position(|it| it.digit == digit);
            let pointer = index.map(|index| self.pointers.swap_remove(index));
            if at.is_some_and(over) {
                confirmed = confirmed.or(pointer.and_then(|pointer| pointer.confirms));
            }
        }
        (pressed, confirmed)
    }

    /// The presses of these pointers confirm nothing any more.
    fn spoil(&mut self, which: impl Fn(DigitId) -> bool) {
        for pointer in self.pointers.iter_mut().filter(|it| which(it.digit)) {
            pointer.confirms = None;
        }
    }

    /// These pointers do not hold E-Stop any more, though they may still be down.
    fn forget(&mut self, which: impl Fn(DigitId) -> bool) {
        self.spoil(&which);
        for pointer in self.pointers.iter_mut().filter(|it| which(it.digit)) {
            pointer.on_estop = false;
        }
    }

    /// A click that would confirm the recovery prompt is under way: its release is still to come.
    fn holds_confirming(&self) -> bool {
        self.pointers
            .iter()
            .any(|pointer| pointer.confirms.is_some())
    }

    fn holds_estop(&self) -> bool {
        self.pointers.iter().any(|pointer| pointer.on_estop)
    }

    /// The recovery prompt the last draw pass showed.
    fn drawn_prompt(&self, cx: &Cx) -> Option<String> {
        self.view
            .widget(cx, ids!(recover_hint))
            .borrow::<RecoverHint>()
            .and_then(|hint| hint.drawn.clone())
    }

    /// The drop-downs whose list is open.
    fn open_lists(&self, cx: &Cx) -> Vec<WidgetRef> {
        LISTS
            .into_iter()
            .map(|path| self.view.widget(cx, path))
            .filter(|list| {
                let mut node = a11y_tree::Node::default();
                if let Some(list) = list.borrow::<DropDown>() {
                    list.semantics(cx, &mut node);
                }
                node.states.contains(a11y_tree::States::EXPANDED)
            })
            .collect()
    }

    fn close_lists(cx: &mut Cx, lists: &[WidgetRef]) {
        for list in lists {
            if let Some(mut list) = list.borrow_mut::<DropDown>() {
                list.set_closed(cx);
            }
        }
    }

    /// Size and theme each closed drop-down's `popup_menu` before any pointer event can open it,
    /// so the popup opens flush with its trigger without replacing `popup_menu` mid-open (which
    /// would reset Makepad's scroll-to-selected state).
    fn sync_closed_list_popups(&mut self, cx: &mut Cx) {
        let light = light_mode() >= 0.5;
        let gen = cx.reload_generation;
        for path in LISTS {
            let mut list = self.view.widget(cx, path);
            if list.is_empty() {
                continue;
            }
            let is_open = {
                let mut node = a11y_tree::Node::default();
                if let Some(dd) = list.borrow::<DropDown>() {
                    dd.semantics(cx, &mut node);
                }
                node.states.contains(a11y_tree::States::EXPANDED)
            };
            if is_open {
                continue;
            }
            let face = list.area().rect(cx);
            if face.size.x <= 0.0 {
                continue;
            }
            let width = face.size.x.round().max(150.0);
            let key = (width, light, gen);
            if self.popup_sized.get(&list.widget_uid()) == Some(&key) {
                continue;
            }
            self.popup_sized.insert(list.widget_uid(), key);
            if light {
                script_apply_eval!(cx, list, {
                    popup_menu: mod.widgets.OrchestrationPopupLight{ width: #(width) }
                });
            } else {
                script_apply_eval!(cx, list, {
                    popup_menu: mod.widgets.OrchestrationPopupDark{ width: #(width) }
                });
            }
        }
    }

    /// Keep the open list clear of the E-Stop bar. It hangs under its drop-down, or over it where
    /// there is more room; Makepad counts the room above up to the window's edge, but the bar ends
    /// it earlier. Called between frames, when every rect is final.
    fn limit_list(&mut self, cx: &mut Cx, open: Option<WidgetRef>) {
        let Some(mut list) = open else {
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
}

impl Widget for OrchestrationPage {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let uid = self.widget_uid();
        let shown = self.view.visible();
        let button = self.view.button(cx, ids!(estop));
        let area = button.area();
        let estop = (shown && area.is_valid(cx)).then(|| area.clipped_rect(cx));
        self.drop_lifted_unseen(event);
        let was_held = self.holds_estop();
        let (pressed, confirmed) = self.follow(cx, event, estop);
        if !shown {
            self.forget(|_| true);
        }
        if pressed {
            let open = self.open_lists(cx);
            if let Some(list) = open.first() {
                if let Event::TouchUpdate(update) = event {
                    // The other fingers that land now meant the list, not what it uncovers.
                    for touch in &update.touches {
                        let on_estop = estop.is_some_and(|rect| rect.contains(touch.abs));
                        if touch.state == TouchState::Start && !on_estop {
                            touch.handled.set(list.area());
                        }
                    }
                }
                Self::close_lists(cx, &open);
            }
            if button.borrow().is_some_and(|button| button.enabled()) {
                cx.widget_action(uid, EstopAction::Stop);
            }
        }
        if let Some(prompt) = confirmed {
            cx.widget_action(uid, EstopAction::Confirm(prompt));
        }

        self.sync_closed_list_popups(cx);
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        let by_pointer = matches!(
            event,
            Event::MouseDown(_) | Event::MouseUp(_) | Event::TouchUpdate(_)
        );
        // The button itself tells of a key or a screen reader.
        if !by_pointer && (button.pressed(&actions) || button.clicked(&actions)) {
            self.spoil(|_| true);
            if button.clicked(&actions) {
                cx.widget_action(uid, EstopAction::Stop);
            }
        }
        cx.extend_actions(actions);

        let held = was_held || pressed || self.holds_estop();
        // The list that opened last has the sweep lock.
        let last = cx.fingers.sweep_lock_area();
        let may_stay = |list: &WidgetRef| shown && !held && Some(list.area()) == last;
        let (mut open, close): (Vec<_>, Vec<_>) =
            self.open_lists(cx).into_iter().partition(may_stay);
        Self::close_lists(cx, &close);
        self.limit_list(cx, open.pop());
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.window_height = cx.current_pass_size().y;
        self.view.draw_walk(cx, scope, walk)
    }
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

/// A take that the recorder was told to end and maybe never did. The page goes on as after an
/// error of the recorder, so that nothing waits for it, the arm least of all.
struct LostTake {
    /// As it waited for its end: what the recorder says of it later still counts.
    session: GuidedCollectionSession,
    /// What went wrong; none if the recorder just didn't answer.
    why: Option<String>,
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
                // With an error, IDLE only says that the recorder does not have the episode. The
                // other commands' states prove by themselves that it was done.
                RecorderCmd::DiscardEpisode { .. } => {
                    status.state == RecorderState::Idle && status.error.is_none()
                }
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

    fn phase_note(&self, now: Instant, language: Language) -> &'static str {
        match (self.fresh_robot(now).map(|robot| robot.phase), language) {
            (Some(GatePhase::Approach), Language::English) => " · Approaching (对位中)",
            (Some(GatePhase::Approach), Language::Chinese) => " · 渐入对位中",
            (Some(GatePhase::Follow), Language::English) => " · Following",
            (Some(GatePhase::Follow), Language::Chinese) => " · 跟随中",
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
                && robot.mode.granted.text() == Some(mode_id.as_str())
        })
    }

    /// The robot driver's fault, from a fresh `robot.state`.
    fn robot_fault(&self, now: Instant) -> Option<&str> {
        self.fresh_robot(now)?.robot.as_ref()?.fault.text()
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

/// A press of E-Stop. If it becomes a confirming click, its plain stop is not the one that counts:
/// a robot in a fault confirms only the stop that names the recovery prompt.
#[derive(Clone, Copy)]
struct EstopPress {
    at: Instant,
    /// The page already showed an unconfirmed stop, and goes on doing so.
    was_unconfirmed: bool,
    /// The generation of the stop that names the prompt, once the click sent it.
    naming: Option<u64>,
    /// When the gateway said that this stop was confirmed. The robot's next message decides.
    answered: Option<Instant>,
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
    /// True once a Cloud task list load succeeded (even if 0 tasks came back).
    cloud_tasks_loaded: bool,
    selected: usize,
    camera: usize,
    scrub: f64,
    preview_dirty: bool,
    live: LiveThumbnails,
    live_generation: u64,
    live_view: Option<LiveView>,
    cloud_status: String,
    control_status: String,
    message: String,
    mode_labels: Vec<String>,
    mode_values: Vec<TeleopMode>,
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
    /// The last request was a Stand / Reset or a Release Control.
    ending_teleop: bool,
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
    /// Why the last VR gesture was refused, and when.
    gesture_refusal: Option<(String, Instant)>,
    /// The language of the host, as of its last sync.
    language: Language,
    /// Last (language, style reload generation) applied to static widget captions and placeholders.
    applied_language: Option<(Language, u64)>,
    /// Last (light, style reload generation) applied to themed fields and dropdowns.
    applied_theme: Option<(bool, u64)>,
    /// Cached (light, enabled, active, accent_kind, reload_generation) per action button.
    button_visuals: HashMap<LiveId, (bool, bool, bool, u8, u64)>,
    /// The last discarded take, if the recorder kept it, until the next recording.
    kept_take: Option<KeptTake>,
    /// The recorder answered the Discard of this episode that it does not have it.
    discard_unconfirmed: Option<String>,
    /// The last take that was lost; `lost_take` says if it is still Studio's.
    lost: Option<LostTake>,
    /// The last take that was lost and came back; `came_back` says if it is still Studio's.
    back: Option<LostTake>,
    /// The robot that Studio connected to last, and what it remembers of each.
    watched_robot: String,
    memories: HashMap<String, RobotMemory>,
    /// When the robot link last came up.
    connected_at: Option<Instant>,
    estop_press: Option<EstopPress>,
    /// The Enable under which teleop was last enabled, and the gate's newest word on why it stopped
    /// forwarding under one.
    teleop_mode_id: Option<String>,
    mode_lost: Option<ModeLost>,
}

impl OrchestrationPanel {
    fn template(vm: &mut ScriptVm) -> ScriptValue {
        script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* OrchestrationPage{} })
    }
    pub fn new(vm: &mut ScriptVm) -> Self {
        let value = Self::template(vm);
        Self {
            root: WidgetRef::script_from_value(vm, value),
            model: ScreenModel::default(),
            tasks: Vec::new(),
            cloud_tasks_loaded: false,
            selected: 0,
            camera: 0,
            scrub: 1.0,
            preview_dirty: true,
            live: LiveThumbnails::default(),
            live_generation: 0,
            live_view: None,
            cloud_status: String::new(),
            control_status: String::new(),
            message: String::new(),
            mode_labels: Vec::new(),
            mode_values: Vec::new(),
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
            ending_teleop: false,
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
            gesture_refusal: None,
            language: Language::default(),
            applied_language: None,
            applied_theme: None,
            button_visuals: HashMap::new(),
            kept_take: None,
            discard_unconfirmed: None,
            lost: None,
            back: None,
            watched_robot: String::new(),
            memories: HashMap::new(),
            connected_at: None,
            estop_press: None,
            teleop_mode_id: None,
            mode_lost: None,
        }
    }

    fn memory(&mut self) -> &mut RobotMemory {
        self.memories.entry(self.watched_robot.clone()).or_default()
    }

    fn remembers(&self, what: impl FnOnce(&RobotMemory) -> bool) -> bool {
        self.memories.get(&self.watched_robot).is_some_and(what)
    }

    /// What the page knows about the robot's safety. Every message and every press was stamped
    /// with the page's clock.
    fn facts(&self, now: Instant) -> Facts<'_> {
        let since = |at: Instant| now.saturating_duration_since(at);
        let state = self
            .model
            .robot
            .as_ref()
            .map(|(state, at)| (state, since(*at)));
        let memory = self.memories.get(&self.watched_robot);
        let teleop_mode_id = self.teleop_mode_id.as_deref();
        Facts {
            // Without a message since Connect, or with one that leaves it out, what the robot was
            // before; at first its advert tells.
            is_rnc1: state.is_some_and(|(state, _)| state.robot.is_some())
                || memory
                    .and_then(RobotMemory::sends_report)
                    .unwrap_or_else(|| state.is_none() && self.model.supports_handback()),
            connected: (self.model.arp != ArpState::Disconnected)
                .then(|| self.connected_at.map_or(Duration::ZERO, since)),
            state,
            heard: memory
                .and_then(RobotMemory::heard)
                .map(|(age, at)| (age, since(at))),
            left_mode_before: self.remembers(RobotMemory::left_mode),
            arm: memory.map_or(Arm::Unknown, RobotMemory::arm),
            stop_unconfirmed: self.remembers(RobotMemory::stop_unconfirmed),
            was_reset_since: self
                .model
                .robot
                .as_ref()
                .is_some_and(|(_, at)| self.remembers(|memory| memory.was_reset_since(*at))),
            stop_changed: self.model.robot.as_ref().is_some_and(|(state, at)| {
                self.remembers(|memory| memory.stop_changed(state, *at))
            }),
            answers_stop: self.model.robot.as_ref().is_some_and(|(state, at)| {
                self.remembers(|memory| memory.answers_stop(state, *at))
            }),
            confirming: self.confirming(now),
            teleop_enabled: self.model.arp == ArpState::TeleopEnabled,
            enable_pending: self.model.pending_enable.is_some(),
            ending_teleop: self.control_busy && self.ending_teleop,
            lost_because: self
                .mode_lost
                .as_ref()
                .filter(|lost| Some(lost.mode_id.as_str()) == teleop_mode_id)
                .and_then(|lost| lost.reason.as_deref()),
        }
    }

    /// A confirming click on E-Stop is under way: held, but not for long, or let go with its
    /// naming stop not answered yet, or confirmed by the gateway with the robot's own word still
    /// to come.
    fn confirming(&self, now: Instant) -> bool {
        self.estop_press.is_some_and(|press| {
            if let Some(answered) = press.answered {
                let robot = self.model.robot.as_ref();
                // If none comes, the robot's driver is silent soon.
                return !press.was_unconfirmed && robot.is_some_and(|(_, at)| *at <= answered);
            }
            !press.was_unconfirmed
                && match press.naming {
                    Some(generation) => self
                        .control
                        .as_ref()
                        .is_some_and(|control| control.generation() == generation),
                    None => {
                        now.saturating_duration_since(press.at) <= ROBOT_STATE_FRESH
                            && self
                                .root
                                .borrow::<OrchestrationPage>()
                                .is_some_and(|page| page.holds_confirming())
                    }
                }
        })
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
        let mut cameras = vec![said(self.language, "All cameras", "全部相机").to_string()];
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
        let now = Instant::now();
        self.memory().lost_touch(now);
        self.estop_press = None;
        self.control = Some(control);
        self.watch(robot_id, now);
        self.control_request(ControlAction::Connect)
    }

    /// The page is about this robot from now on. A new connection says itself what robot this is
    /// and how it is; until then only what Studio remembers of it counts.
    fn watch(&mut self, robot_id: String, now: Instant) {
        // An unconfirmed stop stays so without the message that says it.
        if matches!(
            safety(&self.facts(now)),
            Some(Safety::StopUnconfirmed { .. })
        ) {
            self.memory().keep_alarm(now);
        }
        self.model.capabilities = None;
        self.model.robot = None;
        self.connected_at = None;
        self.watched_robot = robot_id;
        self.memory().connects();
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
        let ends_teleop = matches!(action, ControlAction::Reset | ControlAction::Release);
        self.control
            .as_ref()
            .ok_or("Connect to the robot gateway first")?
            .request(action)?;
        if enables {
            self.enable_refusals.clear();
            self.memory().enable_sent(Instant::now());
        }
        if ends_handback {
            self.forget_handback();
        }
        self.ending_teleop = ends_teleop;
        self.control_busy = true;
        self.control_status = "Waiting for the robot…".into();
        Ok(())
    }

    fn enable(&mut self, mode: TeleopMode, now: Instant) -> Result<(), String> {
        if driver_silent(&self.facts(now)) {
            return Err(
                "The robot driver does not respond. Wait for it before enabling teleop".into(),
            );
        }
        self.control_request(ControlAction::Enable(mode))
    }

    /// The hand-back is over or another robot answers: its progress says nothing any more.
    fn forget_handback(&mut self) {
        self.handback_id = None;
        self.handback_progress = None;
    }

    /// Stop the robot when E-Stop is pressed. A confirming click stops it once more when it ends, if
    /// the prompt it names is still the gate's current one.
    fn estop_actions(&mut self, cx: &mut Cx, actions: &Actions) -> Option<Result<(), String>> {
        let mut stopped = None;
        for action in actions.filter_widget_actions_cast::<EstopAction>(self.root.widget_uid()) {
            match action {
                EstopAction::Stop => {
                    let now = Instant::now();
                    // The page holds the new press already: it says nothing about the last one,
                    // unless that one's naming stop is still on its way.
                    self.estop_press = self.estop_press.filter(|press| press.naming.is_some());
                    let before = safety(&self.facts(now));
                    self.estop_press = Some(EstopPress {
                        at: now,
                        was_unconfirmed: matches!(before, Some(Safety::StopUnconfirmed { .. })),
                        naming: None,
                        answered: None,
                    });
                    stopped = Some(self.emergency_stop(cx));
                }
                EstopAction::Confirm(prompt) => {
                    let robot = self.model.robot.as_ref();
                    let current = robot.and_then(|(robot, _)| robot.recover_prompt());
                    // A message may have taken the hint away since it was drawn: once the robot
                    // has left the allowed mode, nothing is confirmed.
                    let left = self.remembers(RobotMemory::left_mode);
                    // Only the gateway's stop can name a prompt.
                    if current == Some(prompt.as_str()) && !left && self.control.is_some() {
                        stopped = Some(self.stop_robot(cx, Some(prompt)));
                        let naming = self.control.as_ref().map(ControlLink::generation);
                        if let Some(press) = &mut self.estop_press {
                            press.naming = naming;
                        }
                    }
                }
                EstopAction::None => {}
            }
        }
        stopped
    }

    /// The plain stop: E-Stop pressed, or a gate latch that Studio follows.
    fn emergency_stop(&mut self, cx: &mut Cx) -> Result<(), String> {
        self.stop_robot(cx, None)
    }

    /// `confirms` is the recovery prompt this stop names.
    fn stop_robot(&mut self, cx: &mut Cx, confirms: Option<String>) -> Result<(), String> {
        self.model.latch_stop();
        self.handback_confirm_until = None;
        if self.model.arp != ArpState::Disconnected {
            self.model.arp = ArpState::Estopped;
        }
        // The robot's gate repeats it: only with this id does a message confirm this stop.
        let stop_id = new_stop_id();
        let result = if let Some(control) = &self.control {
            match confirms {
                Some(prompt) => control.confirm_stop(stop_id.clone(), prompt),
                None => control.stop(stop_id.clone()),
            }
            self.memory().stop_sent(&stop_id, Instant::now());
            self.control_busy = true;
            self.control_status = "E-stop requested. Waiting for the robot to confirm…".into();
            Ok(())
        } else if let Some(link) = &self.recorder {
            let now = Instant::now();
            let robot_id = self.robot_id(cx, link);
            let sent = link.emergency_stop(robot_id.clone(), stop_id.clone());
            let sent = sent.map(|pending| {
                self.telemetry_stop = Some(pending);
                self.control_status = "Sending E-stop over Zenoh…".into();
            });
            if robot_id != self.watched_robot {
                // The page listened to another robot, whose word says nothing about this one.
                if let Some(link) = &mut self.recorder {
                    link.unwatch_robot();
                }
                self.watch(robot_id, now);
            }
            // Nothing answers this one: only the robot's own report can confirm it.
            self.memory().stop_sent(&stop_id, now);
            self.memory().stop_ended(false, now);
            sent
        } else {
            Err(said(
                self.language,
                "The robot stop is unconfirmed. Connect telemetry or use the robot's E-stop",
                "机器人急停尚未确认。请连接遥测或使用机器人实体急停",
            )
            .into())
        };
        let recorder = self.stop_episode_if_active();
        result.and(recorder)
    }

    /// `at` is when the gate made the message, as far as Studio can tell.
    fn apply_robot_state(&mut self, cx: &mut Cx, msg: RobotStateMsg, at: Instant) {
        // A newer one overtook it, maybe before this connection.
        if !self.memory().admits(&msg) {
            return;
        }
        self.memory().see(&msg, at);
        // Only this Studio's hand-back id counts; another id's report is ignored.
        if let (Some(id), Some(report)) = (&self.handback_id, msg.handback.value()) {
            if &report.id == id {
                self.handback_progress = Some(report.clone());
            }
        }
        self.model.robot = Some((msg, at));
        if self.model.gate_latched(at) {
            self.follow_gate_latch(cx);
        }
    }

    fn take_robot_state(&mut self, cx: &mut Cx, arrived: ArrivedState) {
        for stop_id in &arrived.stops {
            self.memory().gate_named(stop_id);
        }
        let under_way = arrived.received.saturating_duration_since(arrived.at);
        if under_way <= ROBOT_STATE_FRESH {
            self.apply_robot_state(cx, arrived.state, arrived.at);
        } else if self.memory().admits(&arrived.state) {
            // Too old to say how the robot is, but its driver may have taken the arm.
            self.memory().see_arm_held(&arrived.state);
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
            && !driver_silent(&self.facts(now))
            && self.model.fresh_robot(now).is_some_and(|robot| {
                robot.gate_state == GateState::Leased
                    && robot.arm_mode.text() == Some("arm_sdk")
                    && robot.robot.as_ref().is_none_or(|report| {
                        !report.freeze.is_unknown() && report.freeze.text() != Some("unconfirmed")
                    })
            })
    }

    /// Return arm: the first click asks for confirmation; only Confirm return arm within
    /// `HANDBACK_CONFIRM_WINDOW` sends the hand-back.
    fn return_arm(&mut self, now: Instant) -> Result<(), String> {
        let confirming = self.handback_confirm_until.take();
        if !self.can_handback(now) {
            return Err(said(
                self.language,
                "Return arm needs the lease with teleop stopped (Stand / Reset), \
                 no E-stop and the arm in arm_sdk",
                "交还机械臂需要已获取控制权、遥操已停止（站立 / 复位）、未处于急停，且手臂处于 arm_sdk 模式",
            )
            .into());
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
        let prefix = said(
            self.language,
            GATE_LATCH_MESSAGE,
            "机器人安全闸门已触发急停（租约、看门狗或 VR 急停）。确认安全后请点「站立 / 复位」。",
        );
        self.message = match self.emergency_stop(cx) {
            Ok(()) => prefix.into(),
            Err(error) => match self.language {
                Language::English => format!("{prefix}. {error}"),
                Language::Chinese => format!("{prefix} {error}"),
            },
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
    /// itself last reported; what the gesture then does comes from Studio's own session. Unless
    /// that has no take to decide on, it must be about that take: the recorder may report another
    /// one meanwhile, such as an older take whose upload has just ended.
    fn toggle_gesture(
        &self,
        toggle: bool,
        context: Option<&GestureContext>,
        now: Instant,
    ) -> Result<GestureCommand, String> {
        let recorder = context
            .map(|context| self.pressed_recorder_state(context, now))
            .transpose()?;
        let ours = self
            .model
            .session
            .as_ref()
            .map(GuidedCollectionSession::episode_uuid);
        let has_take = !matches!(
            self.model.state(),
            GuidedState::Idle | GuidedState::Uploaded
        );
        if context.is_some_and(|context| has_take && context.episode_uuid.as_deref() != ours) {
            return Err("it was pressed on another episode".into());
        }
        match (self.model.state(), toggle) {
            (GuidedState::Idle | GuidedState::Uploaded, true) => {
                if let Some(busy) = recorder.filter(|state| {
                    !matches!(
                        state,
                        RecorderState::Idle | RecorderState::Uploaded | RecorderState::Error
                    )
                }) {
                    return Err(match self.language {
                        Language::English => format!("the recorder is busy ({})", recorder_wire(busy)),
                        Language::Chinese => format!("录制器正忙（{}）", recorder_wire(busy)),
                    });
                }
                if self.can_start(now) {
                    return Ok(GestureCommand::Start);
                }
                Err(self
                    .model
                    .robot_state_refusal(now)
                    .map(|msg| localize_status_message(self.language, msg))
                    .unwrap_or_else(|| {
                        said(
                            self.language,
                            "enable teleop and check XR tracking before recording",
                            "录制前请先启用遥操并检查 XR 追踪",
                        )
                        .into()
                    }))
            }
            (GuidedState::Recording, true) => Ok(GestureCommand::Stop),
            (GuidedState::Recording, false) => Ok(GestureCommand::StopThenDiscard),
            (GuidedState::ReviewReady, true) => Ok(GestureCommand::Upload),
            (GuidedState::ReviewReady | GuidedState::Error, false) => Ok(GestureCommand::Discard),
            (state, _) => Err(match self.language {
                Language::English => format!(
                    "nothing to do for it now ({})",
                    state_label(state, self.model.local_dataset(), self.language)
                ),
                Language::Chinese => format!(
                    "当前状态无可执行的动作（{}）",
                    state_label(state, self.model.local_dataset(), self.language)
                ),
            }),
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
        self.discard_unconfirmed = None;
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
        if let Some(pending) = &self.pending_episode {
            if self.ends_recording(pending) {
                let seen = self.last_recorder_status.as_ref();
                let silent = seen.map(|(_, seen)| now.saturating_duration_since(*seen));
                let hands_back = self.model.supports_handback();
                return Some(stop_timeout_text(self.language, silent, hands_back));
            }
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

    /// Abandon Wait gives up on the recorder only once the banner says why: a take that is given
    /// up may come back with more in it.
    fn can_abandon(&self, now: Instant) -> bool {
        self.recorder_timeout(now).is_some() || self.can_close_review()
    }

    /// The recorder does not have the take under review, so no Discard can end that review.
    fn can_close_review(&self) -> bool {
        self.pending_episode.is_none()
            && matches!(
                self.model.state(),
                GuidedState::ReviewReady | GuidedState::Error
            )
            && self.discard_unconfirmed.as_deref()
                == self
                    .model
                    .session
                    .as_ref()
                    .map(GuidedCollectionSession::episode_uuid)
    }

    fn abandon_recorder_wait(&mut self) {
        if self.can_close_review() {
            // As after a Discard, but the recorder is not asked again.
            if let Ok(discard) = self.model.prepare(EpisodeAction::Discard, Instant::now()) {
                self.model.commit(discard, Instant::now());
            }
            self.discard_unconfirmed = None;
            self.preview_dirty = true;
            self.message = said(
                self.language,
                "Review closed in Studio only. The recorder did not confirm the discard",
                "只在 Studio 里结束了这次审核。录制器没有确认丢弃",
            )
            .into();
            return;
        }
        self.message = "Stopped waiting. A command already sent may still take effect.".into();
        if let Some(pending) = self.pending_episode.take() {
            if self.ends_recording(&pending) {
                // The status line says what became of it.
                self.lose_take(pending.session, None);
                self.message.clear();
            } else if matches!(pending.command, RecorderCmd::StartEpisode { .. }) {
                self.abandoned_start = Some(pending);
            }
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
    }

    /// The take that Studio holds was lost, and the recorder has said nothing of it since.
    fn lost_take(&self) -> Option<&LostTake> {
        let ours = self.model.session.as_ref()?;
        self.lost.as_ref().filter(|lost| {
            ours.state() == GuidedState::Error && ours.episode_uuid() == lost.session.episode_uuid()
        })
    }

    /// The take that Studio holds was lost and came back.
    fn came_back(&self) -> Option<&LostTake> {
        let ours = self.model.session.as_ref()?;
        self.back
            .as_ref()
            .filter(|back| ours.episode_uuid() == back.session.episode_uuid())
    }

    /// The take that is being recorded ends with this command.
    fn ends_recording(&self, pending: &PendingEpisode) -> bool {
        matches!(pending.command, RecorderCmd::StopEpisode { .. })
            && self.model.state() == GuidedState::Recording
    }

    /// The recorder did not end this take and maybe never will.
    fn lose_take(&mut self, session: GuidedCollectionSession, why: Option<String>) {
        let uuid = session.episode_uuid();
        let known = self.model.recorder.take();
        self.model.recorder = known.filter(|status| status.episode_uuid == uuid);
        let mut failed = session.clone();
        failed.apply_status(&RecorderStatus {
            state: RecorderState::Error,
            episode_uuid: uuid.into(),
            frame_count: 0,
            current_step_index: 0,
            max_skew_ms: 0.0,
            dropped_frames: 0,
            record_id: None,
            dataset_id: None,
            error: None,
            repeat: false,
        });
        self.model.session = Some(failed);
        self.lost = Some(LostTake { session, why });
    }

    /// The recorder says something of the take that was lost. It is still recording it: it gets the
    /// Stop again, but nothing waits for that. Or it has ended it: the take is back, and went on
    /// after the stop.
    fn hear_of_lost_take(&mut self, status: &RecorderStatus, now: Instant) {
        let Some(lost) = self.lost_take() else {
            return;
        };
        let uuid = lost.session.episode_uuid();
        if uuid != status.episode_uuid {
            return;
        }
        match status.state {
            RecorderState::Recording => {
                // Its repeats also say so while it packs a take that has ended.
                if status.repeat || self.pending_episode.is_some() || self.sending.is_some() {
                    return;
                }
                let session = lost.session.clone();
                let command = RecorderCmd::StopEpisode {
                    episode_uuid: uuid.into(),
                };
                let link = self.recorder.as_ref();
                if let Some(Ok(sending)) = link.map(|link| link.publish(command.clone())) {
                    self.sending = Some(sending);
                    self.pending_episode = Some(PendingEpisode { session, command });
                    self.command_sent_at = Some(now);
                }
            }
            // It doesn't have the take, or has discarded it.
            RecorderState::Idle => {}
            state => {
                let mut session = lost.session.clone();
                if matches!(state, RecorderState::Uploading | RecorderState::Uploaded) {
                    session.apply_status(&RecorderStatus {
                        state: RecorderState::ReviewReady,
                        ..status.clone()
                    });
                }
                self.model.session = Some(session);
                self.back = self.lost.take();
                self.session_status_seen = false;
                self.message.clear();
            }
        }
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
                    .map(task_picker_label)
                    .collect::<Vec<_>>();
                if labels.is_empty() {
                    labels.push(said(self.language, "No tasks", "暂无云端任务").into());
                }
                let dropdown = self.root.drop_down(cx, ids!(task_picker));
                dropdown.set_labels(cx, labels);
                dropdown.set_selected_item(cx, self.selected);
                self.tasks = tasks;
                self.cloud_tasks_loaded = true;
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
                    self.memory().lost_touch(now);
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
        self.remember(&update, now);
        let newly_estopped = update.state == ArpState::Estopped && !self.model.estopped;
        self.model.arp = update.state;
        if update.state == ArpState::Estopped {
            self.model.latch_stop();
        }
        if update.connected {
            self.model.capabilities = update.capabilities;
            if self.model.capabilities.is_some() {
                let has_it = self.model.supports_handback();
                self.memory().advertises_report(has_it);
            }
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
            (Ok(()), _) if self.model.pending_enable.is_some() => {
                Some(said(self.language, "Arm mode pending…", "手臂模式等待生效…").into())
            }
            (Ok(()), Some(ControlAction::RefuseEnable { reason, .. })) => Some(match self.language {
                Language::English => format!("Arm mode refused ({reason})"),
                Language::Chinese => format!("手臂模式被拒绝（{reason}）"),
            }),
            (Ok(()), Some(ControlAction::CancelEnable(_))) => {
                Some(said(self.language, "Arm mode timed out", "手臂模式切换超时").into())
            }
            (Err(error), Some(ControlAction::CancelEnable(_)))
                if self.enable_withdraw.0 >= ENABLE_WITHDRAW_TRIES =>
            {
                Some(match self.language {
                    Language::English => format!(
                        "Arm mode timed out and could not be withdrawn. {error}. \
                         Use Stand / Reset or Release Control"
                    ),
                    Language::Chinese => format!(
                        "手臂模式切换超时且无法撤回：{error}。请点击「站立 / 复位」或「释放控制权」"
                    ),
                })
            }
            (Err(error), Some(ControlAction::CancelEnable(_))) => Some(match self.language {
                Language::English => format!("Arm mode timed out. {error}"),
                Language::Chinese => format!("手臂模式切换超时：{error}"),
            }),
            (Ok(()), Some(ControlAction::Handback)) => Some(if self.handback_id.is_some() {
                said(
                    self.language,
                    "Returning the arm to the robot's controller…",
                    "正在将机械臂交还给机器人控制器…",
                )
                .into()
            } else {
                said(
                    self.language,
                    "The arm is already with the robot's controller",
                    "机械臂已由机器人控制器接管",
                )
                .into()
            }),
            // A reconfirm Stop in FAULT: latched, but ESTOPPED follows only once the robot
            // re-confirms. Expected, not a lost link; the hint stays while the gate shows it.
            (Err(_), _) if update.stop_unconfirmed && in_fault && !update.stopping => Some(
                said(
                    self.language,
                    "Stop sent. The robot is in a fault and has not confirmed the E-stop yet",
                    "已发送急停。机器人处于故障状态，尚未确认急停",
                )
                .into(),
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
                    Some(ControlAction::Estop) | None => {
                        format!("{} {error}", ESTOP_INCOMPLETE[0])
                    }
                    // E.g. a Stand / Reset that did not get through: retrying it is safe.
                    Some(_) => format!("{} {error}", STILL_ESTOPPED[0]),
                }
            }
            Err(error) => error,
        };
        if let Some(note) = note {
            self.control_status = note;
        }
        newly_estopped
    }

    /// What an update says about the arm and about a stop, for later.
    fn remember(&mut self, update: &ControlUpdate, now: Instant) {
        if update.connected {
            self.connected_at = Some(now);
        }
        let stop_id = update.stop_id.as_deref();
        if let Some(stop_id) = stop_id {
            self.memory().newest_stop_is(stop_id);
        }
        match &update.action {
            Some(ControlAction::Enable(_)) => {
                self.memory().enable_answered(update.refused, now);
            }
            Some(ControlAction::RefuseEnable { reason, .. }) => {
                self.memory().enable_refused(reason);
            }
            Some(ControlAction::ConfirmEnable(mode_id)) if update.result.is_ok() => {
                self.teleop_mode_id = Some(mode_id.clone());
            }
            // The driver answered, and the robot holds its pose. Either the gate was latched, and
            // rearming it took a confirmed stop, or an E-Stop over Zenoh alone never reached it.
            Some(ControlAction::Reset) if update.result.is_ok() => self.memory().was_reset(now),
            Some(ControlAction::Estop) => {
                let confirmed = update.result.is_ok();
                // The last stop of a click ended: its result counts.
                if let Some(press) = self.estop_press.filter(|press| press.naming.is_some()) {
                    let is_first = confirmed && press.answered.is_none();
                    let answered = Some(now);
                    self.estop_press = is_first.then_some(EstopPress { answered, ..press });
                }
                self.memory().stop_ended(confirmed, now);
            }
            // The heartbeat failed, and the worker sends a stop.
            None if update.stopping => {
                self.memory().stop_sent(stop_id.unwrap_or_default(), now);
            }
            // The lease was lost: the worker stopped the robot and nobody saw the result.
            None if update.result.is_err() && update.state == ArpState::Estopped => {
                self.memory().stop_ended(false, now);
            }
            _ => {}
        }
    }

    fn poll_io(&mut self, cx: &mut Cx, now: Instant) {
        self.poll_cloud(cx);
        let newly_estopped = self.poll_arp(now);
        if let Some(result) = poll(&mut self.telemetry_stop) {
            self.control_status = result.map_or_else(
                |error| match self.language {
                    Language::English => format!("Could not send the robot E-stop. {error}"),
                    Language::Chinese => format!("无法发送机器人急停：{error}"),
                },
                |()| {
                    said(
                        self.language,
                        "E-stop sent over Zenoh. Confirm the robot is stopped.",
                        "已通过 Zenoh 发送急停，请确认机器人已停止。",
                    )
                    .into()
                },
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
        let state = self.recorder.as_ref().and_then(RecorderLink::robot_state);
        if let Some(arrived) = state {
            self.take_robot_state(cx, arrived);
        }
        let events = self
            .recorder
            .as_ref()
            .map(RecorderLink::gate_events)
            .unwrap_or_default();
        for event in events {
            match event {
                GateEvent::EnableRefused(refusal) => self.apply_enable_refusal(refusal),
                GateEvent::ModeLost(lost) => self.mode_lost = Some(lost),
            }
        }
        self.settle_pending_enable(now);
        let statuses = self
            .recorder
            .as_ref()
            .into_iter()
            .flat_map(RecorderLink::statuses)
            .collect::<Vec<_>>();
        for status in statuses {
            self.apply_recorder_answer(status, now);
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

    /// A status that may be the answer to a discard: that one says whether the take was kept.
    fn apply_recorder_answer(&mut self, answer: RecorderAnswer, now: Instant) {
        let status = answer.status;
        let is_answer = !status.repeat
            && self.pending_episode.as_ref().is_some_and(|pending| {
                matches!(pending.command, RecorderCmd::DiscardEpisode { .. })
                    && pending.confirmed_by(&status)
            });
        self.apply_recorder_status(status, now);
        if is_answer {
            self.kept_take = answer.kept;
        }
    }

    fn apply_recorder_status(&mut self, status: RecorderStatus, now: Instant) {
        self.last_recorder_status = Some((status.clone(), now));
        self.hear_of_lost_take(&status, now);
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
                        self.kept_take = None;
                    }
                    self.model.commit(pending, now);
                }
                self.sending = None;
                self.command_sent_at = None;
                self.message.clear();
                self.preview_dirty = true;
            } else if pending.matches_episode(&status) {
                if let Some(error) = &status.error {
                    let unconfirmed = status.state == RecorderState::Idle
                        && matches!(pending.command, RecorderCmd::DiscardEpisode { .. });
                    // It doesn't have the take that it was told to end.
                    let lost = status.state == RecorderState::Idle && self.ends_recording(pending);
                    let pending = self.pending_episode.take();
                    self.sending = None;
                    self.command_sent_at = None;
                    self.message = if unconfirmed {
                        self.discard_unconfirmed = Some(status.episode_uuid.clone());
                        discard_unconfirmed_text(self.language, error)
                    } else {
                        format!("Recorder rejected the request. {error}")
                    };
                    if let Some(stop) = pending.filter(|_| lost) {
                        self.lose_take(stop.session, Some(error.clone()));
                        self.message.clear();
                    }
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
                self.kept_take = None;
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
        let scrub = self.root.slider(cx, ids!(scrub));
        let Some(session) = &self.model.session else {
            image.set_texture(cx, None);
            image.set_visible(cx, false);
            scrub.set_disabled(cx, true);
            scrub.set_value(cx, 0.0);
            label.set_text(cx, said(self.language, "No preview frames", "暂无预览帧"));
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
            scrub.set_disabled(cx, true);
            scrub.set_value(cx, 0.0);
            label.set_text(cx, said(self.language, "No preview frames", "暂无预览帧"));
            return;
        }
        scrub.set_disabled(cx, false);
        let clamped_scrub = self.scrub.clamp(0.0, 1.0);
        scrub.set_value(cx, clamped_scrub);
        let index = (clamped_scrub * (frames.len() - 1) as f64).round() as usize;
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
            label.set_text(
                cx,
                said(self.language, "Could not decode preview frame", "无法解码预览帧"),
            );
        }
    }

    fn sync_language(&mut self, cx: &mut Cx) {
        let key = (self.language, cx.reload_generation);
        if self.applied_language == Some(key) {
            return;
        }
        let lang = self.language;
        self.applied_language = Some(key);
        for (path, en, zh) in [
            (ids!(cloud_section) as &[LiveId], "Cloud Tasks", "云端任务"),
            (ids!(guided_section), "Guided Episode", "引导采集"),
            (ids!(preview_section), "Episode Preview", "片段预览"),
            (
                ids!(release_warning),
                "Release Control puts the robot into damped mode.",
                "释放控制权会使机器人进入阻尼模式。",
            ),
        ] {
            self.root.label(cx, path).set_text(cx, said(lang, en, zh));
        }
        for (path, en, zh) in [
            (ids!(estop) as &[LiveId], "E-Stop", "急停"),
            (ids!(load), "Load Tasks", "加载任务"),
            (ids!(device_change), "Change", "更改"),
            (ids!(claim), "Claim / Resume Task", "认领 / 继续任务"),
            (ids!(local_create), "Create Local Task", "创建本地任务"),
            (ids!(link), "Connect Telemetry", "连接遥测"),
            (ids!(unlink), "Disconnect", "断开连接"),
            (ids!(lease), "Claim Control", "获取控制权"),
            (ids!(reset), "Stand / Reset", "站立 / 复位"),
            (ids!(enable), "Enable Teleop", "启用遥操"),
            (ids!(release), "Release Control", "释放控制权"),
            (ids!(calibrate), "Calibrate XR", "标定 XR"),
            (ids!(start), "Start Recording", "开始录制"),
            (ids!(mark), "Mark Step", "标记步骤"),
            (ids!(stop), "Stop Recording", "停止录制"),
            (ids!(retry), "Retry Recorder Command", "重试录制命令"),
            (ids!(abandon), "Abandon Wait", "放弃等待"),
            (ids!(live_view), "Open Live View", "打开实时视图"),
            (ids!(discard), "Discard & Retry", "丢弃并重试"),
            (ids!(review), "Open in Cloud Reviewer", "在云端审阅中打开"),
        ] {
            self.root.button(cx, path).set_text(cx, said(lang, en, zh));
        }
        let abnormal = self.root.check_box(cx, ids!(abnormal));
        abnormal.set_text(said(lang, "Abnormal episode", "异常片段"));
        abnormal.redraw(cx);
        for (path, en, zh) in [
            (
                ids!(cloud_url) as &[LiveId],
                "Cloud URL (http://localhost:8080)",
                "云端地址（http://localhost:8080）",
            ),
            (
                ids!(cloud_token),
                "Cloud Bearer token",
                "云端认证令牌（Bearer Token）",
            ),
            (ids!(project), "Project (optional)", "项目名（可选）"),
            (ids!(device_id), "Device ID", "设备 ID"),
            (
                ids!(local_task),
                "Local task ID (no Cloud)",
                "本地任务 ID（无需云端）",
            ),
            (
                ids!(local_steps),
                "Steps, comma separated (reach, grasp)",
                "步骤列表，逗号分隔（如：接近, 抓取）",
            ),
            (
                ids!(zenoh_endpoint),
                "Zenoh endpoint (tcp/localhost:7447)",
                "Zenoh 端点（tcp/localhost:7447）",
            ),
            (
                ids!(gateway_url),
                "ARP gateway (ws://localhost:9000)",
                "ARP 网关（ws://localhost:9000）",
            ),
            (
                ids!(gateway_token),
                "ARP Bearer token",
                "ARP 认证令牌（Bearer Token）",
            ),
            (
                ids!(robot_id),
                "ARP robot ID (defaults to device ID)",
                "ARP 机器人 ID（默认同设备 ID）",
            ),
            (ids!(source), "XR source ID (optional)", "XR 数据源 ID（可选）"),
        ] {
            if let Some(mut input) = self.root.text_input(cx, path).borrow_mut() {
                input.set_empty_text(cx, said(lang, en, zh).to_string());
            }
        }
        if self.tasks.is_empty() {
            let picker = self.root.drop_down(cx, ids!(task_picker));
            let empty_label = if self.cloud_tasks_loaded {
                said(lang, "No tasks", "暂无云端任务")
            } else {
                said(lang, "Load Cloud tasks", "请先加载云端任务")
            };
            picker.set_labels(cx, vec![empty_label.into()]);
            picker.set_selected_item(cx, 0);
        } else {
            let labels: Vec<String> = self.tasks.iter().map(task_picker_label).collect();
            let picker = self.root.drop_down(cx, ids!(task_picker));
            let selected = self.selected.min(labels.len().saturating_sub(1));
            picker.set_labels(cx, labels);
            picker.set_selected_item(cx, selected);
        }
        let mut cameras = vec![said(lang, "All cameras", "全部相机").to_string()];
        if let Some(task) = &self.model.task {
            cameras.extend(task.camera_names.iter().cloned());
        }
        let camera_dropdown = self.root.drop_down(cx, ids!(camera));
        let selected_cam = self.camera.min(cameras.len().saturating_sub(1));
        camera_dropdown.set_labels(cx, cameras);
        camera_dropdown.set_selected_item(cx, selected_cam);
        self.mode_labels.clear();
        self.preview_dirty = true;
    }

    fn sync_theme(&mut self, cx: &mut Cx) {
        let light = light_mode() >= 0.5;
        let key = (light, cx.reload_generation);
        if self.applied_theme == Some(key) {
            return;
        }
        self.applied_theme = Some(key);
        let light_f = if light { 1.0 } else { 0.0 };
        for path in [
            ids!(cloud_section) as &[LiveId],
            ids!(task_summary),
            ids!(cloud_status),
            ids!(control_title),
            ids!(release_warning),
            ids!(control_status),
            ids!(arm_status),
            ids!(tracking_text),
            ids!(guided_section),
            ids!(step),
            ids!(step_list),
            ids!(abnormal),
            ids!(recorder_timeout),
            ids!(recorder_status),
            ids!(gesture_refusal),
            ids!(thumb_label0),
            ids!(thumb_label1),
            ids!(thumb_label2),
            ids!(thumb_label3),
            ids!(live_view_status),
            ids!(preview_section),
            ids!(frame_count),
            ids!(kept_take_text),
            ids!(message),
        ] {
            let mut label = self.root.widget(cx, path);
            if !label.is_empty() {
                script_apply_eval!(cx, label, { draw_text +:{ light: #(light_f) } });
            }
        }
        for path in [
            ids!(cloud_url) as &[LiveId],
            ids!(cloud_token),
            ids!(project),
            ids!(device_id),
            ids!(local_task),
            ids!(local_steps),
            ids!(zenoh_endpoint),
            ids!(gateway_url),
            ids!(gateway_token),
            ids!(robot_id),
            ids!(source),
        ] {
            let mut field = self.root.widget(cx, path);
            if !field.is_empty() {
                script_apply_eval!(cx, field, {
                    draw_bg +:{ light: #(light_f) }
                    draw_text +:{ light: #(light_f) }
                    draw_selection +:{ light: #(light_f) }
                    draw_cursor +:{ light: #(light_f) }
                });
            }
        }
        for path in [ids!(task_picker) as &[LiveId], ids!(mode), ids!(camera)] {
            let mut choice = self.root.widget(cx, path);
            if !choice.is_empty() {
                script_apply_eval!(cx, choice, {
                    draw_bg +:{ light: #(light_f) }
                    draw_text +:{ light: #(light_f) }
                });
            }
        }
        let mut scrub = self.root.widget(cx, ids!(scrub));
        if !scrub.is_empty() {
            script_apply_eval!(cx, scrub, { draw_bg +:{ light: #(light_f) } });
        }
    }

    fn apply_action_visual(
        &mut self,
        cx: &mut Cx,
        path: &[LiveId],
        enabled: bool,
        active: bool,
        accent_kind: u8,
    ) {
        let light = light_mode() >= 0.5;
        let key = path[0];
        let state = (light, enabled, active, accent_kind, cx.reload_generation);
        if self.button_visuals.get(&key) == Some(&state) {
            return;
        }
        self.button_visuals.insert(key, state);
        let light_f = if light { 1.0 } else { 0.0 };
        let disabled_f = if enabled { 0.0 } else { 1.0 };
        let active_f = if active { 1.0 } else { 0.0 };
        let accent_f = f64::from(accent_kind);
        let mut btn = self.root.widget(cx, path);
        script_apply_eval!(cx, btn, {
            draw_bg +:{
                light: #(light_f)
                is_disabled: #(disabled_f)
                active: #(active_f)
                accent_kind: #(accent_f)
            }
            draw_text +:{
                light: #(light_f)
                is_disabled: #(disabled_f)
                active: #(active_f)
                accent_kind: #(accent_f)
            }
        });
    }

    fn render(&mut self, cx: &mut Cx, now: Instant) {
        self.sync_language(cx);
        self.sync_theme(cx);
        let lang = self.language;
        let cloud_status_text = localize_status_message(lang, &self.cloud_status);
        self.root
            .label(cx, ids!(cloud_status))
            .set_text(cx, &cloud_status_text);
        let (progress, task_summary) = self.model.task.as_ref().map_or(
            (
                0.0,
                said(
                    lang,
                    "Select and claim a task to begin",
                    "请选择并认领一个任务以开始",
                )
                .to_string(),
            ),
            |task| {
                if let Some(dataset) = self.model.local_dataset() {
                    // Saves are not counted locally, so a local task shows no episode count.
                    return (
                        0.0,
                        match lang {
                            Language::English => format!("Local dataset {dataset}"),
                            Language::Chinese => format!("本地数据集 {dataset}"),
                        },
                    );
                }
                let fraction =
                    f64::from(task.completed_episodes) / f64::from(task.target_episodes.max(1));
                let summary = match lang {
                    Language::English => format!(
                        "{}/{} episodes · {}\n{}",
                        task.completed_episodes,
                        task.target_episodes,
                        task.scene,
                        task.initial_state_desc
                    ),
                    Language::Chinese => format!(
                        "已完成 {}/{} 条 · {}\n{}",
                        task.completed_episodes,
                        task.target_episodes,
                        task.scene,
                        task.initial_state_desc
                    ),
                };
                (fraction, summary)
            },
        );
        self.root
            .progress_bar(cx, ids!(task_progress))
            .set_value(cx, progress);
        self.root
            .label(cx, ids!(task_summary))
            .set_text(cx, &task_summary);
        // Generic until a connection says which robot this is.
        let (control_title_text, connect_robot_text) = if self.model.arp == ArpState::Disconnected {
            (
                said(lang, "Robot Control & XR", "机器人控制与 XR").to_string(),
                said(lang, "Connect Robot", "连接机器人").to_string(),
            )
        } else {
            let robot = self.model.robot_label();
            match lang {
                Language::English => (format!("{robot} Control & XR"), format!("Connect {robot}")),
                Language::Chinese => (format!("{robot} 控制与 XR"), format!("连接 {robot}")),
            }
        };
        self.root
            .label(cx, ids!(control_title))
            .set_text(cx, &control_title_text);
        self.root
            .button(cx, ids!(arp_connect))
            .set_text(cx, &connect_robot_text);
        let silent = driver_silent(&self.facts(now));
        let lease = self.lease_line(now);
        self.root
            .label(cx, ids!(control_status))
            .set_text(cx, &format!("{lease}{}", self.model.phase_note(now, lang)));
        self.render_robot_notes(cx, now);
        let mode_choices = self.model.mode_choices();
        let modes = mode_choices
            .iter()
            .map(|(label, _)| localize_mode_label(lang, label))
            .collect::<Vec<_>>();
        let mode_values = mode_choices
            .into_iter()
            .map(|(_, mode)| mode)
            .collect::<Vec<_>>();
        if modes != self.mode_labels || mode_values != self.mode_values {
            let dropdown = self.root.drop_down(cx, ids!(mode));
            // Keep the current selection only across a pure language switch (same mode list);
            // whenever robot capabilities change the available modes, reset safely to index 0.
            let next_index = if mode_values == self.mode_values {
                dropdown.selected_item().min(modes.len().saturating_sub(1))
            } else {
                0
            };
            dropdown.set_labels(cx, modes.clone());
            dropdown.set_selected_item(cx, next_index);
            self.mode_labels = modes;
            self.mode_values = mode_values;
        }
        let message_text = localize_status_message(lang, &self.message);
        self.root
            .label(cx, ids!(message))
            .set_text(cx, &message_text);
        self.render_kept_take(cx);
        let tracking = self.model.fresh_tracking(now);
        let (color, tracking_text) = tracking.map_or_else(
            || {
                (
                    vec4(0.51, 0.51, 0.55, 1.0),
                    if self.model.tracking.is_some() {
                        said(lang, "XR telemetry stale", "XR 遥测数据过期").into()
                    } else {
                        said(lang, "Waiting for XR tracking", "等待 XR 追踪接入").into()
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
                    match lang {
                        Language::English => format!("Calibrated ({})", tracking.calibration_id),
                        Language::Chinese => format!("已标定（{}）", tracking.calibration_id),
                    }
                } else {
                    said(lang, "Calibration required", "需要标定").into()
                };
                let line = match lang {
                    Language::English => format!(
                        "{} · {:?} · {:?} · {calibrated}",
                        tracking.source_id, tracking.tracking_state, tracking.safety_state
                    ),
                    Language::Chinese => format!(
                        "{} · {} · {} · {calibrated}",
                        tracking.source_id,
                        tracking_state_zh(tracking.tracking_state),
                        safety_state_zh(tracking.safety_state)
                    ),
                };
                (color, line)
            },
        );
        self.root
            .label(cx, ids!(tracking_text))
            .set_text(cx, &tracking_text);
        let mut lamp = self.root.view(cx, ids!(tracking_lamp));
        script_apply_eval!(cx, lamp, { draw_bg +:{ color: #(color) } });

        let state = self.model.state();
        let state_text = state_label(state, self.model.local_dataset(), lang);
        let step_text =
            if let Some(deadline) = self.model.reset_until.filter(|deadline| *deadline > now) {
                let secs = deadline.duration_since(now).as_secs_f64().ceil();
                match lang {
                    Language::English => format!("Reset countdown · {secs:.0} s"),
                    Language::Chinese => format!("复位倒计时 · {secs:.0} 秒"),
                }
            } else if state == GuidedState::Recording {
                self.model
                    .session
                    .as_ref()
                    .and_then(GuidedCollectionSession::active_step)
                    .map_or_else(
                        || {
                            said(
                                lang,
                                "Recording · stop when finished",
                                "录制中 · 完成后点击停止",
                            )
                            .into()
                        },
                        |step| {
                            let elapsed = self
                                .model
                                .step_started
                                .map_or(0.0, |start| now.duration_since(start).as_secs_f64());
                            let rem = (step.expected_sec - elapsed).max(0.0).ceil();
                            match lang {
                                Language::English => format!("{} · {rem:.0} s remaining", step.display),
                                Language::Chinese => format!("{} · 剩余 {rem:.0} 秒", step.display),
                            }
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
                    said(lang, "Waiting for recorder status", "等待录制器状态").into()
                } else {
                    state_text.clone()
                }
            },
            |status| {
                let err = status
                    .error
                    .as_ref()
                    .map(|error| format!(" · {error}"))
                    .unwrap_or_default();
                match lang {
                    Language::English => format!(
                        "{} · {} frames · {:.1} ms max skew · {} dropped{err}",
                        state_text, status.frame_count, status.max_skew_ms, status.dropped_frames
                    ),
                    Language::Chinese => format!(
                        "{} · {} 帧 · 最大同步偏差 {:.1} ms · 丢帧 {}{err}",
                        state_text, status.frame_count, status.max_skew_ms, status.dropped_frames
                    ),
                }
            },
        );
        let hands_back = self.model.supports_handback();
        let lost = self
            .lost_take()
            .map(|lost| lost_take_text(self.language, lost.why.as_deref(), hands_back));
        let back = self.came_back().map(|back| {
            let abandoned = back.why.is_none();
            let note = came_back_text(self.language, abandoned, hands_back);
            format!("{status} · {note}")
        });
        self.root
            .label(cx, ids!(recorder_status))
            .set_text(cx, lost.or(back).as_deref().unwrap_or(&status));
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
            .map(|view| view.status().localized(lang))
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
        // Without the robot's answer to the capability request, the G1 verbs. A gate that sends
        // the driver's report never damps the robot on Release Control.
        let damps = self.model.verb_set() == VerbSet::G1 && !self.facts(now).is_rnc1;
        self.root
            .label(cx, ids!(release_warning))
            .set_visible(cx, can_release && damps);
        let timeout = self.recorder_timeout(now);
        let timeout_banner = self.root.label(cx, ids!(recorder_timeout));
        timeout_banner.set_visible(cx, timeout.is_some());
        timeout_banner.set_text(cx, timeout.as_deref().unwrap_or_default());
        let can_reset = local_control
            && matches!(
                self.model.arp,
                ArpState::LeaseHeld | ArpState::TeleopEnabled
            );
        let robot_connected = matches!(
            self.model.arp,
            ArpState::Connected | ArpState::LeaseHeld | ArpState::TeleopEnabled
        );
        let lease_held = matches!(
            self.model.arp,
            ArpState::LeaseHeld | ArpState::TeleopEnabled
        );
        let teleop_active =
            self.model.arp == ArpState::TeleopEnabled && !teleop_stopped(&self.facts(now));
        let recording_active = state == GuidedState::Recording;
        let live_view_active = self.live_view.is_some();

        for (path, enabled, active, accent_kind) in [
            (ids!(load) as &[LiveId], self.cloud.is_none(), false, 0u8),
            (
                ids!(claim),
                self.cloud.is_none()
                    && !self.tasks.is_empty()
                    && !self.model.has_unfinished_episode()
                    && self.pending_episode.is_none(),
                self.model.task.is_some() && !self.model.local,
                0,
            ),
            (ids!(link), !link && self.opening_link.is_none(), link, 0),
            (ids!(unlink), link && self.can_disconnect(), false, 0),
            (
                ids!(arp_connect),
                link && local_control && self.model.arp == ArpState::Disconnected,
                robot_connected,
                0,
            ),
            (
                ids!(lease),
                local_control
                    && (self.model.arp == ArpState::Connected
                        // The gateway closed the link; Claim reconnects.
                        || (self.model.arp == ArpState::Disconnected && self.control.is_some())),
                lease_held,
                0,
            ),
            (
                ids!(reset),
                (can_reset || (local_control && self.model.arp == ArpState::Estopped))
                    && !matches!(state, GuidedState::Recording | GuidedState::Stopping),
                self.model.reset_until.is_some_and(|deadline| deadline > now),
                0,
            ),
            (
                ids!(enable),
                can_reset
                    && self.model.arp == ArpState::LeaseHeld
                    && !estopped
                    && !silent
                    && self.model.pending_enable.is_none()
                    && self
                        .model
                        .reset_until
                        .is_some_and(|deadline| now >= deadline),
                teleop_active,
                0,
            ),
            (ids!(release), can_release, false, 0),
            (ids!(handback), self.can_handback(now), self.handback_confirming(now), 0),
            (
                ids!(calibrate),
                link && self.sending.is_none()
                    && self.pending_episode.is_none()
                    && !matches!(state, GuidedState::Recording | GuidedState::Stopping),
                self.model.fresh_tracking(now).is_some_and(|t| t.calibrated),
                0,
            ),
            (
                ids!(start),
                ready
                    && self.can_start(now)
                    && matches!(state, GuidedState::Idle | GuidedState::Uploaded),
                recording_active,
                1,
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
                false,
                0,
            ),
            (ids!(stop), linked_task && self.can_stop_recording(), false, 0),
            (ids!(retry), linked_task && self.can_retry(now), false, 0),
            (ids!(abandon), self.can_abandon(now), false, 0),
            (
                ids!(upload),
                ready && !estopped && state == GuidedState::ReviewReady,
                false,
                0,
            ),
            (
                ids!(discard),
                ready && matches!(state, GuidedState::ReviewReady | GuidedState::Error),
                false,
                0,
            ),
            (
                ids!(review),
                self.model.task.is_some() && !self.model.local && self.browser.is_none(),
                false,
                0,
            ),
            (ids!(live_view), self.can_open_live_view(), live_view_active, 0),
        ] {
            self.root.button(cx, path).set_enabled(cx, enabled);
            self.apply_action_visual(cx, path, enabled, active, accent_kind);
        }
        for (path, active) in [
            (ids!(device_change) as &[LiveId], false),
            (ids!(local_create), self.model.local),
        ] {
            let enabled = self
                .root
                .button(cx, path)
                .borrow()
                .map_or(true, |button| button.enabled());
            self.apply_action_visual(cx, path, enabled, active, 0);
        }
        self.root
            .button(cx, ids!(estop))
            .set_enabled(cx, self.control.is_some() || link);
        self.root.button(cx, ids!(upload)).set_text(
            cx,
            if self.model.local {
                said(lang, "Save", "保存")
            } else {
                said(lang, "Keep & Upload", "保留并上传")
            },
        );
        self.render_preview(cx);
        self.render_thumbnails(cx, now);
    }

    /// The control status, which never calls teleop enabled when the gate stopped forwarding.
    fn lease_line(&self, now: Instant) -> String {
        let unconfirmed = ArpError::StopUnconfirmed.to_string();
        for [english, chinese] in [STILL_ESTOPPED, ESTOP_INCOMPLETE] {
            if self.language == Language::Chinese {
                if self.control_status == format!("{english} {unconfirmed}") {
                    return format!("{chinese}{NOT_CONFIRMED_YET}");
                }
                if let Some(rest) = self.control_status.strip_prefix(&format!("{english} ")) {
                    return format!("{chinese}{rest}");
                }
            }
        }
        let line = match self
            .control_status
            .strip_suffix(arp_label(ArpState::TeleopEnabled))
        {
            Some(robot) if teleop_stopped(&self.facts(now)) => format!("{robot}Teleop stopped"),
            _ => self.control_status.clone(),
        };
        localize_control_status(self.language, &line)
    }

    /// Return arm, its progress, the recovery hint and the safety line. Studio never stops the
    /// robot on its own here: the hint asks the operator to.
    fn render_robot_notes(&mut self, cx: &mut Cx, now: Instant) {
        let confirming = self.handback_confirming(now);
        let handback = self.root.button(cx, ids!(handback));
        handback.set_visible(cx, self.model.supports_handback());
        handback.set_text(
            cx,
            if confirming {
                said(self.language, "Confirm return arm", "确认交还机械臂")
            } else {
                said(self.language, "Return arm", "交还机械臂")
            },
        );
        let progress = self.handback_progress.as_ref().map(|report| {
            let reason = report
                .reason
                .as_ref()
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            match self.language {
                Language::English => format!("Return arm: {}{reason}", report.status),
                Language::Chinese => format!("交还机械臂：{}{reason}", report.status),
            }
        });
        let arm_status = self.root.label(cx, ids!(arm_status));
        arm_status.set_visible(cx, progress.is_some());
        arm_status.set_text(cx, progress.as_deref().unwrap_or_default());
        self.render_safety(cx, now);
    }

    /// The recovery hint while the gate holds a prompt open and the driver answers, and below it
    /// the most urgent state, unless that is the hint's own.
    fn render_safety(&mut self, cx: &mut Cx, now: Instant) {
        let facts = self.facts(now);
        let arm = facts.arm;
        let ask = recoverable(&facts).map(|ask| ask.text(self.language, arm));
        let state = safety(&facts).filter(|state| !matches!(state, Safety::Recoverable));
        let prompt = ask.as_ref().and_then(|_| self.model.shown_prompt(now));
        let hint = self.root.widget(cx, ids!(recover_hint));
        if let Some(mut hint) = hint.borrow_mut::<RecoverHint>() {
            hint.show(cx, prompt);
        }
        hint.set_visible(cx, prompt.is_some());
        let text = state.as_ref().map(|state| state.text(self.language, arm));
        let tone = state.as_ref().map_or(Tone::Warning, Safety::tone);
        show_safety(cx, &self.root, ids!(recover_hint_text), ask, Tone::Warning);
        show_safety(cx, &self.root, ids!(safety_line), text, tone);
        self.render_release_stop(cx, now);
    }

    /// Under the safety line, whenever the page watches a robot: whether the arm stops when the
    /// operator lets go of Grip. Before its gate's first message, that is OFF too (R51).
    fn render_release_stop(&mut self, cx: &mut Cx, now: Instant) {
        let fresh = self.model.fresh_robot(now);
        let text =
            (!self.watched_robot.is_empty()).then(|| release_stop_text(fresh, self.language));
        let tone = if release_stop_is_on(fresh) {
            Tone::Detail
        } else {
            Tone::Warning
        };
        show_safety(cx, &self.root, ids!(release_stop_line), text, tone);
    }

    fn render_kept_take(&mut self, cx: &mut Cx) {
        let kept = self.kept_take.as_ref();
        self.root
            .widget(cx, ids!(kept_take))
            .set_visible(cx, kept.is_some());
        let Some(kept) = kept else {
            return;
        };
        self.root
            .label(cx, ids!(kept_take_text))
            .set_text(cx, &kept_take_text(self.language, kept));
        let command = self.root.text_input(cx, ids!(kept_take_command));
        let recover = kept.recover.as_deref().unwrap_or_default();
        // Setting the same text again would drop the selection.
        if command.text() != recover {
            command.set_text(cx, recover);
        }
    }

    fn render_thumbnails(&mut self, cx: &mut Cx, now: Instant) {
        const CARDS: [&[LiveId]; THUMB_SLOTS] = [
            ids!(thumb_card0),
            ids!(thumb_card1),
            ids!(thumb_card2),
            ids!(thumb_card3),
        ];
        const IMAGES: [&[LiveId]; THUMB_SLOTS] =
            [ids!(thumb0), ids!(thumb1), ids!(thumb2), ids!(thumb3)];
        const LABELS: [&[LiveId]; THUMB_SLOTS] = [
            ids!(thumb_label0),
            ids!(thumb_label1),
            ids!(thumb_label2),
            ids!(thumb_label3),
        ];
        const RATES: [&[LiveId]; THUMB_SLOTS] = [
            ids!(thumb_rate0),
            ids!(thumb_rate1),
            ids!(thumb_rate2),
            ids!(thumb_rate3),
        ];
        let cameras_changed = self.live_generation != self.live.generation();
        self.live_generation = self.live.generation();
        let thumbs = self.root.widget(cx, ids!(thumbs));
        let has_cameras = !self.live.cameras().is_empty();
        if thumbs.visible() != has_cameras {
            thumbs.set_visible(cx, has_cameras);
        }
        for slot in 0..THUMB_SLOTS {
            let card = self.root.widget(cx, CARDS[slot]);
            let image = self.root.image(cx, IMAGES[slot]);
            let label = self.root.label(cx, LABELS[slot]);
            let rate = self.root.label(cx, RATES[slot]);
            let Some(camera) = self.live.cameras().get(slot).cloned() else {
                if cameras_changed || card.visible() || image.visible() {
                    card.set_visible(cx, false);
                    image.set_texture(cx, None);
                    image.set_visible(cx, false);
                }
                if !label.text().is_empty() {
                    label.set_text(cx, "");
                }
                if !rate.text().is_empty() {
                    rate.set_text(cx, "");
                }
                continue;
            };
            if !card.visible() {
                card.set_visible(cx, true);
            }
            if cameras_changed {
                // Slot list was rebuilt: drop any stale texture even if this slot keeps the same name.
                image.set_texture(cx, None);
                image.set_visible(cx, false);
            }
            if label.text() != camera {
                label.set_text(cx, &camera);
            }
            if let Some((_, jpeg)) = self.live.take_dirty(slot) {
                let shown = image.load_jpg_from_data(cx, &jpeg).is_ok();
                if !shown {
                    image.set_texture(cx, None);
                }
                image.set_visible(cx, shown);
                image.redraw(cx);
            }
            let rate_text = format!("{:.1} Hz", self.live.displayed_rate_hz(&camera, now));
            if rate.text() != rate_text {
                rate.set_text(cx, &rate_text);
            }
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
            self.memory().lost_touch(now);
            self.control = None;
            self.live_view = None;
            self.recorder = None;
            self.control_busy = false;
            self.last_recorder_status = None;
            self.session_status_seen = false;
            self.forget_handback();
            self.model.arp = ArpState::Disconnected;
            self.model.tracking = None;
            self.watch(self.watched_robot.clone(), now);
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
                .and_then(|mode| self.enable(mode, now))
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
            if self.can_abandon(now) {
                self.abandon_recorder_wait();
            }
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
    fn reapply_source(&self, vm: &mut ScriptVm) -> Option<ScriptValue> {
        Some(Self::template(vm))
    }

    fn wants_periodic_sync(&self) -> bool {
        // Without any link the safety line still changes when the last message gets too old.
        let gets_old = self.remembers(|robot| {
            robot
                .heard()
                .is_some_and(|(_, at)| at.elapsed() < 2 * ROBOT_STATE_FRESH)
        });
        self.cloud.is_some()
            || self.opening_link.is_some()
            || self.recorder.is_some()
            || self.browser.is_some()
            || gets_old
    }

    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        let now = Instant::now();
        self.language = context.language;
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

/// The text in the host's language. The shell's own catalog translates only texts that never
/// change; the page writes these anew with every sync.
fn said(language: Language, english: &'static str, chinese: &'static str) -> &'static str {
    match language {
        Language::English => english,
        Language::Chinese => chinese,
    }
}

/// Whether the arm stops when the operator lets go of Grip, as far as Studio knows for certain:
/// `msg` is the gate's newest message while it is fresh (`fresh_robot`). Only its `on` counts;
/// which session that is the gate checks, so the rule is the same for every gate.
fn release_stop_is_on(msg: Option<&RobotStateMsg>) -> bool {
    msg.and_then(|msg| msg.mode.release_stop.text()) == Some("on")
}

/// How much of a pending reason the line beside E-Stop shows (R53). With the hint and a fault
/// line above it, a longer one would push the line out of the smallest page (480x320); the
/// gate's reasons are short codes (`partial_clutch_keys`) that fit whole.
const PENDING_REASON_CHARS: usize = 32;

/// `text` cut to at most `chars` characters, the last of them an ellipsis.
fn shortened(mut text: String, chars: usize) -> String {
    if let Some((cut, _)) = text.char_indices().nth(chars) {
        text.truncate(cut);
        text.pop();
        text.push('\u{2026}');
    }
    text
}

/// The line under the safety line. Anything but a fresh `on` is OFF, and the operator follows
/// the current procedure; a session that is still pending says why, shortened to fit.
fn release_stop_text(msg: Option<&RobotStateMsg>, language: Language) -> String {
    if release_stop_is_on(msg) {
        return said(language, "Release stop: on", "松开即停：开").into();
    }
    let pending = msg
        .filter(|msg| msg.mode.release_stop.is_null())
        .and_then(|msg| msg.mode.release_mode_reason.text())
        .and_then(plain_text)
        .map(|reason| shortened(reason, PENDING_REASON_CHARS));
    match pending {
        Some(reason) => match language {
            Language::English => format!("Release stop: OFF (pending: {reason})"),
            Language::Chinese => format!("松开即停：关（待定：{reason}）"),
        },
        None => said(
            language,
            "Release stop: OFF — current procedure",
            "松开即停：关——照现行规程",
        )
        .into(),
    }
}

/// Show `text` in its colour for the host's theme, or hide the label.
fn show_safety(cx: &mut Cx, root: &WidgetRef, path: &[LiveId], text: Option<String>, tone: Tone) {
    let mut label = root.widget(cx, path);
    label.set_visible(cx, text.is_some());
    if let Some(text) = text {
        label.set_text(cx, &text);
    }
    // A new theme puts every instance back: compare with what the label has.
    let want = [
        (live_id!(light), light_mode()),
        (live_id!(alarm), f64::from(tone == Tone::Alarm)),
        (live_id!(plain), f64::from(tone == Tone::Detail)),
    ];
    let is_right = label.borrow::<Label>().is_some_and(|label| {
        want.iter().all(|(name, want)| {
            let mut has = [*want as f32];
            label.draw_text.draw_vars.get_instance(cx, *name, &mut has);
            has == [*want as f32]
        })
    });
    if !is_right {
        let [light, alarm, plain] = want.map(|(_, want)| want);
        script_apply_eval!(cx, label, {
            draw_text +:{ light: #(light) alarm: #(alarm) plain: #(plain) }
        });
    }
}

fn discard_unconfirmed_text(language: Language, error: &str) -> String {
    let error = plain_text(error).unwrap_or_else(|| "?".into());
    match language {
        Language::English => format!(
            "The recorder did not confirm the discard: {error}. The take may still exist. \
             Click Discard & Retry to ask again, or Abandon Wait to close this review"
        ),
        Language::Chinese => format!(
            "录制器没有确认丢弃：{error}。这条录制可能还在。\
             可以再点丢弃并重试，或点放弃等待结束这次审核"
        ),
    }
}

/// The buttons that a take which isn't over no longer keeps grey.
fn freed_buttons(language: Language, hands_back: bool) -> &'static str {
    match (language, hands_back) {
        (Language::English, true) => "Stand / Reset and Return arm work again",
        (Language::English, false) => "Stand / Reset and Release Control work again",
        (Language::Chinese, true) => "站立 / 复位和交还机械臂又能用了",
        (Language::Chinese, false) => "站立 / 复位和释放控制权又能用了",
    }
}

/// The recorder has not ended the take: `silent` since its last status, if one came. Abandon Wait
/// goes on without it.
fn stop_timeout_text(language: Language, silent: Option<Duration>, hands_back: bool) -> String {
    let freed = freed_buttons(language, hands_back);
    let seconds = silent.map(|silent| silent.as_secs());
    match (language, seconds) {
        (Language::English, Some(seconds)) => format!(
            "The recorder has not ended the take. Last recorder status {seconds} s ago. \
             Click Abandon Wait to go on without it: {freed}, but the take may not be saved"
        ),
        (Language::English, None) => format!(
            "The recorder has not ended the take. No recorder status received yet. \
             Click Abandon Wait to go on without it: {freed}, but the take may not be saved"
        ),
        (Language::Chinese, Some(seconds)) => format!(
            "录制器还没有结束这条录制。上次收到录制器状态是 {seconds} 秒前。\
             点放弃等待就不再等它：{freed}，但这条录制可能没有保存"
        ),
        (Language::Chinese, None) => format!(
            "录制器还没有结束这条录制。还没有收到录制器的状态。\
             点放弃等待就不再等它：{freed}，但这条录制可能没有保存"
        ),
    }
}

/// The take that the recorder did not end, and `why`, if it said so.
fn lost_take_text(language: Language, why: Option<&str>, hands_back: bool) -> String {
    let freed = freed_buttons(language, hands_back);
    let why = why.and_then(plain_text);
    match (language, why) {
        (Language::English, Some(why)) => format!(
            "The take isn't confirmed as saved: the recorder did not end it ({why}). {freed}"
        ),
        (Language::English, None) => {
            format!("The take isn't confirmed as saved: the recorder did not end it. {freed}")
        }
        (Language::Chinese, Some(why)) => {
            format!("这条录制没有确认保存：录制器没有结束它（{why}）。{freed}")
        }
        (Language::Chinese, None) => format!("这条录制没有确认保存：录制器没有结束它。{freed}"),
    }
}

/// A take that was lost came back: the recorder ended it after Abandon Wait (`abandoned`) or after
/// it said that it did not end it, and it recorded what followed the stop.
fn came_back_text(language: Language, abandoned: bool, hands_back: bool) -> String {
    let after = match (language, hands_back) {
        (Language::English, true) => "the stop, Stand / Reset or Return arm",
        (Language::English, false) => "the stop, Stand / Reset or Release Control",
        (Language::Chinese, true) => "停止、站立 / 复位或交还机械臂",
        (Language::Chinese, false) => "停止、站立 / 复位或释放控制权",
    };
    match (language, abandoned) {
        (Language::English, true) => {
            format!("This take came back after Abandon Wait: its end may show {after}")
        }
        (Language::English, false) => format!(
            "This take came back after the recorder did not end it: its end may show {after}"
        ),
        (Language::Chinese, true) => {
            format!("这条录制在点了放弃等待之后回来了：它的结尾可能录到了{after}")
        }
        (Language::Chinese, false) => {
            format!("这条录制在录制器没有结束它之后回来了：它的结尾可能录到了{after}")
        }
    }
}

/// What a discard left behind. The command that recovers it follows in its own field.
fn kept_take_text(language: Language, kept: &KeptTake) -> String {
    let until = kept.until.as_deref();
    let until = until.and_then(|until| local_time(until).or_else(|| plain_text(until)));
    let end = match (language, until) {
        (Language::English, Some(until)) => format!("Take discarded, but kept until {until}. "),
        (Language::English, None) => "Take discarded, but kept. ".into(),
        (Language::Chinese, Some(until)) => format!("这条录制已丢弃，但会保留到 {until}。"),
        (Language::Chinese, None) => "这条录制已丢弃，但仍然保留着。".into(),
    };
    let recover = said(
        language,
        "An engineer can recover it on the recorder's computer:",
        "工程人员可以在录制电脑上恢复它：",
    );
    format!("{end}{recover}")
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

fn tracking_state_zh(state: TrackingState) -> &'static str {
    match state {
        TrackingState::Ok => "正常",
        TrackingState::Degraded => "降级",
        TrackingState::Lost => "丢失",
    }
}

fn safety_state_zh(state: SafetyState) -> &'static str {
    match state {
        SafetyState::Active => "活跃",
        SafetyState::Clamped => "已限幅",
        SafetyState::FrozenLost => "追踪丢失冻结",
        SafetyState::FrozenTimeout => "超时冻结",
        SafetyState::Estopped => "已急停",
    }
}

fn task_picker_label(task: &CollectionTask) -> String {
    format!("{} · {} · {}", task.scene, task.status, task.task_id)
}

fn localize_mode_label(language: Language, label: &str) -> String {
    if language == Language::English {
        return label.to_string();
    }
    match label {
        "Simulation" => "仿真模式".into(),
        "G1 arm SDK" => "G1 手臂 SDK".into(),
        other => other.to_string(),
    }
}

/// Translate control-status lines to Chinese. Exact-match entries come first; the trailing
/// `strip_suffix` pass translates `"<robot> · <arp_label>"` lines by suffix, so any unrelated
/// error that happens to end in one of those labels would have only that suffix translated.
fn localize_control_status(language: Language, text: &str) -> String {
    if language == Language::English || text.is_empty() {
        return text.to_string();
    }
    match text {
        "Waiting for the robot…" => return "等待机器人响应…".into(),
        "E-stop requested. Waiting for the robot to confirm…" => {
            return "已请求急停，等待机器人确认…".into()
        }
        "Sending E-stop over Zenoh…" => return "正在通过 Zenoh 发送急停…".into(),
        "E-stop sent over Zenoh. Confirm the robot is stopped." => {
            return "已通过 Zenoh 发送急停，请确认机器人已停止。".into()
        }
        "Robot control worker disconnected. Reconnect to continue" => {
            return "机器人控制线程已断开，请重新连接以继续。".into()
        }
        _ => {}
    }
    for (en, zh) in [
        ("Disconnected", "未连接"),
        ("Connected · no lease", "已连接 · 未获取控制权"),
        ("Exclusive lease held", "已获取独占控制权"),
        ("Teleop enabled", "遥操已启用"),
        ("Teleop stopped", "遥操已停止"),
        ("Release unconfirmed", "释放未确认"),
        ("Emergency stop active", "急停已触发"),
    ] {
        if let Some(prefix) = text.strip_suffix(en) {
            return format!("{prefix}{zh}");
        }
    }
    text.to_string()
}

fn localize_status_message(language: Language, text: &str) -> String {
    if language == Language::English || text.is_empty() {
        return text.to_string();
    }
    match text {
        "Loading Cloud tasks…" => return "正在加载云端任务…".into(),
        "Opening Cloud task…" => return "正在认领云端任务…".into(),
        "Cloud progress refreshed" => return "云端进度已刷新".into(),
        "Connecting to recorder telemetry…" => return "正在连接录制器遥测…".into(),
        "Sending recorder command…" => return "正在发送录制器命令…".into(),
        "Retrying the recorder command…" => return "正在重试录制器命令…".into(),
        "Waiting for recorder confirmation…" => return "正在等待录制器确认…".into(),
        "Calibration requested. Watch the XR status for confirmation" => {
            return "已请求标定，请观察 XR 状态确认结果。".into()
        }
        "Stopping recorder…" => return "正在停止录制器…".into(),
        "Stopped waiting. A command already sent may still take effect." => {
            return "已停止等待。此前发出的命令仍可能生效。".into()
        }
        "Connect telemetry first" => return "请先连接遥测".into(),
        "Connect the robot first" => return "请先连接机器人".into(),
        "Connect the robot first so its cameras are known" => {
            return "请先连接机器人以获取相机列表".into()
        }
        "Connect to the robot gateway first" => return "请先连接机器人 ARP 网关".into(),
        "Connect telemetry for the claimed device first" => {
            return "请先连接已认领设备的遥测".into()
        }
        "Select a teleop mode" => return "请选择遥操模式".into(),
        "Select a Cloud task" => return "请先选择一个云端任务".into(),
        "Claim a Cloud task first" => return "请先认领一个云端任务".into(),
        "Enter the device ID for this task" => return "请输入该任务对应的设备 ID".into(),
        "Enter a device ID using letters, numbers, dots, hyphens or underscores" => {
            return "请输入设备 ID（仅支持字母、数字、点、短横线或下划线）".into()
        }
        "Check the Zenoh endpoint (for example tcp/localhost:7447)" => {
            return "请检查 Zenoh 端点格式（例如 tcp/localhost:7447）".into()
        }
        "Could not connect to recorder telemetry. Check the Zenoh endpoint and network" => {
            return "无法连接录制器遥测，请检查 Zenoh 端点和网络连接".into()
        }
        "Could not subscribe to recorder telemetry" => return "无法订阅录制器遥测话题".into(),
        "The background request ended unexpectedly" => return "后台请求意外中断".into(),
        "Finish the current task or episode request before switching tasks" => {
            return "请先完成当前任务或片段请求后再切换任务".into()
        }
        "Disconnect telemetry before switching devices" => {
            return "切换设备前请先断开遥测连接".into()
        }
        "This task is assigned to another device" => return "该任务已分配给其他设备".into(),
        "No recorder command to retry" => return "当前没有可重试的录制器命令".into(),
        "A recorder command is already pending" => return "已有录制器命令正在等待响应".into(),
        "A recorder request is already pending" => return "已有录制器请求正在处理中".into(),
        "Wait for the recorder acknowledgement" => return "请等待录制器确认".into(),
        "Enter the XR source ID or wait for tracking telemetry" => {
            return "请输入 XR 数据源 ID 或等待追踪遥测接入".into()
        }
        "Check the Cloud URL before opening the reviewer" => {
            return "打开审阅页前请先检查云端地址".into()
        }
        "Could not open the Cloud reviewer in the system browser" => {
            return "无法在系统浏览器中打开云端审阅页".into()
        }
        "The live view is already starting" => return "实时视图正在启动中".into(),
        "The robot stop is unconfirmed. Connect telemetry or use the robot's E-stop" => {
            return "机器人急停尚未确认。请连接遥测或使用机器人实体急停".into()
        }
        "E-stop is active. Confirm the robot is safe and use Stand / Reset to resume" => {
            return "急停生效中。确认安全后请点击「站立 / 复位」恢复".into()
        }
        "Finish the reset countdown, enable teleop and check XR calibration and tracking" => {
            return "请等待复位倒计时结束、启用遥操，并确认 XR 已标定且追踪正常".into()
        }
        "The robot gate reports an E-stop. Confirm the robot is safe, then use Stand / Reset" => {
            return "机器人安全闸门处于急停状态。确认安全后请点「站立 / 复位」".into()
        }
        "The robot is still approaching the operator's pose (对位中). Wait for FOLLOW before recording" => {
            return "机器人仍在渐入对位中，请等待进入跟随状态（FOLLOW）后再录制".into()
        }
        "The robot gate does not report FOLLOW yet. Wait for it before recording" => {
            return "机器人安全闸门尚未进入跟随状态（FOLLOW），请稍候再录制".into()
        }
        "The robot.state from the robot gate is stale (none in 2 s). Check the gate" => {
            return "机器人安全闸门的 robot.state 已超时（超过 2 秒无更新），请检查网关".into()
        }
        "No robot.state from the robot gate yet. Check that the gate is running" => {
            return "尚未收到机器人安全闸门的 robot.state，请检查网关是否正在运行".into()
        }
        GATE_LATCH_MESSAGE => {
            return "机器人安全闸门已触发急停（租约、看门狗或 VR 急停）。确认安全后请点「站立 / 复位」。".into()
        }
        _ => {}
    }
    if let Some(rest) = text.strip_prefix("Task ") {
        if let Some((task_id, device)) = rest.split_once(" is assigned to ") {
            return format!("任务 {task_id} 已分配给 {device}");
        }
    }
    if let Some(n) = text.strip_suffix(" Cloud tasks") {
        return format!("共 {n} 个云端任务");
    }
    if let Some(rest) = text.strip_prefix("Local task ") {
        if let Some((task_id, device)) = rest.split_once(" on ") {
            return format!("本地任务 {task_id}（设备 {device}）");
        }
    }
    if let Some(device) = text.strip_prefix("Telemetry connected for ") {
        return format!("已连接设备 {device} 的遥测");
    }
    text.to_string()
}

/// `local_dataset` names the dataset a local task saves to; a local Save never reaches Cloud.
fn state_label(state: GuidedState, local_dataset: Option<&str>, language: Language) -> String {
    match (state, local_dataset, language) {
        (GuidedState::Uploading, Some(dataset), Language::English) => {
            format!("Saving to local dataset {dataset}")
        }
        (GuidedState::Uploading, Some(dataset), Language::Chinese) => {
            format!("正在保存到本地数据集 {dataset}")
        }
        (GuidedState::Uploaded, Some(dataset), Language::English) => {
            format!("Saved to local dataset {dataset}")
        }
        (GuidedState::Uploaded, Some(dataset), Language::Chinese) => {
            format!("已保存到本地数据集 {dataset}")
        }
        (GuidedState::Idle, _, _) => said(language, "Ready to record", "准备就绪").into(),
        (GuidedState::Recording, _, _) => said(language, "Recording", "录制中").into(),
        (GuidedState::Stopping, _, _) => {
            said(language, "Waiting for recorder to finish", "等待录制器结束").into()
        }
        (GuidedState::ReviewReady, _, _) => said(language, "Ready for review", "待审核").into(),
        (GuidedState::Uploading, None, _) => {
            said(language, "Uploading from the robot", "正在从机器人上传").into()
        }
        (GuidedState::Uploaded, None, _) => {
            said(language, "Uploaded to Cloud", "已上传到云端").into()
        }
        (GuidedState::Error, _, _) => said(language, "Recorder error", "录制器异常").into(),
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
    use dorobot_studio_plugin::makepad_draw::{
        event::{FingerCancelEvent, ScrollEvent, ScrollPhase},
        studio::{RemoteKeyModifiers, RemoteMouseMove, RemoteMouseUp, StudioToApp},
    };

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
            state_label(GuidedState::Uploading, Some("ctask_demo"), Language::English),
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
            refused: false,
            stop_id: None,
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
            refused: false,
            stop_id: None,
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
            refused: false,
            stop_id: None,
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
        robot_state::{
            host_boot_id, parse_robot_state, robot_safety_event_topic, robot_state_topic, GateMode,
            RobotReport, Said, Sent, StatusAge,
        },
    };
    use makepad_draw::{
        cx_draw::CxDraw,
        event::{TouchPoint, TouchUpdateEvent},
    };
    use serde_json::{json, Value};
    use std::collections::{HashMap, HashSet};

    fn handback_caps() -> RobotCapabilities {
        let mut caps = generic_caps();
        caps.teleop_modes = vec!["arm_sdk".into()];
        caps.verbs.push(GENERIC_HANDBACK.into());
        caps
    }

    fn named(text: &str) -> Said {
        Said::Value(text.into())
    }

    /// What a message says of an Enable while there is none.
    fn no_enable() -> GateMode {
        GateMode {
            pending: Said::Null,
            granted: Said::Null,
            ..GateMode::default()
        }
    }

    /// The report of a healthy driver, from a gate on this computer.
    fn healthy_report() -> RobotReport {
        RobotReport {
            freeze: Said::Null,
            fault: Said::Null,
            recover_prompt: Said::Null,
            status_age: StatusAge::Ms(0),
            stop_request: Said::Null,
            sent: Some(Sent {
                boot: host_boot_id().map(Into::into),
                mono_ns: 1,
            }),
            ..RobotReport::default()
        }
    }

    /// A message of an RNC/1 gate that says nothing of the arm or of an Enable.
    fn gate_state(gate_state: GateState, phase: GatePhase, robot_state: &str) -> RobotStateMsg {
        RobotStateMsg {
            arm_mode: Said::Null,
            mode: no_enable(),
            handback: Said::Null,
            ..RobotStateMsg::new(gate_state, phase, Some(robot_state.into()))
        }
    }

    /// The gate with the lease held and teleop stopped: LEASED, the arm still in arm_sdk.
    fn leased_arm(freeze: Option<&str>) -> RobotStateMsg {
        RobotStateMsg {
            arm_mode: named("arm_sdk"),
            robot: Some(RobotReport {
                freeze: freeze.into(),
                ..healthy_report()
            }),
            ..gate_state(GateState::Leased, GatePhase::None, "HOLDING")
        }
    }

    /// The gate reports a fault; `prompt` is its open recovery prompt.
    fn faulted(prompt: Option<&str>) -> RobotStateMsg {
        RobotStateMsg {
            robot: Some(RobotReport {
                fault: named("telemetry_lost"),
                recoverable: prompt.is_some(),
                recover_prompt: prompt.into(),
                freeze: named("confirmed"),
                ..healthy_report()
            }),
            ..gate_state(GateState::Leased, GatePhase::None, "FAULT")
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

    /// Stops in the order they were asked for: `None` for a plain one, or the prompt it names.
    type Stops = Vec<Option<String>>;

    fn plain() -> Stops {
        vec![None]
    }

    /// A confirming click: the plain stop of its press, then the one that names the prompt.
    fn confirms(prompt: &str) -> Stops {
        vec![None, Some(prompt.into())]
    }

    /// The prompt that the stop these actions ask for names, read as the panel reads it.
    fn named_by(panel: &OrchestrationPanel, actions: &Actions) -> Option<String> {
        let robot = panel.model.robot.as_ref();
        let current = robot.and_then(|(robot, _)| robot.recover_prompt());
        let left = panel.remembers(RobotMemory::left_mode);
        actions
            .filter_widget_actions_cast::<EstopAction>(panel.root.widget_uid())
            .find_map(|action| match action {
                EstopAction::Confirm(prompt) => Some(prompt),
                _ => None,
            })
            .filter(|prompt| Some(prompt.as_str()) == current && !left && panel.control.is_some())
    }

    /// The page in a window without a screen: real draw passes, and the events a window sends.
    struct Window {
        pass: DrawPass,
        list: DrawList2d,
        /// Where open lists are drawn.
        overlay: Overlay,
        time: f64,
        /// Seconds from one touch update to the next.
        step: f64,
        /// How far the page is moved down.
        top: f64,
        size: Vec2d,
        /// The area that took each touch before the page saw it.
        taken: Area,
        /// The stops the page's events asked for and no test took yet, each with the prompt it names.
        stops: Stops,
        /// Only E-Stop's actions reach the panel. For presses all over the page: its other buttons
        /// open a browser and connect to hosts.
        only_estop: bool,
    }

    impl Window {
        fn new(cx: &mut Cx) -> Self {
            Self {
                pass: DrawPass::new(cx),
                list: DrawList2d::new(cx),
                overlay: cx.with_vm(Overlay::script_new),
                time: 0.0,
                step: 0.5,
                top: 0.0,
                size: PAGE,
                taken: Area::Empty,
                stops: Vec::new(),
                only_estop: false,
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
            let named = named_by(panel, &actions);
            let requests = |panel: &OrchestrationPanel| {
                panel.control.as_ref().map_or(0, ControlLink::generation)
            };
            let before = requests(panel);
            if self.only_estop {
                panel.estop_actions(cx, &actions);
            } else {
                panel.handle_actions(cx, &actions, &mut MockBackend::new());
            }
            let plain = (requests(panel) - before) as usize - usize::from(named.is_some());
            self.stops.extend(vec![None; plain]);
            self.stops.extend(named.map(Some));
        }

        fn take_stops(&mut self) -> Stops {
            std::mem::take(&mut self.stops)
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
            self.time += 0.5;
            self.mouse_down_at(cx, panel, abs);
        }

        /// Let go of the button, over it or (`away`) beside it.
        fn mouse_up(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, away: bool) {
            let mut abs = self.estop_center(cx, panel);
            if away {
                abs.y += 500.0;
            }
            self.mouse_up_at(cx, panel, abs);
        }

        fn mouse_up_at(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, abs: Vec2d) {
            self.time += 0.1;
            let event = Event::MouseUp(MouseUpEvent {
                abs,
                button: MouseButton::PRIMARY,
                window_id: WINDOW,
                modifiers: KeyModifiers::default(),
                time: self.time,
            });
            self.send(cx, panel, &event);
            // The platform's own part: the mouse lets go of what it holds.
            let release = StudioToApp::MouseUp(RemoteMouseUp {
                time: self.time,
                button_raw_bits: MouseButton::PRIMARY.bits(),
                x: abs.x,
                y: abs.y,
                modifiers: RemoteKeyModifiers::default(),
            });
            cx.dispatch_studio_msg(release, WINDOW, Vec2d::default());
            self.focus(cx, panel);
        }

        fn mouse_move_at(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, abs: Vec2d) {
            self.time += 0.01;
            let event = Event::MouseMove(MouseMoveEvent {
                abs,
                window_id: WINDOW,
                modifiers: KeyModifiers::default(),
                time: self.time,
                lock_delta: Vec2d::default(),
                handled: std::cell::Cell::new(Area::Empty),
            });
            self.send(cx, panel, &event);
            let moved = StudioToApp::MouseMove(RemoteMouseMove {
                time: self.time,
                x: abs.x,
                y: abs.y,
                modifiers: RemoteKeyModifiers::default(),
            });
            cx.dispatch_studio_msg(moved, WINDOW, Vec2d::default());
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

        fn mouse_down_at(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, abs: Vec2d) {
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
            self.focus(cx, panel);
        }

        /// The mouse pressed and let go at one point beside E-Stop.
        fn click_at(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, abs: Vec2d) {
            self.mouse_down_at(cx, panel, abs);
            self.mouse_up_at(cx, panel, abs);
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
            let robot = self.gate_knows(robot, now);
            self.panel.apply_robot_state(&mut self.cx, robot, now);
            self.panel.render(&mut self.cx, now);
        }

        /// With what the gate adds: the newest stop that it got, and whether the driver has
        /// confirmed that very one. It has if its report is a later one, unless the message says
        /// otherwise: here the driver gets every stop at once.
        fn gate_knows(&self, mut robot: RobotStateMsg, now: Instant) -> RobotStateMsg {
            let stops = self.stops_received();
            if let (Some(report), Some((at, id))) = (&mut robot.robot, stops.last()) {
                report.stop_request = named(id);
                let StatusAge::Ms(age) = report.status_age else {
                    report.stop_confirmed = false;
                    return robot;
                };
                let reported = now.checked_sub(Duration::from_millis(age)).unwrap();
                report.stop_confirmed &= reported > *at;
            }
            robot
        }

        /// Every stop that the gateway and the robot got, oldest first.
        fn stops_received(&self) -> Vec<(Instant, String)> {
            let mut stops = self.gateway.stops.lock().unwrap().clone();
            stops.extend(self.robot.stops.lock().unwrap().iter().cloned());
            stops.sort();
            stops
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

        /// The stops the gateway got, but for the first few.
        fn sent_after(&self, first: usize) -> Stops {
            let mut sent = Vec::new();
            for mut stop in self.gateway.params("stop").split_off(first) {
                let fields = stop.as_object_mut().unwrap();
                fields.remove("stop_request_id");
                let prompt = fields.remove("recover_prompt");
                assert_eq!(stop, json!({"resource": "base"}));
                sent.push(prompt.map(|prompt| prompt.as_str().unwrap().into()));
            }
            sent
        }

        /// Run something: the stops it asked for. The gateway got the same ones in the same order,
        /// except that plain ones waiting together go out as one.
        fn stops_of(&mut self, activate: impl FnOnce(&mut Self)) -> Stops {
            let before = self.gateway.params("stop").len();
            self.window.take_stops();
            activate(self);
            settle(&mut self.panel);
            let asked = self.window.take_stops();
            let mut sent = self.sent_after(before);
            sent.dedup();
            let mut expected = asked.clone();
            expected.dedup();
            assert_eq!(sent, expected, "the gateway got something else");
            asked
        }

        fn click(&mut self) -> Stops {
            self.stops_of(|live| {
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
        let cases: [(&str, Change); 12] = [
            ("freeze_unknown", |panel, now| {
                let mut robot = leased_arm(None);
                report(&mut robot).freeze = Said::Unknown;
                panel.model.robot = Some((robot, now));
            }),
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
                robot.arm_mode = named("releasing");
                panel.model.robot = Some((robot, now));
            }),
            ("handed_back", |panel, now| {
                let mut robot = leased_arm(None);
                robot.arm_mode = Said::Null;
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
            refused: false,
            stop_id: None,
        };
        panel.apply_control_update(started, now);
        let report = |id: &str, status: &str, reason: Option<&str>| RobotStateMsg {
            handback: Said::Value(HandbackReport {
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
                pending: Said::Null,
                granted: named(mode_id),
                ..GateMode::default()
            },
            ..self::gate_state(gate_state, GatePhase::Approach, "RUNNING")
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
                handback: Said::Value(HandbackReport {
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

    /// I-3 of the final review. Take C is under review when the upload of an older take ends: an
    /// older recorder then reports that one, and the headset shows it. A press on A or B is about
    /// what the headset showed, never about C.
    #[test]
    fn a_press_on_another_takes_status_decides_nothing_about_studios_take() {
        let now = Instant::now();
        for ours in [GuidedState::ReviewReady, GuidedState::Error] {
            for theirs in [RecorderState::Uploaded, RecorderState::Error] {
                let (mut cx, mut panel, uuid) = panel_in(ours, now);
                let commands = panel_with_commands(&mut panel);
                let pressed = reported(&mut panel, theirs, "older-take", now);
                assert_eq!(panel.model.state(), ours);
                for name in ["RECORD_TOGGLE", "SKIP_EPISODE"] {
                    let case = format!("{ours:?} {theirs:?} {name}");
                    panel.apply_gesture(&pressed(name), None, now).unwrap();
                    assert_eq!(next_command(&commands), None, "{case}");
                    assert_eq!(
                        refusal(&mut cx, &mut panel, now),
                        Some(format!(
                            "VR {name} ignored: it was pressed on another episode"
                        )),
                        "{case}"
                    );
                }
                assert_eq!(panel.model.state(), ours);
                // A recorder that keeps the status of the take under review.
                let pressed = reported(&mut panel, RecorderState::ReviewReady, &uuid, now);
                let skip = command_of(&panel, &pressed("SKIP_EPISODE"), None, now);
                assert_eq!(skip, Some(GestureCommand::Discard), "{ours:?}");
                if ours == GuidedState::ReviewReady {
                    let toggle = command_of(&panel, &pressed("RECORD_TOGGLE"), None, now);
                    assert_eq!(toggle, Some(GestureCommand::Upload));
                }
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

    /// I-1 of the final review. The recorder dies while it records: E-Stop asks it to end the take,
    /// and it never does. Nothing that frees the arm waits for it, and what the recorder says of
    /// the take later still counts.
    #[test]
    fn a_take_that_the_recorder_never_ends_keeps_no_button_of_the_arm_grey() {
        use zenoh::Wait;
        for restarted in [false, true] {
            let mut live = live(HashMap::new());
            let commands = live
                .session
                .declare_subscriber(recorder_command_topic("g1-lab-01"))
                .wait()
                .unwrap();
            let next = || {
                let sample = commands.recv_timeout(Duration::from_millis(400)).ok()??;
                serde_json::from_slice::<Value>(&sample.payload().to_bytes()).ok()
            };
            let session = live.panel.model.session.as_mut().unwrap();
            session.start("take-1", false).unwrap();
            live.show(teleop());
            live.draw();
            assert_eq!(live.click(), plain());
            live.show(latched(Some("confirmed")));
            let stop = json!({"cmd": "stop_episode", "episode_uuid": "take-1"});
            assert_eq!(next(), Some(stop.clone()));
            // While the recorder may still answer, the take keeps them grey.
            for button in [ids!(reset), ids!(release)] {
                assert!(!enabled(&live.cx, &live.panel, button));
            }
            let why = if restarted {
                let mut answer = episode_status(RecorderState::Idle, "take-1");
                answer.error = Some("episode 'take-1' is not recording".into());
                live.panel.apply_recorder_status(answer, Instant::now());
                live.panel.render(&mut live.cx, Instant::now());
                " (episode 'take-1' is not recording)"
            } else {
                let later = Instant::now() + RECORDER_ACK_TIMEOUT;
                let banner = live.panel.recorder_timeout(later).unwrap();
                assert!(
                    banner.starts_with("The recorder has not ended the take. ")
                        && banner.ends_with(
                            " Click Abandon Wait to go on without it: Stand / Reset and Return \
                             arm work again, but the take may not be saved"
                        ),
                    "{banner}"
                );
                // Abandon Wait waits for the banner.
                assert!(!enabled(&live.cx, &live.panel, ids!(abandon)));
                let sent = live.panel.command_sent_at.as_mut().unwrap();
                *sent = sent.checked_sub(RECORDER_ACK_TIMEOUT).unwrap();
                live.panel.render(&mut live.cx, Instant::now());
                live.clicks(ids!(abandon));
                ""
            };
            assert_eq!(
                text(&live.cx, &live.panel, ids!(recorder_status)),
                format!(
                    "The take isn't confirmed as saved: the recorder did not end it{why}. \
                     Stand / Reset and Return arm work again"
                )
            );
            live.clicks(ids!(reset));
            settle(&mut live.panel);
            assert_eq!(live.panel.model.arp, ArpState::LeaseHeld);
            live.show(lost_teleop());
            assert!(enabled(&live.cx, &live.panel, ids!(release)));
            live.clicks(ids!(handback));
            live.clicks(ids!(handback));
            settle(&mut live.panel);
            assert_eq!(live.robot.params(GENERIC_HANDBACK).len(), 1, "{restarted}");
            if !restarted {
                // It still records the take after all: it gets the Stop again, which nothing
                // waits for. Its repeats say so while it packs a take, too.
                let recording = episode_status(RecorderState::Recording, "take-1");
                live.panel.apply_recorder_status(
                    repeated(RecorderState::Recording, "take-1"),
                    Instant::now(),
                );
                assert_eq!(next(), None);
                live.panel.apply_recorder_status(recording, Instant::now());
                assert_eq!(next(), Some(stop));
                live.panel.render(&mut live.cx, Instant::now());
                assert!(enabled(&live.cx, &live.panel, ids!(release)));
            }
            // It has the take: it is back for review.
            let ready = episode_status(RecorderState::ReviewReady, "take-1");
            live.panel.apply_recorder_status(ready, Instant::now());
            assert_eq!(
                live.panel.model.state(),
                GuidedState::ReviewReady,
                "{restarted}"
            );
            live.panel.render(&mut live.cx, Instant::now());
            let status = text(&live.cx, &live.panel, ids!(recorder_status));
            let after = match restarted {
                true => "the recorder did not end it",
                false => "Abandon Wait",
            };
            assert_eq!(
                status,
                format!(
                    "Ready for review · 7 frames · 5.0 ms max skew · 0 dropped · This take came \
                     back after {after}: its end may show the stop, Stand / Reset or Return arm"
                )
            );
            live.panel.language = Language::Chinese;
            live.panel.render(&mut live.cx, Instant::now());
            let after = match restarted {
                true => "录制器没有结束它",
                false => "点了放弃等待",
            };
            assert_eq!(
                text(&live.cx, &live.panel, ids!(recorder_status)),
                format!(
                    "待审核 · 7 帧 · 最大同步偏差 5.0 ms · 丢帧 0 · 这条录制在{after}之后\
                     回来了：它的结尾可能录到了停止、站立 / 复位或交还机械臂"
                )
            );
        }
    }

    /// N-3 of the re-review (ruling F-m). Abandon Wait gives up on the recorder, and a take that is
    /// given up may come back with more in it: the button waits for the banner that says so, five
    /// seconds after the command, whatever the recorder was asked.
    #[test]
    fn abandon_wait_waits_for_its_banner() {
        let now = Instant::now();
        let stop = || {
            let (cx, mut panel, _) = panel_in(GuidedState::Recording, now);
            panel.pending_episode = Some(panel.model.prepare(EpisodeAction::Stop, now).unwrap());
            panel.command_sent_at = Some(now);
            (cx, panel)
        };
        let start = || {
            let (cx, mut panel) = panel_fixture(now);
            let start = panel.model.prepare(EpisodeAction::Start(false), now);
            panel.pending_episode = Some(start.unwrap());
            panel.command_sent_at = Some(now);
            (cx, panel)
        };
        let upload = || {
            let (cx, mut panel, uuid) = panel_in(GuidedState::Uploading, now);
            panel.apply_recorder_status(episode_status(RecorderState::Uploading, &uuid), now);
            (cx, panel)
        };
        let waits: [(&str, &dyn Fn() -> (Cx, OrchestrationPanel)); 3] =
            [("stop", &stop), ("start", &start), ("upload", &upload)];
        for (wait, made) in waits {
            let (mut cx, mut panel) = made();
            let before = panel.model.state();
            for (after, shows) in [(0, false), (4900, false), (5000, true)] {
                panel.render(&mut cx, now + Duration::from_millis(after));
                let banner = visible(&cx, &panel, ids!(recorder_timeout));
                assert_eq!(banner, shows, "{wait} {after}");
                assert_eq!(enabled(&cx, &panel, ids!(abandon)), shows, "{wait} {after}");
            }
            // A click that reaches the page before the banner all the same changes nothing.
            panel.render(&mut cx, now);
            let abandon = panel.root.button(&cx, ids!(abandon)).widget_uid();
            let actions = cx.capture_actions(|cx| {
                cx.widget_action(abandon, ButtonAction::Clicked(KeyModifiers::default()));
            });
            let _ = panel.action(&mut cx, &actions, now);
            assert_eq!(panel.model.state(), before, "{wait}");
            let waits = panel.command_sent_at.or(panel.upload_observed_at);
            assert_eq!(waits, Some(now), "{wait}");
            assert!(panel.lost_take().is_none(), "{wait}");
        }
    }

    /// N-3 of the re-review (ruling F-m). The recorder ends a take after Studio gave up on it: the
    /// take comes back, never `Recording`, and its status line says that it went on after the stop.
    #[test]
    fn a_lost_take_that_comes_back_says_that_its_end_may_show_what_followed_the_stop() {
        let now = Instant::now();
        let says = [
            (
                Language::English,
                true,
                "This take came back after Abandon Wait: its end may show the stop, Stand / Reset \
                 or Release Control",
            ),
            (
                Language::English,
                false,
                "This take came back after the recorder did not end it: its end may show the stop, \
                 Stand / Reset or Release Control",
            ),
            (
                Language::Chinese,
                true,
                "这条录制在点了放弃等待之后回来了：它的结尾可能录到了停止、站立 / 复位或\
                 释放控制权",
            ),
            (
                Language::Chinese,
                false,
                "这条录制在录制器没有结束它之后回来了：它的结尾可能录到了停止、站立 / 复位或\
                 释放控制权",
            ),
        ];
        let back = [
            (RecorderState::ReviewReady, GuidedState::ReviewReady),
            (RecorderState::Uploading, GuidedState::Uploading),
            (RecorderState::Uploaded, GuidedState::Uploaded),
            (RecorderState::Error, GuidedState::Error),
        ];
        for (language, abandoned, note) in says {
            for (state, guided) in back {
                let case = format!("{language:?} {abandoned} {state:?}");
                let (mut cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
                panel.language = language;
                panel.pending_episode =
                    Some(panel.model.prepare(EpisodeAction::Stop, now).unwrap());
                panel.command_sent_at = Some(now);
                if abandoned {
                    panel.abandon_recorder_wait();
                } else {
                    let mut answer = episode_status(RecorderState::Idle, &uuid);
                    answer.error = Some(format!("episode '{uuid}' is not recording"));
                    panel.apply_recorder_status(answer, now);
                }
                assert!(panel.lost_take().is_some(), "{case}");
                panel.apply_recorder_status(episode_status(state, &uuid), now);
                assert_eq!(panel.model.state(), guided, "{case}");
                panel.render(&mut cx, now);
                let status = text(&cx, &panel, ids!(recorder_status));
                assert!(status.ends_with(&format!(" · {note}")), "{case}: {status}");
                // Only that take.
                let discard = panel.model.prepare(EpisodeAction::Discard, now);
                if let Ok(discard) = discard {
                    panel.model.commit(discard, now);
                    panel.render(&mut cx, now);
                    let status = text(&cx, &panel, ids!(recorder_status));
                    assert!(!status.contains(note), "{case}: {status}");
                }
            }
        }
    }

    /// The other states that only the recorder ends: none keeps a button of the arm grey. A take
    /// that it packs is still `Recording` here, with the Stop waiting (above).
    #[test]
    fn an_upload_that_never_ends_keeps_no_button_of_the_arm_grey() {
        let mut live = live(HashMap::new());
        let session = live.panel.model.session.as_mut().unwrap();
        session.start("take-1", false).unwrap();
        session.stop().unwrap();
        session.apply_status(&episode_status(RecorderState::ReviewReady, "take-1"));
        session.upload("").unwrap();
        assert_eq!(live.panel.model.state(), GuidedState::Uploading);
        live.show(teleop());
        live.draw();
        assert_eq!(live.click(), plain());
        live.show(latched(Some("confirmed")));
        live.clicks(ids!(reset));
        settle(&mut live.panel);
        live.show(lost_teleop());
        assert!(enabled(&live.cx, &live.panel, ids!(release)));
        live.clicks(ids!(handback));
        live.clicks(ids!(handback));
        settle(&mut live.panel);
        assert_eq!(live.robot.params(GENERIC_HANDBACK).len(), 1);
        assert_eq!(live.panel.model.state(), GuidedState::Uploading);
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
        panel.render(cx, now);
        assert_eq!(line(cx, panel), None);
        assert_eq!(hint(cx, panel), None);
        // A fault that is not recoverable: its reason only.
        panel.apply_robot_state(cx, faulted(None), now);
        panel.render(cx, now);
        let fault = says("Robot fault: telemetry_lost", false);
        assert_eq!(line(cx, panel), fault);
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
            Some(
                "Feedback recovered — click E-Stop (press and let go) to re-confirm, \
                 then Stand / Reset"
            )
        );
        assert_eq!(line(cx, panel), None);
        // The prompt consumed or the window gone: the hint goes, the fault stays.
        panel.apply_robot_state(cx, faulted(None), now);
        panel.render(cx, now);
        assert_eq!(hint(cx, panel), None);
        assert_eq!(line(cx, panel), fault);
        // Studio never stopped the robot on its own.
        std::thread::sleep(Duration::from_millis(100));
        assert!(live.gateway.params("stop").is_empty());
        assert!(live.robot.params("robot.estop").is_empty());
        assert!(!live.panel.model.estopped);
        assert_eq!(live.panel.model.arp, ArpState::LeaseHeld);
    }

    #[test]
    fn a_click_confirms_the_prompt_only_after_the_hint_was_drawn() {
        let mut live = live(HashMap::new());
        live.show(faulted(None));
        live.draw();
        // The gate opened a prompt, but no draw pass showed its hint yet.
        live.show(faulted(Some("prompt-1")));
        assert_eq!(live.click(), plain());
        // Drawn before the press: the click confirms it.
        live.draw();
        assert_eq!(live.click(), confirms("prompt-1"));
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
        assert!(estops.len() >= 5, "{estops:?}");
        assert!(
            estops.iter().all(|params| params == &json!({})),
            "{estops:?}"
        );
    }

    #[test]
    fn a_press_from_before_the_hint_was_drawn_confirms_nothing() {
        let mut live = live(HashMap::new());
        live.show(faulted(None));
        live.draw();
        assert_eq!(live.stops_of(Live::press), plain());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        assert_eq!(live.stops_of(Live::release), []);
        // The prompt known, but its hint not drawn yet.
        live.show(faulted(Some("prompt-2")));
        assert_eq!(live.stops_of(Live::press), plain());
        live.draw();
        assert_eq!(live.stops_of(Live::release), []);
        assert_eq!(live.click(), confirms("prompt-2"));
    }

    #[test]
    fn a_click_confirms_nothing_when_the_prompt_changes_before_its_release() {
        let mut live = live(HashMap::new());
        for next in [Some("prompt-2"), None] {
            live.show(faulted(Some("prompt-1")));
            live.draw();
            assert_eq!(live.stops_of(Live::press), plain());
            live.show(faulted(next));
            live.draw();
            assert_eq!(live.stops_of(Live::release), [], "{next:?}");
        }
        // The next click starts over, with the prompt now on screen.
        live.show(faulted(Some("prompt-3")));
        live.draw();
        assert_eq!(live.click(), confirms("prompt-3"));
    }

    #[test]
    fn a_key_stops_once_and_never_confirms() {
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        // The mouse click leaves the key focus on E-Stop.
        assert_eq!(live.click(), confirms("prompt-1"));
        live.draw();
        assert_eq!(live.stops_of(|live| live.key(true)), []);
        assert_eq!(live.stops_of(|live| live.key(false)), plain());
        // Nor does a press still held when a key is used: pressed and let go, or one of the two.
        for keys in [&[true, false][..], &[true], &[false]] {
            // The prompt counts only while the gate is heard.
            live.show(faulted(Some("prompt-1")));
            assert_eq!(live.stops_of(Live::press), plain());
            for down in keys {
                let stops = live.stops_of(|live| live.key(*down));
                assert_eq!(stops.len(), usize::from(!down), "{keys:?}");
                assert!(!stops.contains(&Some("prompt-1".into())));
            }
            assert_eq!(live.stops_of(Live::release), [], "{keys:?}");
        }
        live.key(false);
        assert_eq!(live.click(), confirms("prompt-1"));
    }

    #[test]
    fn a_tap_confirms_the_prompt_and_a_cancelled_touch_leaves_nothing() {
        use TouchState::*;
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let press = |live: &mut Live| live.touch(&[(7, Start, true)]);
        assert_eq!(live.stops_of(press), plain());
        assert_eq!(live.stops_of(|live| live.touch(&[(7, Cancel, true)])), []);
        assert_eq!(live.stops_of(tap), confirms("prompt-1"));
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
        // What the other pointers do, and how many of them press E-Stop.
        let cases: [(&str, Interfere, usize); 5] = [
            (
                "a finger elsewhere",
                |live| {
                    live.touch(&[(1, Stable, true), (2, Start, false)]);
                    live.touch(&[(1, Stop, true), (2, Stable, false)]);
                },
                0,
            ),
            (
                "a tap, then a finger elsewhere",
                |live| {
                    live.touch(&[(1, Stable, true), (2, Start, false)]);
                    live.touch(&[(1, Stable, true), (2, Stop, false)]);
                    live.touch(&[(1, Stable, true), (3, Start, false)]);
                    live.touch(&[(1, Stop, true), (3, Stable, false)]);
                },
                0,
            ),
            (
                "two taps on the button",
                |live| {
                    live.touch(&[(1, Stable, true), (2, Start, true)]);
                    live.touch(&[(1, Stable, true), (2, Stop, true)]);
                    live.touch(&[(1, Stable, true), (3, Start, true)]);
                    live.touch(&[(1, Stop, true), (3, Stable, true)]);
                },
                2,
            ),
            (
                "the mouse elsewhere",
                |live| {
                    live.window
                        .mouse_down_elsewhere(&mut live.cx, &mut live.panel);
                    live.touch(&[(1, Stop, true)]);
                },
                0,
            ),
            (
                "two mouse presses elsewhere",
                |live| {
                    live.window
                        .mouse_down_elsewhere(&mut live.cx, &mut live.panel);
                    live.window
                        .mouse_down_elsewhere(&mut live.cx, &mut live.panel);
                    live.touch(&[(1, Stop, true)]);
                },
                0,
            ),
        ];
        let mut wrong = Vec::new();
        for (name, interfere, presses) in cases {
            let mut live = live(HashMap::new());
            live.show(faulted(None));
            live.draw();
            let press = |live: &mut Live| live.touch(&[(1, Start, true)]);
            let mut stops = vec![live.stops_of(press)];
            live.show(faulted(Some("prompt-1")));
            live.draw();
            stops.push(live.stops_of(interfere));
            if stops != [plain(), vec![None; presses]] {
                wrong.push(format!("{name}: {stops:?}"));
            }
            // Every finger let go: one clean press confirms the prompt.
            live.touch(&[(2, Stop, false), (3, Stop, false)]);
            live.draw();
            assert_eq!(live.stops_of(tap), confirms("prompt-1"), "{name}");
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_second_pointer_also_spoils_a_press_from_after_the_hint() {
        use TouchState::*;
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let stops = live.stops_of(|live| {
            live.touch(&[(1, Start, true)]);
            live.touch(&[(1, Stable, true), (2, Start, false)]);
            live.touch(&[(1, Stable, true), (2, Stop, false)]);
            live.touch(&[(1, Stop, true)]);
        });
        assert_eq!(stops, plain());
        // A mouse dragged from elsewhere and let go over the button a finger holds.
        live.window
            .mouse_down_elsewhere(&mut live.cx, &mut live.panel);
        let press = |live: &mut Live| live.touch(&[(1, Start, true)]);
        assert_eq!(live.stops_of(press), plain());
        assert_eq!(live.stops_of(Live::release), []);
        assert_eq!(live.stops_of(|live| live.touch(&[(1, Stop, true)])), []);
        assert_eq!(live.stops_of(tap), confirms("prompt-1"));
        assert_eq!(live.click(), confirms("prompt-1"));
    }

    #[test]
    fn a_finger_that_lands_as_the_first_one_lifts_spoils_its_click() {
        use TouchState::*;
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        for fingers in [
            [(2, Start, false), (1, Stop, true)],
            [(1, Stop, true), (2, Start, false)],
        ] {
            let press = |live: &mut Live| live.touch(&[(1, Start, true)]);
            assert_eq!(live.stops_of(press), plain());
            assert_eq!(live.stops_of(|live| live.touch(&fingers)), []);
            assert_eq!(live.stops_of(|live| live.touch(&[(2, Stop, false)])), []);
        }
        assert_eq!(live.stops_of(tap), confirms("prompt-1"));
    }

    /// What the pointers do next; `true` is over E-Stop.
    #[derive(Clone, Debug)]
    enum Step {
        Touch(Vec<(u64, TouchState, bool)>),
        MouseDown(bool),
        MouseUp(bool),
        /// The page is drawn again, this far down.
        Draw(f64),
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

    /// Every open list, as it tells a screen reader. The lock names only the one opened last.
    fn open_lists(cx: &Cx, panel: &OrchestrationPanel) -> Vec<usize> {
        let is_open = |list: &usize| {
            let mut node = a11y_tree::Node::default();
            let list = panel.root.widget(cx, LISTS[*list]);
            list.borrow::<DropDown>().unwrap().semantics(cx, &mut node);
            node.states.contains(a11y_tree::States::EXPANDED)
        };
        (0..LISTS.len()).filter(is_open).collect()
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
    fn every_press_on_estop_stops_at_once_whatever_the_other_pointers_do() {
        use Step::{Draw, MouseDown, MouseUp};
        use TouchState::*;
        let touch = |fingers: &[(u64, TouchState, bool)]| Step::Touch(fingers.to_vec());
        let mut cases: Vec<(String, Vec<Step>)> = Vec::new();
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
                let mut case = |what: &str, steps: Vec<Step>| cases.push((name(what), steps));
                case(
                    "the second lands as the first lifts",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stop, true), (2, Start, over)),
                        touch(&[(2, Stop, over)]),
                    ],
                );
                case(
                    "the second stays as the first lifts",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stable, true), (2, Start, over)),
                        both((1, Stop, true), (2, Stable, over)),
                        touch(&[(2, Stop, over)]),
                    ],
                );
                case(
                    "the second moves as the first lifts",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stable, true), (2, Start, over)),
                        both((1, Stop, true), (2, Move, over)),
                        touch(&[(2, Stop, over)]),
                    ],
                );
                case(
                    "the second lifts first",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stable, true), (2, Start, over)),
                        both((1, Stable, true), (2, Stop, over)),
                        touch(&[(1, Stop, true)]),
                    ],
                );
                case(
                    "both lift at once",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stable, true), (2, Start, over)),
                        both((1, Stop, true), (2, Stop, over)),
                    ],
                );
                case(
                    "both land at once",
                    vec![
                        both((1, Start, true), (2, Start, over)),
                        both((1, Stop, true), (2, Stable, over)),
                        touch(&[(2, Stop, over)]),
                    ],
                );
                case(
                    "the first slides off as the second lifts",
                    vec![
                        both((1, Start, true), (2, Start, over)),
                        both((1, Stop, false), (2, Stop, over)),
                    ],
                );
                case(
                    "the second is cancelled as the first lifts",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stable, true), (2, Start, over)),
                        both((1, Stop, true), (2, Cancel, over)),
                    ],
                );
                case(
                    "the first is cancelled as the second lands",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Cancel, true), (2, Start, over)),
                        touch(&[(2, Stop, over)]),
                    ],
                );
                case(
                    "the first is cancelled as the second lifts",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stable, true), (2, Start, over)),
                        both((1, Cancel, true), (2, Stop, over)),
                    ],
                );
                case(
                    "both are cancelled",
                    vec![
                        both((1, Start, true), (2, Start, over)),
                        both((1, Cancel, true), (2, Cancel, over)),
                    ],
                );
                case(
                    "the first slides off as the second lands",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stop, false), (2, Start, over)),
                        touch(&[(2, Stop, over)]),
                    ],
                );
                case(
                    "the second slides to the other side",
                    vec![
                        touch(&[(1, Start, true)]),
                        both((1, Stop, true), (2, Start, over)),
                        touch(&[(2, Stop, !over)]),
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
            // An update lists every finger that is down.
            let lift = |first: usize| {
                let state = |index| if index == first { Stop } else { Stable };
                let fingers = (first..3).map(|index| (order[index], state(index), true));
                Step::Touch(fingers.collect())
            };
            let mut steps = vec![
                touch(&[(1, Start, true)]),
                touch(&[(1, Stable, true), (2, Start, true)]),
                touch(&[(3, Start, true), (1, Move, true), (2, Stable, true)]),
            ];
            steps.extend([0, 1, 2].map(lift));
            cases.push((format!("three fingers lift in the order {order:?}"), steps));
        }
        for (name, steps) in [
            (
                "a third finger taps after the first one's lift, the second still down",
                vec![
                    touch(&[(1, Start, true)]),
                    touch(&[(2, Start, true), (1, Stop, true)]),
                    touch(&[(2, Stable, true), (3, Start, true)]),
                    touch(&[(2, Stable, true), (3, Stop, true)]),
                    touch(&[(2, Stop, true)]),
                ],
            ),
            (
                "the third lands as the first two lift",
                vec![
                    touch(&[(1, Start, true), (2, Start, true)]),
                    touch(&[(3, Start, false), (2, Stop, true), (1, Stop, true)]),
                    touch(&[(3, Stop, true)]),
                ],
            ),
            (
                "the page is drawn again, and moves, under the held finger",
                vec![
                    touch(&[(1, Start, true)]),
                    Draw(0.0),
                    Draw(200.0),
                    touch(&[(2, Start, false), (1, Stop, true)]),
                    touch(&[(2, Stop, true)]),
                    Draw(0.0),
                ],
            ),
            (
                "the mouse clicks while a finger holds it",
                vec![
                    touch(&[(1, Start, true)]),
                    MouseDown(true),
                    MouseUp(true),
                    touch(&[(1, Stop, true)]),
                ],
            ),
            (
                "a finger lifts while the mouse holds it",
                vec![
                    MouseDown(true),
                    touch(&[(1, Start, true)]),
                    touch(&[(1, Stop, true)]),
                    MouseUp(true),
                ],
            ),
            (
                "a finger holds it first, then the mouse outlasts the finger",
                vec![
                    touch(&[(1, Start, true)]),
                    MouseDown(true),
                    touch(&[(1, Stop, true)]),
                    MouseUp(true),
                ],
            ),
            (
                "the mouse slides off while a finger holds it",
                vec![
                    touch(&[(1, Start, true)]),
                    MouseDown(true),
                    MouseUp(false),
                    touch(&[(2, Start, false), (1, Stop, true)]),
                    touch(&[(2, Stop, false)]),
                ],
            ),
            (
                "the mouse is pressed while the second finger, left alone, holds it",
                vec![
                    touch(&[(1, Start, true)]),
                    touch(&[(2, Start, true), (1, Stop, true)]),
                    MouseDown(true),
                    MouseUp(true),
                    touch(&[(2, Stop, true)]),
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
            // A fresh robot.state keeps the hint on screen, if the case ends before the driver
            // could be silent; else the case counts for nothing, and runs again.
            unstalled(|| {
                let mut found = Vec::new();
                let shown = Instant::now();
                live.show(faulted(Some("prompt-1")));
                live.draw();
                for (index, step) in steps.iter().enumerate() {
                    let presses = match step {
                        Step::Touch(fingers) => fingers
                            .iter()
                            .any(|(_, state, over)| *state == Start && *over),
                        MouseDown(over) => *over,
                        _ => false,
                    };
                    let stops = live.stops_of(|live| {
                        live.window.step(&mut live.cx, &mut live.panel, step);
                    });
                    // Two pointers that press in one event stop once. None of these clicks is
                    // clean.
                    if stops != vec![None; usize::from(presses)] {
                        found.push(format!("{name}: step {index} asked for {stops:?}"));
                    }
                }
                // Nothing is left over: the next clean press confirms the prompt.
                live.draw();
                for (by, stops) in [("click", live.click()), ("tap", live.stops_of(tap))] {
                    if stops != confirms("prompt-1") {
                        found.push(format!("{name}: the next {by} asked for {stops:?}"));
                    }
                }
                if shown.elapsed() > STALL {
                    return false;
                }
                wrong.extend(found);
                true
            });
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn a_finger_whose_lift_was_never_seen_neither_stops_nor_blocks_a_later_press() {
        use TouchState::*;
        let first: fn(&mut Live) = |live| live.touch(&[(1, Start, true)]);
        let steps: [(fn(&mut Live), Stops); 8] = [
            (first, plain()),
            (
                |live| live.touch(&[(2, Start, true), (1, Stop, true)]),
                plain(),
            ),
            // The next update does not list finger 2: it lifted unseen.
            (tap, confirms("prompt-1")),
            // Its id comes back with a finger that lands beside the button, or on it.
            (|live| live.touch(&[(2, Start, false)]), vec![]),
            (|live| live.touch(&[(2, Stop, true)]), vec![]),
            (first, plain()),
            (first, plain()),
            (
                |live| live.touch(&[(1, Stop, true)]),
                vec![Some("prompt-1".into())],
            ),
        ];
        unstalled(|| {
            let mut live = live(HashMap::new());
            let shown = Instant::now();
            live.show(faulted(Some("prompt-1")));
            live.draw();
            if shown.elapsed() > STALL {
                return false;
            }
            for (index, (step, stops)) in steps.iter().enumerate() {
                // The gate repeats the message: the hint stands for as long as the test takes. It
                // is dated when `show` begins.
                let shown = Instant::now();
                live.show(faulted(Some("prompt-1")));
                let asked = live.stops_of(step);
                if shown.elapsed() > STALL {
                    return false;
                }
                assert_eq!(&asked, stops, "step {index}");
            }
            true
        });
    }

    #[test]
    fn a_mouse_press_whose_release_was_never_seen_blocks_no_later_press() {
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        let estop = window.estop_center(cx, panel);
        window.mouse_down_at(cx, panel, estop);
        assert_eq!(window.take_stops(), plain());
        // The release went to nobody: the mouse is pressed again.
        window.click_at(cx, panel, estop);
        assert_eq!(window.take_stops(), confirms("prompt-1"));
        // Nothing holds E-Stop any more: a list opens, and the next click confirms too.
        let list = face(cx, panel, 0);
        window.mouse_down_at(cx, panel, list);
        assert_eq!(open_lists(cx, panel).len(), 1);
        window.mouse_up_at(cx, panel, list);
        close_lists(cx, panel, &mut window);
        window.click_at(cx, panel, estop);
        assert_eq!(window.take_stops(), confirms("prompt-1"));
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_menu_of_another_page_takes_no_press_from_estop_but_spoils_the_click() {
        use TouchState::*;
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        let menu = live.panel.root.button(&live.cx, ids!(load)).area();
        for open_before in [true, false] {
            if open_before {
                live.cx.fingers.sweep_lock(menu);
            }
            let press = |live: &mut Live| live.touch(&[(1, Start, true)]);
            assert_eq!(live.stops_of(press), plain(), "open before {open_before}");
            if !open_before {
                live.cx.fingers.sweep_lock(menu);
            }
            let release = |live: &mut Live| live.touch(&[(1, Stop, true)]);
            assert_eq!(live.stops_of(release), [], "open before {open_before}");
            live.cx.fingers.sweep_unlock(menu);
        }
        assert_eq!(live.stops_of(tap), confirms("prompt-1"));
    }

    #[test]
    fn a_mouse_press_the_host_cancels_confirms_nothing_and_blocks_no_later_press() {
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        assert_eq!(live.stops_of(Live::press), plain());
        let cancel = |live: &mut Live| {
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
        };
        assert_eq!(live.stops_of(cancel), []);
        // The mouse does not hold E-Stop any more, though its release is still to come.
        assert_eq!(live.stops_of(tap), confirms("prompt-1"));
        assert_eq!(live.stops_of(Live::release), []);
        assert_eq!(live.stops_of(tap), confirms("prompt-1"));
        assert_eq!(live.click(), confirms("prompt-1"));
    }

    /// Down and up within one frame reaches the page as the end alone, and down and moved as a move.
    #[test]
    fn a_touch_not_seen_to_land_stops_once_and_confirms_nothing() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        for state in [Stop, Cancel, Move] {
            for others in [&[][..], &[(2, Start, false)], &[(2, Stable, false)]] {
                let case = format!("{state:?}, with {others:?}");
                if others.contains(&(2, Stable, false)) {
                    window.touch(cx, panel, &[(2, Start, false)]);
                }
                window.touch(cx, panel, &[others, &[(1, state, true)]].concat());
                assert_eq!(window.take_stops(), plain(), "{case}");
                if state == Move {
                    window.touch(cx, panel, &[(1, Move, true)]);
                    window.touch(cx, panel, &[(1, Stop, true)]);
                    assert_eq!(window.take_stops(), [], "{case}");
                }
                window.touch(cx, panel, &[(2, Stop, false)]);
                window.touch(cx, panel, &[(1, state, false)]);
                window.touch(cx, panel, &[(1, Stop, false)]);
                assert_eq!(window.take_stops(), [], "{case}: beside it");
                let estop = window.estop_center(cx, panel);
                window.tap_at(cx, panel, estop);
                assert_eq!(window.take_stops(), confirms("prompt-1"), "{case}");
            }
        }
        // A finger that landed elsewhere and slides on to E-Stop did not press it.
        window.touch(cx, panel, &[(1, Start, false)]);
        for state in [Move, Stable, Stop] {
            window.touch(cx, panel, &[(1, state, true)]);
        }
        assert_eq!(window.take_stops(), []);
        // Nor did one that the page first sees at rest.
        for state in [Stable, Move, Stop] {
            window.touch(cx, panel, &[(1, state, true)]);
        }
        assert_eq!(window.take_stops(), []);
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn only_the_primary_mouse_button_pressed_on_estop_stops() {
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        let estop = window.estop_center(cx, panel);
        // Pressed elsewhere and let go on E-Stop.
        window.mouse_down_elsewhere(cx, panel);
        window.mouse_move_at(cx, panel, estop);
        window.mouse_up_at(cx, panel, estop);
        assert_eq!(window.take_stops(), []);
        let other = |window: &mut Window, cx: &mut Cx, panel: &mut OrchestrationPanel| {
            let event = Event::MouseDown(MouseDownEvent {
                abs: estop,
                button: MouseButton::SECONDARY,
                window_id: WINDOW,
                modifiers: KeyModifiers::default(),
                handled: std::cell::Cell::new(Area::Empty),
                time: window.time,
            });
            window.send(cx, panel, &event);
        };
        other(&mut window, cx, panel);
        assert_eq!(window.take_stops(), []);
        // Pressed with the primary one, it confirms only if no other button came in between.
        for (spoiled, named) in [(true, vec![]), (false, vec![Some("prompt-1".into())])] {
            window.mouse_down_at(cx, panel, estop);
            assert_eq!(window.take_stops(), plain());
            if spoiled {
                other(&mut window, cx, panel);
            }
            window.mouse_up_at(cx, panel, estop);
            assert_eq!(window.take_stops(), named);
        }
        panel.control.take().unwrap().shutdown();
    }

    /// Makepad tells a widget that a pointer holds of every other press, wherever it lands.
    #[test]
    fn a_press_stops_in_its_own_event_whatever_another_pointer_holds() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        let held: [(&[LiveId], bool); 7] = [
            (ids!(load), false),
            (ids!(cloud_url), false),
            (ids!(scrub), false),
            (ids!(task_picker), true),
            (ids!(mode), true),
            (ids!(camera), true),
            (ids!(estop_bar), false),
        ];
        for (path, is_list) in held {
            for (holder_is_mouse, estop_by_mouse) in [(true, false), (false, true), (false, false)]
            {
                let case = format!("{path:?}, held by the mouse {holder_is_mouse}");
                window.draw(cx, panel);
                let estop = window.estop_center(cx, panel);
                let rect = panel.root.widget(cx, path).area().clipped_rect(cx);
                let at = rect.pos + dvec2(rect.size.x - 8.0, rect.size.y * 0.5);
                if holder_is_mouse {
                    window.mouse_down_at(cx, panel, at);
                } else {
                    window.touch_at(cx, panel, &[(1, Start, at)]);
                }
                assert_eq!(open_lists(cx, panel).len(), usize::from(is_list), "{case}");
                assert_eq!(window.take_stops(), [], "{case}");
                let other = (!holder_is_mouse).then_some((1, Stable, at));
                let mut press = |down: bool| {
                    match (estop_by_mouse, down) {
                        (true, true) => window.mouse_down_at(cx, panel, estop),
                        (true, false) => window.mouse_up_at(cx, panel, estop),
                        (false, _) => {
                            let finger = (2, if down { Start } else { Stop }, estop);
                            let fingers: Vec<_> = other.into_iter().chain([finger]).collect();
                            window.touch_at(cx, panel, &fingers);
                        }
                    }
                    window.take_stops()
                };
                assert_eq!(press(true), plain(), "{case}");
                // A pointer that rests elsewhere has no part in the click. An open list does.
                let named = (!is_list).then(|| Some("prompt-1".into()));
                assert_eq!(press(false), Vec::from_iter(named), "{case}");
                if holder_is_mouse {
                    window.mouse_up_at(cx, panel, at);
                } else {
                    window.touch_at(cx, panel, &[(1, Stop, at)]);
                }
                close_lists(cx, panel, &mut window);
                assert_eq!(window.take_stops(), [], "{case}");
            }
        }
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn without_a_gateway_a_click_sends_one_stop_over_telemetry() {
        let mut live = live(HashMap::new());
        live.show(faulted(Some("prompt-1")));
        live.draw();
        live.panel.control.take().unwrap().shutdown();
        let sent = |live: &Live| live.robot.params("robot.estop").len();
        live.press();
        wait_for("the stop", || sent(&live) == 1);
        // It could not name the prompt.
        live.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(sent(&live), 1);
        assert!(live.gateway.params("stop").is_empty());
    }

    /// The gate while the robot is in a fault: it latches a plain stop and waits a second for an
    /// ESTOPPED that does not come. A stop that names the prompt is confirmed.
    fn gate_in_fault(op: &str, params: &Value) -> (Duration, Option<&'static str>) {
        match op {
            "stop" if params["recover_prompt"].is_null() => {
                (Duration::from_secs(1), Some("STOP_UNCONFIRMED"))
            }
            // The worker is still busy with this when E-Stop is clicked.
            "release_session" => (Duration::from_millis(300), None),
            _ => (Duration::ZERO, None),
        }
    }

    /// The gateway does not answer a plain stop before Studio gives up on it.
    fn gate_stuck_in_fault(op: &str, params: &Value) -> (Duration, Option<&'static str>) {
        match gate_in_fault(op, params) {
            (_, Some(code)) => (Duration::from_secs(3), Some(code)),
            answer => answer,
        }
    }

    #[test]
    fn a_confirming_click_sends_both_stops_though_the_first_still_waits() {
        const WAITING: &str = "E-stop requested. Waiting for the robot to confirm…";
        let answers: [(&str, crate::test_robot::Answer); 2] = [
            ("in a fault", gate_in_fault),
            ("stuck", gate_stuck_in_fault),
        ];
        for (gate, answer) in answers {
            for (case, busy, sent_first, presses_again) in [
                ("the first one waits for its answer", false, true, false),
                ("neither is sent yet", true, false, false),
                (
                    "neither is sent as E-Stop is pressed again",
                    true,
                    false,
                    true,
                ),
            ] {
                let case = format!("the gate is {gate}; {case}");
                let mut live = live(HashMap::new());
                live.gateway.answer_with(answer);
                live.show(faulted(Some("prompt-1")));
                live.draw();
                if busy {
                    live.panel.control_request(ControlAction::Release).unwrap();
                    wait_for("the release", || {
                        !live.gateway.params("release_session").is_empty()
                    });
                }
                let mut shown = Vec::new();
                live.press();
                if sent_first {
                    wait_for("the stop", || !live.gateway.params("stop").is_empty());
                }
                live.release();
                assert_eq!(live.sent_after(0).len(), usize::from(sent_first), "{case}");
                if presses_again {
                    live.touch(&[(1, TouchState::Start, true)]);
                }
                let asked = live.window.take_stops();
                assert_eq!(asked.len(), 2 + usize::from(presses_again), "{case}");
                while live.panel.control_busy {
                    live.panel.poll_arp(Instant::now());
                    if shown.last() != Some(&live.panel.control_status) {
                        shown.push(live.panel.control_status.clone());
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                // A plain stop joins one that still waits, but never takes the prompt away.
                assert_eq!(live.sent_after(0), confirms("prompt-1"), "{case}");
                // The first one's STOP_UNCONFIRMED is never shown as the result.
                assert_eq!(shown.len(), 2, "{case}: {shown:?}");
                assert_eq!(shown[0], WAITING, "{case}");
                assert!(
                    shown[1].ends_with(arp_label(ArpState::Estopped)),
                    "{case}: {shown:?}"
                );
            }
        }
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
            let hint = self.panel.root.widget(&self.cx, ids!(recover_hint));
            let drawn = hint.borrow::<RecoverHint>().unwrap().drawn.clone();
            assert_eq!(drawn.as_deref(), Some("prompt-1"));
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
        assert_eq!(live.stops_of(tap), confirms("prompt-1"));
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
        assert_eq!(live.click(), confirms("prompt-1"));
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
            assert_eq!(live.click(), confirms("prompt-1"));
            assert_eq!(live.stops_of(tap), confirms("prompt-1"));
        }
    }

    const EVERY: [&[LiveId]; 40] = [
        ids!(cloud_url),
        ids!(cloud_token),
        ids!(project),
        ids!(load),
        ids!(task_picker),
        ids!(device_id),
        ids!(claim),
        ids!(local_task),
        ids!(local_steps),
        ids!(local_create),
        ids!(zenoh_endpoint),
        ids!(link),
        ids!(unlink),
        ids!(gateway_url),
        ids!(gateway_token),
        ids!(robot_id),
        ids!(arp_connect),
        ids!(lease),
        ids!(reset),
        ids!(mode),
        ids!(enable),
        ids!(release),
        ids!(handback),
        ids!(tracking_lamp),
        ids!(tracking_text),
        ids!(source),
        ids!(calibrate),
        ids!(abnormal),
        ids!(start),
        ids!(mark),
        ids!(stop),
        ids!(retry),
        ids!(abandon),
        ids!(live_view),
        ids!(camera),
        ids!(scrub),
        ids!(frame_count),
        ids!(upload),
        ids!(discard),
        ids!(review),
    ];

    /// M-1 of the final review. The two rows of buttons go on in the next line where the page is
    /// too narrow: from 490 px on, every control of the page is inside it. E-Stop and the texts
    /// beside it stay where they are.
    #[test]
    fn every_control_is_inside_the_page_from_490_px_on() {
        let alone = {
            let (cx, panel, _) = offline();
            panel.root.button(&cx, ids!(estop)).area().rect(&cx)
        };
        let mut beside = None;
        for width in [PAGE.x, SMALL.x, 490.0] {
            let mut live = Live::sized(dvec2(width, 3000.0));
            live.show(latched_in_fault());
            live.draw();
            assert_eq!(live.rect(ids!(estop)), alone, "{width}");
            // The hint takes more lines where the page is narrow; the line comes after it.
            let (hint, line) = (
                live.rect(ids!(recover_hint_text)),
                live.rect(ids!(safety_line)),
            );
            let starts = (hint.pos, line.pos.x);
            assert_eq!(*beside.get_or_insert(starts), starts, "{width}");
            assert!(line.pos.y >= hint.pos.y + hint.size.y, "{width}");
            // Every row is below the bar.
            let bar = live.rect(ids!(estop_bar));
            assert!(
                live.rect(ids!(cloud_url)).pos.y >= bar.pos.y + bar.size.y,
                "{width}"
            );
            if width == PAGE.x {
                continue;
            }
            for path in EVERY {
                let rect = live.rect(path);
                let inside = rect.pos.x >= 0.0 && rect.pos.x + rect.size.x <= width;
                assert!(rect.size.x > 0.0 && inside, "{width}: {path:?} at {rect:?}");
            }
            if width == 490.0 {
                for (first, last) in [
                    (ids!(arp_connect), ids!(handback)),
                    (ids!(abnormal), ids!(abandon)),
                ] {
                    assert!(
                        live.rect(last).pos.y > live.rect(first).pos.y,
                        "{last:?} did not wrap"
                    );
                }
            }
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
        // The gate repeats the message: each look and each press comes before the driver could be
        // silent, or the run counts for nothing.
        for size in [SMALL, dvec2(480.0, 320.0), dvec2(320.0, 240.0)] {
            unstalled(|| {
                let mut live = live(HashMap::new());
                live.window.size = size;
                let shown = Instant::now();
                live.show(faulted(Some("prompt-1")));
                live.draw();
                if shown.elapsed() > STALL {
                    return false;
                }
                assert!(
                    live.in_view(ids!(estop)),
                    "{size:?}: {:?}",
                    live.rect(ids!(estop))
                );
                // The hint coming up neither moves nor shrinks it.
                assert_eq!(live.rect(ids!(estop)), alone, "{size:?}");
                live.assert_hint_in_view();
                for scrolled in [0.0, 150.0, 2000.0] {
                    let shown = Instant::now();
                    live.show(faulted(Some("prompt-1")));
                    live.scroll(ScrollPhase::None, scrolled);
                    live.draw();
                    if shown.elapsed() > STALL {
                        return false;
                    }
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
                for press in [Live::click as fn(&mut Live) -> Stops, |live| {
                    live.stops_of(tap)
                }] {
                    let shown = Instant::now();
                    live.show(faulted(Some("prompt-1")));
                    live.draw();
                    let stops = press(&mut live);
                    if shown.elapsed() > STALL {
                        return false;
                    }
                    assert_eq!(stops, confirms("prompt-1"), "{size:?}");
                }
                true
            });
        }
    }

    #[test]
    fn a_press_that_slides_on_estop_never_scrolls_the_page_or_takes_the_stop_back() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        window.size.y = 700.0;
        window.draw(cx, panel);
        let estop = panel.root.button(cx, ids!(estop)).area().rect(cx);
        let page = |cx: &Cx, panel: &OrchestrationPanel| {
            panel.root.button(cx, ids!(load)).area().rect(cx).pos.y
        };
        let before = page(cx, panel);
        let (top, bottom) = (estop.pos.y + 2.0, estop.pos.y + estop.size.y - 2.0);
        let at = |y: f64| dvec2(estop.pos.x + estop.size.x * 0.5, y);
        // The click is clean as long as it ends on E-Stop, also when it left it in between.
        for (slides_to, lift, confirmed) in [
            (top, top, true),
            (top - 60.0, top - 60.0, false),
            (bottom + 200.0, bottom + 200.0, false),
            (bottom + 200.0, top, true),
        ] {
            window.touch_at(cx, panel, &[(1, Start, at(bottom))]);
            assert_eq!(window.take_stops(), plain());
            for part in [0.3, 0.6, 1.0] {
                let y = bottom + (slides_to - bottom) * part;
                window.touch_at(cx, panel, &[(1, Move, at(y))]);
                window.draw(cx, panel);
            }
            window.touch_at(cx, panel, &[(1, Stop, at(lift))]);
            window.draw(cx, panel);
            assert_eq!(page(cx, panel), before, "the page scrolled");
            let named = confirmed.then(|| Some("prompt-1".into()));
            assert_eq!(window.take_stops(), Vec::from_iter(named), "to {slides_to}");
        }
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_press_another_widget_takes_over_has_stopped_and_confirms_nothing() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = hinted();
        window.touch(&mut cx, &mut panel, &[(1, Start, true)]);
        cx.fingers
            .cancel_digit_except(live_id_num!(touch, 1_u64).into(), Area::Empty);
        window.touch(&mut cx, &mut panel, &[(1, Stable, true)]);
        let area = panel.root.button(&cx, ids!(estop)).area();
        assert!(!cx.fingers.is_area_captured(area));
        window.touch(&mut cx, &mut panel, &[(1, Stop, true)]);
        assert_eq!(window.take_stops(), plain());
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
                        let press = live.stops_of(|live| match mouse {
                            true => live.press(),
                            false => live.touch(&[(1, TouchState::Start, true)]),
                        });
                        if live.is_open(list) {
                            wrong.push(format!("{case}: the press left the list open"));
                        }
                        let release = live.stops_of(|live| match mouse {
                            true => live.release(),
                            false => live.touch(&[(1, TouchState::Stop, true)]),
                        });
                        // The list hid part of the page: the click confirms nothing.
                        if press != plain() || !release.is_empty() {
                            wrong.push(format!("{case}: {press:?}, then {release:?}"));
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
            assert_eq!(live.stops_of(tap), confirms("prompt-1"));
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
    fn a_list_touched_as_estop_is_pressed_or_let_go_stays_closed() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = offline();
        for list in LISTS {
            fill_list(&mut cx, &panel, list, 3, 0);
            for first in [true, false] {
                window.draw(&mut cx, &panel);
                let estop = window.estop_center(&mut cx, &panel);
                let face = panel.root.widget(&cx, list).area().rect(&cx).center();
                for (on_estop, on_list) in [(Start, Start), (Stable, Stop), (Stop, Start)] {
                    let mut both = vec![(1, on_estop, estop), (2, on_list, face)];
                    if !first {
                        both.reverse();
                    }
                    window.touch_at(&mut cx, &mut panel, &both);
                    let case = format!("{list:?}, {on_estop:?}, E-Stop first {first}");
                    let stops = vec![None; usize::from(on_estop == Start)];
                    assert_eq!(window.take_stops(), stops, "{case}");
                    assert!(open_lists(&cx, &panel).is_empty(), "{case}");
                    window.draw(&mut cx, &panel);
                }
                window.touch_at(&mut cx, &mut panel, &[(2, Stop, face)]);
                assert_eq!(window.take_stops(), []);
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
            assert_eq!(window.take_stops(), plain());
            assert!(!is_open(&cx, &panel, ids!(camera)));
            let taken = cx.fingers.touch_capture_area(2);
            for path in under {
                let area = panel.root.widget(&cx, path).area();
                assert_ne!(taken, Some(area), "pressed {path:?}");
            }
            window.touch_at(&mut cx, &mut panel, &[(1, Stop, estop), (2, Stop, row)]);
            assert_eq!(window.take_stops(), []);
            let camera = panel.root.drop_down(&cx, ids!(camera));
            assert_eq!(camera.selected_item(), 0);
        }
        panel.control.take().unwrap().shutdown();
    }

    /// `offline`, with rows in every list and the recovery hint for `prompt-1` on screen.
    fn hinted() -> (Cx, OrchestrationPanel, Window) {
        let (mut cx, mut panel, mut window) = offline();
        window.only_estop = true;
        for list in LISTS {
            fill_list(&mut cx, &panel, list, 6, 2);
        }
        prompt(&mut cx, &mut panel, Some("prompt-1"));
        window.draw(&mut cx, &panel);
        (cx, panel, window)
    }

    /// The gate opens this prompt, or ends it. It stays fresh however long the test takes.
    fn prompt(cx: &mut Cx, panel: &mut OrchestrationPanel, id: Option<&str>) {
        let now = Instant::now();
        panel.apply_robot_state(cx, faulted(id), now + Duration::from_secs(3600));
        panel.render(cx, now);
    }

    fn face(cx: &Cx, panel: &OrchestrationPanel, list: usize) -> Vec2d {
        let rect = panel.root.widget(cx, LISTS[list]).area().clipped_rect(cx);
        assert!(rect.size.y > 0.0, "{:?} is out of view", LISTS[list]);
        rect.center()
    }

    fn selections(cx: &Cx, panel: &OrchestrationPanel) -> [usize; 3] {
        LISTS.map(|list| panel.root.drop_down(cx, list).selected_item())
    }

    const PAIRS: [(usize, usize); 6] = [(0, 1), (0, 2), (1, 2), (1, 0), (2, 0), (2, 1)];

    /// Every list closed and drawn, whatever a test left open.
    fn close_lists(cx: &mut Cx, panel: &OrchestrationPanel, window: &mut Window) {
        for list in LISTS {
            let list = panel.root.drop_down(cx, list);
            list.borrow_mut().unwrap().set_closed(cx);
        }
        window.draw(cx, panel);
    }

    /// A finger holds one drop-down while the mouse clicks another one twice.
    fn open_by_two_pointers(
        cx: &mut Cx,
        panel: &mut OrchestrationPanel,
        window: &mut Window,
        (held, clicked): (usize, usize),
        drawn: bool,
        mut check: impl FnMut(&Cx, &OrchestrationPanel),
    ) {
        let (held, clicked) = (face(cx, panel, held), face(cx, panel, clicked));
        let mut after = |cx: &mut Cx, panel: &OrchestrationPanel, window: &mut Window| {
            if drawn {
                window.draw(cx, panel);
            }
            check(cx, panel);
        };
        window.touch_at(cx, panel, &[(1, TouchState::Start, held)]);
        after(cx, panel, window);
        for _ in 0..2 {
            window.mouse_down_at(cx, panel, clicked);
            after(cx, panel, window);
            window.mouse_up_at(cx, panel, clicked);
            after(cx, panel, window);
        }
    }

    /// Makepad draws every list with the same menu. Two in one frame, the second with fewer rows,
    /// panic in its draw.
    #[test]
    fn two_pointers_never_open_two_lists() {
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        for (list, rows) in LISTS.into_iter().zip([6, 2, 3]) {
            fill_list(cx, panel, list, rows, 0);
        }
        window.draw(cx, panel);
        for pair in PAIRS {
            let held = face(cx, panel, pair.0);
            open_by_two_pointers(cx, panel, &mut window, pair, true, |cx, panel| {
                let open = open_lists(cx, panel);
                assert!(open.len() <= 1, "{pair:?}: {open:?} are open");
            });
            let open = open_lists(cx, panel);
            // The held one: it hears the click last, or its list keeps the other from hearing it.
            assert_eq!(open, [pair.0], "{pair:?}");
            window.touch_at(cx, panel, &[(1, TouchState::Stop, held)]);
            close_lists(cx, panel, &mut window);
        }
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn estop_takes_its_first_press_whatever_two_pointers_opened() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        let mut wrong = Vec::new();
        for pair in PAIRS {
            for case in 0..8 {
                let [mouse, lifted, drawn] = [1, 2, 4].map(|bit| case & bit != 0);
                let case = format!("{pair:?}, mouse {mouse}, lifted {lifted}, drawn {drawn}");
                let held = face(cx, panel, pair.0);
                open_by_two_pointers(cx, panel, &mut window, pair, drawn, |_, _| ());
                if lifted {
                    window.touch_at(cx, panel, &[(1, Stop, held)]);
                }
                let selected = selections(cx, panel);
                let estop = window.estop_center(cx, panel);
                window.take_stops();
                let mut press = |cx: &mut Cx, panel: &mut OrchestrationPanel, down: bool| {
                    match (mouse, down) {
                        (true, true) => window.mouse_down_at(cx, panel, estop),
                        (true, false) => window.mouse_up_at(cx, panel, estop),
                        (false, _) => {
                            let mut fingers = vec![(5, if down { Start } else { Stop }, estop)];
                            if !lifted {
                                fingers.push((1, Stable, held));
                            }
                            window.touch_at(cx, panel, &fingers);
                        }
                    }
                    if !open_lists(cx, panel).is_empty() || cx.sweep_lock_area().is_some() {
                        wrong.push(format!("{case}: a list is open, down {down}"));
                    }
                    if drawn {
                        window.draw(cx, panel);
                    }
                    window.take_stops()
                };
                let stops = [press(cx, panel, true), press(cx, panel, false)];
                if stops != [plain(), Vec::new()] {
                    wrong.push(format!("{case}: {stops:?}"));
                }
                if selections(cx, panel) != selected {
                    wrong.push(format!("{case}: chose a row"));
                }
                window.touch_at(cx, panel, &[(1, Stop, held)]);
                close_lists(cx, panel, &mut window);
            }
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn no_list_opens_or_is_chosen_from_while_a_pointer_holds_estop() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        let mut wrong = Vec::new();
        for list in 0..LISTS.len() {
            for case in 0..8 {
                let [mouse, on_row, slides_off] = [1, 2, 4].map(|bit| case & bit != 0);
                let case =
                    format!("{list}: mouse {mouse}, on a row {on_row}, slides off {slides_off}");
                let estop = window.estop_center(cx, panel);
                let (here, other) = (face(cx, panel, list), face(cx, panel, (list + 1) % 3));
                window.touch_at(cx, panel, &[(2, Start, here)]);
                window.draw(cx, panel);
                let row = rows(cx, panel, LISTS[list])[4].1.center();
                if on_row {
                    window.touch_at(cx, panel, &[(2, Stop, here)]);
                    window.touch_at(cx, panel, &[(2, Start, row)]);
                }
                let selected = selections(cx, panel);
                let held = if on_row { row } else { here };
                window.take_stops();
                // E-Stop is pressed, the first finger slides on to its drop-down, and a third one
                // taps another.
                let steps: [&[(u64, TouchState, Vec2d)]; 4] = [
                    &[(2, Stable, held)],
                    &[(2, Move, here)],
                    &[(2, Stable, here), (3, Start, other)],
                    &[(2, Stable, here), (3, Stop, other)],
                ];
                for (index, others) in steps.into_iter().enumerate() {
                    let mut fingers = others.to_vec();
                    match (mouse, index) {
                        (true, 0) => window.mouse_down_at(cx, panel, estop),
                        (true, _) => window.touch_at(cx, panel, &fingers),
                        (false, _) => {
                            let state = if index == 0 { Start } else { Stable };
                            fingers.push((1, state, estop));
                            window.touch_at(cx, panel, &fingers);
                        }
                    }
                    let open = open_lists(cx, panel);
                    if !open.is_empty() {
                        wrong.push(format!("{case}: {open:?} open after step {index}"));
                    }
                    let stops = window.take_stops();
                    if stops != vec![None; usize::from(index == 0)] {
                        wrong.push(format!("{case}: {stops:?} after step {index}"));
                    }
                    window.draw(cx, panel);
                }
                let at = if slides_off { row } else { estop };
                if mouse {
                    window.mouse_move_at(cx, panel, at);
                    window.mouse_up_at(cx, panel, at);
                } else {
                    window.touch_at(cx, panel, &[(1, Move, at), (2, Stable, here)]);
                    window.touch_at(cx, panel, &[(1, Stop, at), (2, Stable, here)]);
                }
                let stops = window.take_stops();
                if !stops.is_empty() {
                    wrong.push(format!("{case}: {stops:?} as it lifts"));
                }
                if selections(cx, panel) != selected {
                    wrong.push(format!("{case}: chose {:?}", selections(cx, panel)));
                }
                window.draw(cx, panel);
                window.touch_at(cx, panel, &[(2, Stop, here)]);
                close_lists(cx, panel, &mut window);
                // Nothing is left over: the list opens as before, and its row can be chosen.
                window.open_list(cx, panel, LISTS[list]);
                window.tap_at(cx, panel, row);
                if selections(cx, panel)[list] != 4 {
                    wrong.push(format!("{case}: the list does not work afterwards"));
                }
                let reset = panel.root.drop_down(cx, LISTS[list]);
                reset.set_selected_item(cx, 2);
                window.draw(cx, panel);
            }
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
        panel.control.take().unwrap().shutdown();
    }

    impl Window {
        /// The shell shows another page, or this one again. It does so as it handles an event,
        /// which every page then gets too, also a hidden one.
        fn show_page(&mut self, cx: &mut Cx, panel: &mut OrchestrationPanel, shown: bool) {
            panel.root.set_visible(cx, shown);
            self.send(cx, panel, &Event::Actions(Vec::new()));
            self.draw(cx, panel);
        }
    }

    #[test]
    fn a_press_whose_end_the_hidden_page_missed_is_not_held_afterwards() {
        use TouchState::*;
        let mut wrong = Vec::new();
        for pressed_by in [
            "a finger",
            "a finger, its lift never sent",
            "a second finger, its lift never sent",
            "the mouse",
        ] {
            let (mut cx, mut panel, mut window) = hinted();
            let (cx, panel) = (&mut cx, &mut panel);
            let estop = window.estop_center(cx, panel);
            if pressed_by == "the mouse" {
                window.mouse_down_at(cx, panel, estop);
            } else {
                window.touch_at(cx, panel, &[(1, Start, estop)]);
            }
            if pressed_by.starts_with("a second") {
                window.touch_at(cx, panel, &[(1, Stop, estop), (2, Start, estop)]);
            }
            window.take_stops();
            window.show_page(cx, panel, false);
            match pressed_by {
                "the mouse" => window.mouse_up_at(cx, panel, estop),
                "a finger" => window.touch_at(cx, panel, &[(1, Stop, estop)]),
                _ => {}
            }
            window.show_page(cx, panel, true);
            assert_eq!(
                window.take_stops(),
                [],
                "{pressed_by}: a hidden page stopped"
            );
            // It does not keep a list from opening.
            let camera = face(cx, panel, 2);
            window.click_at(cx, panel, camera);
            if open_lists(cx, panel) != [2] {
                wrong.push(format!("after {pressed_by}: no list opens"));
            }
            window.draw(cx, panel);
            close_lists(cx, panel, &mut window);
            // A clean press confirms the prompt: the mouse first, as a touch update lists the
            // fingers that are down.
            for mouse in [true, true, false] {
                if mouse {
                    window.click_at(cx, panel, estop);
                } else {
                    window.tap_at(cx, panel, estop);
                }
                let stops = window.take_stops();
                if stops != confirms("prompt-1") {
                    wrong.push(format!("after {pressed_by}, mouse {mouse}: {stops:?}"));
                }
            }
            panel.control.take().unwrap().shutdown();
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn a_press_from_before_the_page_was_hidden_confirms_nothing() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        let estop = window.estop_center(cx, panel);
        let away_and_back = |cx: &mut Cx, panel: &mut OrchestrationPanel, window: &mut Window| {
            window.show_page(cx, panel, false);
            window.show_page(cx, panel, true);
        };
        window.mouse_down_at(cx, panel, estop);
        assert_eq!(window.take_stops(), plain());
        away_and_back(cx, panel, &mut window);
        window.mouse_up_at(cx, panel, estop);
        assert_eq!(window.take_stops(), []);
        window.touch_at(cx, panel, &[(1, Start, estop)]);
        assert_eq!(window.take_stops(), plain());
        away_and_back(cx, panel, &mut window);
        // It is known all the same: moving on E-Stop is no new press.
        window.touch_at(cx, panel, &[(1, Move, estop)]);
        window.touch_at(cx, panel, &[(1, Stop, estop)]);
        assert_eq!(window.take_stops(), []);
        // A finger that landed on another page never pressed E-Stop, whatever its id.
        window.touch_at(cx, panel, &[(1, Start, estop)]);
        assert_eq!(window.take_stops(), plain());
        window.show_page(cx, panel, false);
        window.touch_at(cx, panel, &[(1, Stop, estop)]);
        window.touch_at(cx, panel, &[(1, Start, estop)]);
        window.show_page(cx, panel, true);
        window.touch_at(cx, panel, &[(1, Move, estop)]);
        window.touch_at(cx, panel, &[(1, Stop, estop)]);
        assert_eq!(window.take_stops(), []);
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
    fn random_pointers_keep_the_rules_of_estop_and_the_lists() {
        let setting = |name, default| {
            let value = std::env::var(name).ok();
            value.map_or(default, |value| value.parse::<u64>().unwrap())
        };
        let first = setting("ESTOP_RANDOM_SEED", 1);
        let sequences = setting("ESTOP_RANDOM_SEQUENCES", 1000) as u32;
        std::thread::scope(|scope| {
            for seed in first..first + 4 {
                scope.spawn(move || random_pointers(seed, sequences));
            }
        });
    }

    /// Where a pointer is in the random test, for its trace.
    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug)]
    enum Place {
        Estop,
        Face(usize),
        /// A row of the open list, or where one was last.
        Row,
        /// Between E-Stop and the drop-downs.
        Between,
        Away,
    }

    #[derive(Clone, Debug)]
    enum Act {
        Draw,
        /// Another recovery prompt, or none.
        Prompt(bool),
        ShowPage(bool),
        MouseDown(Place, Vec2d),
        MouseMove(Place, Vec2d),
        MouseUp(Place, Vec2d),
        Touch(Vec<(u64, TouchState, Place, Vec2d)>),
    }

    /// What the random test knows of a pointer that is down.
    #[derive(Clone)]
    struct Down {
        place: Place,
        at: Vec2d,
        /// It pressed E-Stop, and the page was shown all the time since.
        on_estop: bool,
        /// The prompt it confirms if it is let go on E-Stop now.
        confirms: Option<String>,
    }

    /// Fingers and a mouse do anything, while the page is drawn or not, hidden and shown, and
    /// recovery prompts come and go. Some touches are seen only by their end or a move, and some
    /// lifts never. After every event:
    /// - it asked for one plain stop if a pointer landed on E-Stop in it, and for none otherwise;
    /// - it asked for a stop that names a prompt exactly if a clean click that began with the hint
    ///   for that prompt on screen ended on E-Stop in it;
    /// - at most one list is open, and none if a pointer holds E-Stop or the page is hidden, but a
    ///   single press on a drop-down opened one;
    /// - a row was chosen only from a list that was open, with no pointer on E-Stop.
    fn random_pointers(seed: u64, sequences: u32) {
        use TouchState::*;
        const MOUSE: u64 = 0;
        let (mut cx, mut panel, mut window) = offline();
        window.only_estop = true;
        let (cx, panel) = (&mut cx, &mut panel);
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut below = |n: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random >> 16) % n
        };
        // Two long lists, opened at a row far down.
        for (list, rows) in LISTS.into_iter().zip([40, 40, 3]) {
            fill_list(cx, panel, list, rows, rows * 3 / 4);
        }
        window.draw(cx, panel);
        let rect = panel.root.button(cx, ids!(estop)).area().clipped_rect(cx);
        let bar = panel.root.widget(cx, ids!(estop_bar)).area().rect(cx);
        let between = dvec2(rect.center().x, bar.pos.y + bar.size.y + 6.0);
        let (mut faces, mut row_at, mut prompts) = ([between; 3], between, 0);
        let (mut current, mut drawn): (Option<String>, Option<String>) = (None, None);
        let mut ghosts = HashSet::new();
        let mut reached = [0; 7];
        for sequence in 0..sequences {
            let mut down: HashMap<u64, Down> = HashMap::new();
            let mut visible = true;
            let mut trace = Vec::new();
            let length = 4 + below(12);
            for index in 0.. {
                // At the end every pointer still down lifts somewhere, and the page is shown.
                let ending = index >= length;
                if ending && down.is_empty() && visible {
                    break;
                }
                let was_open = open_lists(cx, panel);
                let was_selected = selections(cx, panel);
                let button = panel.root.button(cx, ids!(estop)).area();
                let on_button = cx.fingers.is_area_captured(button);
                if visible {
                    faces = std::array::from_fn(|list| face(cx, panel, list));
                }
                let mut spot = |cx: &Cx, panel: &OrchestrationPanel| match below(20) {
                    0..=6 => (
                        Place::Estop,
                        rect.pos + rect.size * (0.1 + 0.8 * below(100) as f64 / 100.0),
                    ),
                    list @ 7..=12 => {
                        let list = list as usize % LISTS.len();
                        (Place::Face(list), faces[list])
                    }
                    13..=16 => {
                        let rows = was_open.first().map(|list| rows(cx, panel, LISTS[*list]));
                        if let Some(rows) = rows.filter(|rows| !rows.is_empty()) {
                            row_at = rows[below(rows.len() as u64) as usize].1.center();
                        }
                        (Place::Row, row_at)
                    }
                    17 | 18 => (Place::Between, between),
                    _ => (Place::Away, dvec2(5.0, 2900.0)),
                };
                let (place, at) = spot(cx, panel);
                let others: [(Place, Vec2d); 3] = std::array::from_fn(|_| spot(cx, panel));
                let act = match below(32) {
                    0..=12 if !visible => Act::ShowPage(true),
                    0..=5 if !ending => Act::Draw,
                    6 if !ending => Act::Prompt(below(4) > 0),
                    7 if !ending => Act::ShowPage(false),
                    8..=13 if down.contains_key(&MOUSE) => Act::MouseUp(place, at),
                    14 | 15 => Act::MouseMove(place, at),
                    8..=13 if !ending => Act::MouseDown(place, at),
                    _ => {
                        // As the platform does, list every finger that is down.
                        let mut fingers = Vec::new();
                        for (uid, (place, at)) in (1..).zip(others) {
                            let finger = match (down.get(&uid), below(24)) {
                                (None, 0..=6) if !ending => (uid, Start, place, at),
                                // Down and up, or moved, within one frame.
                                (None, 7) if !ending => (uid, Stop, place, at),
                                (None, 8) if !ending => (uid, Move, place, at),
                                (None, 9) if !ending => (uid, Cancel, place, at),
                                (None, _) => continue,
                                // Its lift is never seen.
                                (Some(_), 0) => continue,
                                (Some(it), 1..=7) => (uid, Stable, it.place, it.at),
                                (Some(_), 8..=11) => (uid, Move, place, at),
                                (Some(it), 12..=15) => (uid, Stop, it.place, it.at),
                                (Some(_), 16..=19) => (uid, Stop, place, at),
                                (Some(it), _) => (uid, Cancel, it.place, it.at),
                            };
                            let index = below(fingers.len() as u64 + 1) as usize;
                            fingers.insert(index, finger);
                        }
                        if fingers.is_empty() {
                            continue;
                        }
                        Act::Touch(fingers)
                    }
                };
                trace.push(act.clone());
                let pointers = match &act {
                    Act::MouseDown(place, at) => vec![(MOUSE, Start, *place, *at)],
                    Act::MouseMove(place, at) => vec![(MOUSE, Move, *place, *at)],
                    Act::MouseUp(place, at) => vec![(MOUSE, Stop, *place, *at)],
                    Act::Touch(fingers) => {
                        down.retain(|uid, _| {
                            let listed = fingers.iter().any(|finger| finger.0 == *uid);
                            if !listed && *uid != MOUSE {
                                ghosts.insert(*uid);
                            }
                            listed || *uid == MOUSE
                        });
                        fingers.clone()
                    }
                    _ => Vec::new(),
                };
                let by_mouse = matches!(act, Act::MouseDown(..) | Act::MouseMove(..));
                let landed: Vec<_> = pointers
                    .iter()
                    .filter(|it| it.1 == Start || !by_mouse && !down.contains_key(&it.0))
                    .collect();
                let over = |at: Vec2d| visible && rect.contains(at);
                let pressed = landed.iter().any(|it| over(it.3));
                let held = down.values().any(|it| it.on_estop);
                let single = landed.len() == 1 && !held && was_open.is_empty();
                // A press on a drop-down opens its list, or that of another one a finger holds.
                // Makepad can miss it if another finger moves or lifts in the same update, if a
                // finger whose lift was never seen still holds something, or if one is still on the
                // E-Stop button since before the page was hidden.
                let opens = visible
                    && single
                    && ghosts.is_empty()
                    && !on_button
                    && landed.iter().all(|it| faces.contains(&it.3))
                    && pointers.iter().all(|it| matches!(it.1, Start | Stable));
                let mut confirmed = None;
                for (uid, it) in &mut down {
                    let other_mouse = matches!(act, Act::MouseUp(..)) && *uid != MOUSE;
                    if !landed.is_empty() || !was_open.is_empty() || other_mouse {
                        it.confirms = None;
                    }
                }
                let seen_only_so = landed.iter().any(|it| it.1 != Start && over(it.3));
                for &(uid, state, place, at) in &pointers {
                    if by_mouse && state == Move && !down.contains_key(&uid) {
                        continue;
                    }
                    let it = down.entry(uid).or_insert_with(|| Down {
                        place,
                        at,
                        on_estop: over(at),
                        confirms: drawn
                            .clone()
                            .filter(|_| single && state == Start && over(at)),
                    });
                    (it.place, it.at) = (place, at);
                    if matches!(state, Stop | Cancel) {
                        ghosts.remove(&uid);
                        let it = down.remove(&uid).unwrap();
                        if state == Stop && over(at) {
                            let is_current = |id: &String| current.as_ref() == Some(id);
                            confirmed = confirmed.or(it.confirms.filter(is_current));
                        }
                    }
                }
                let mut expected = vec![None; usize::from(pressed)];
                expected.extend(confirmed.clone().map(Some));
                match act {
                    Act::Draw => window.draw(cx, panel),
                    Act::Prompt(some) => {
                        prompts += 1;
                        current = some.then(|| format!("prompt-{prompts}"));
                        prompt(cx, panel, current.as_deref());
                    }
                    Act::ShowPage(shown) => {
                        visible = shown;
                        window.show_page(cx, panel, shown);
                        for it in down.values_mut().filter(|_| !shown) {
                            (it.on_estop, it.confirms) = (false, None);
                        }
                    }
                    Act::MouseDown(_, at) => window.mouse_down_at(cx, panel, at),
                    Act::MouseMove(_, at) => window.mouse_move_at(cx, panel, at),
                    Act::MouseUp(_, at) => window.mouse_up_at(cx, panel, at),
                    Act::Touch(fingers) => {
                        let fingers: Vec<_> = fingers
                            .into_iter()
                            .map(|(uid, state, _, at)| (uid, state, at))
                            .collect();
                        window.touch_at(cx, panel, &fingers);
                    }
                }
                let draws = matches!(trace.last(), Some(Act::Draw | Act::ShowPage(_)));
                if current.is_none() || draws && visible {
                    drawn.clone_from(&current);
                }
                let case = || format!("seed {seed}, sequence {sequence}, after {trace:?}");
                assert_eq!(window.take_stops(), expected, "{}", case());
                let open = open_lists(cx, panel);
                assert!(open.len() <= 1, "{open:?} are open: {}", case());
                assert!(
                    open.is_empty() || visible && !held && !pressed,
                    "{open:?} is open: {}",
                    case()
                );
                assert!(!opens || open.len() == 1, "no list opened: {}", case());
                assert_eq!(
                    cx.sweep_lock_area().is_some(),
                    open.len() == 1,
                    "{}",
                    case()
                );
                let mut chosen = false;
                for (list, was) in was_selected.into_iter().enumerate() {
                    if selections(cx, panel)[list] != was {
                        assert!(
                            was_open == [list] && visible && !held && !pressed,
                            "{list} changed: {}",
                            case()
                        );
                        chosen = true;
                    }
                }
                for (count, reached) in [
                    pressed,
                    confirmed.is_some(),
                    seen_only_so,
                    pressed && landed.len() > 1,
                    was_open != open && !open.is_empty(),
                    pressed && !was_open.is_empty(),
                    chosen,
                ]
                .into_iter()
                .zip(&mut reached)
                .map(|(happened, reached)| (u32::from(happened), reached))
                {
                    *reached += count;
                }
            }
        }
        let names = [
            "presses",
            "prompts confirmed",
            "presses not seen to land",
            "presses as another pointer landed",
            "lists opened",
            "lists closed by a press",
            "rows chosen",
        ];
        println!(
            "seed {seed}: {:?}",
            names.into_iter().zip(reached).collect::<Vec<_>>()
        );
        // The sequences reach what they are for.
        let rare = [4, 50, 20, 20, 4, 8, 40];
        assert!(
            reached
                .iter()
                .zip(rare)
                .all(|(count, rare)| count * rare > sequences),
            "{reached:?}"
        );
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn a_tap_on_a_moving_estop_stops_and_confirms_only_where_estop_is_now() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = hinted();
        let (cx, panel) = (&mut cx, &mut panel);
        for (second, stays) in [(false, true), (true, true), (false, false), (true, false)] {
            let pressed = window.estop_center(cx, panel);
            window.touch_at(cx, panel, &[(1, Start, pressed)]);
            assert_eq!(window.take_stops(), plain());
            window.top = 300.0;
            window.draw(cx, panel);
            let moved = window.estop_center(cx, panel);
            assert!(moved.y > pressed.y + 100.0);
            let mut fingers = vec![(1, Stop, if stays { pressed } else { moved })];
            if second {
                fingers.insert(0, (2, Start, moved + dvec2(0.0, 900.0)));
            }
            window.touch_at(cx, panel, &fingers);
            let named = (!second && !stays).then(|| Some("prompt-1".into()));
            assert_eq!(window.take_stops(), Vec::from_iter(named));
            window.touch_at(cx, panel, &[(2, Stop, pressed)]);
            assert_eq!(window.take_stops(), []);
            window.top = 0.0;
            window.draw(cx, panel);
        }
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn only_a_disabled_estop_ignores_a_press() {
        use TouchState::*;
        let (mut cx, mut panel, mut window) = offline();
        let (cx, panel) = (&mut cx, &mut panel);
        let other = panel.root.button(cx, ids!(load)).area();
        assert!(!other.is_empty());
        for (case, taken, locked, enabled) in [
            ("free", Area::Empty, false, true),
            ("taken by another widget", other, false, true),
            ("under an open menu", Area::Empty, true, true),
            ("taken under an open menu", other, true, true),
            // No gateway and no telemetry: there is nothing to send a stop with.
            ("disabled", Area::Empty, false, false),
            ("free again", Area::Empty, false, true),
        ] {
            let estop = panel.root.button(cx, ids!(estop));
            estop.set_enabled(cx, enabled);
            if locked {
                cx.fingers.sweep_lock(other);
            }
            window.taken = taken;
            window.touch(cx, panel, &[(1, Start, true)]);
            window.taken = Area::Empty;
            cx.fingers.sweep_unlock(other);
            let stops = vec![None; usize::from(enabled)];
            assert_eq!(window.take_stops(), stops, "{case}");
            window.touch(cx, panel, &[(1, Stop, true)]);
            assert_eq!(window.take_stops(), [], "{case}");
            estop.set_enabled(cx, true);
        }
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
        live.panel.control.as_ref().unwrap().stop("stop-1".into());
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
            refused: false,
            stop_id: None,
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

    /// M-2 of the final review. The gate refused Stand / Reset, or did not confirm an E-Stop, while
    /// the robot had not confirmed the stop. The page says what to wait for, also when the line
    /// beside E-Stop already says that the robot has confirmed it.
    #[test]
    fn a_stop_the_robot_had_not_confirmed_says_what_to_wait_for() {
        let now = Instant::now();
        let english = "The robot had not confirmed the stop yet. Once the line beside E-Stop says \
                       that it has, click Stand / Reset";
        let chinese = "机器人当时还没有确认停止。等急停旁边那一行显示机器人已确认停止，\
                       再点站立 / 复位";
        // It quotes the line.
        let confirmed = Safety::StopConfirmed {
            nothing_held: false,
        };
        assert!(chinese.contains(&confirmed.text(Language::Chinese, Arm::Held)));
        for is_reset in [true, false] {
            let (mut cx, mut panel) = panel_fixture(now);
            panel.apply_robot_state(&mut cx, latched(Some("confirmed")), now);
            let (action, before) = if is_reset {
                (ControlAction::Reset, STILL_ESTOPPED)
            } else {
                (ControlAction::Estop, ESTOP_INCOMPLETE)
            };
            let update = ControlUpdate {
                action: Some(action),
                generation: 0,
                state: ArpState::Estopped,
                stopping: false,
                result: Err(ArpError::StopUnconfirmed.to_string()),
                connected: false,
                capabilities: None,
                pending_enable: None,
                handback: None,
                stop_unconfirmed: !is_reset,
                refused: is_reset,
                stop_id: None,
            };
            panel.apply_control_update(update, now);
            for (language, says) in [
                (Language::English, format!("{} {english}", before[0])),
                (Language::Chinese, format!("{}{chinese}", before[1])),
            ] {
                panel.language = language;
                panel.render(&mut cx, now);
                let status = text(&cx, &panel, ids!(control_status));
                assert_eq!(status, says, "{is_reset}");
                // Where a second click works. An E-Stop that ended unconfirmed raises its alarm.
                if is_reset {
                    let line = line(&mut cx, &panel);
                    let says = confirmed.text(language, Arm::Held);
                    assert_eq!(line, Some((says, Tone::Detail)));
                }
            }
            // Control lease status localizes in Chinese and stays English in English mode.
            panel.control_status = "fake_arm · Exclusive lease held".into();
            panel.language = Language::Chinese;
            panel.render(&mut cx, now);
            assert_eq!(
                text(&cx, &panel, ids!(control_status)),
                "fake_arm · 已获取独占控制权"
            );
            panel.language = Language::English;
            panel.render(&mut cx, now);
            assert_eq!(
                text(&cx, &panel, ids!(control_status)),
                "fake_arm · Exclusive lease held"
            );
        }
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

    // ---- P5 Task 19: what state the robot and the take are in ----

    /// A recorder's answer as it is on the wire.
    fn answer(payload: Value) -> RecorderAnswer {
        let mut status = serde_json::to_value(episode_status(RecorderState::Idle, "")).unwrap();
        let fields = payload.as_object().unwrap().clone();
        status.as_object_mut().unwrap().extend(fields);
        RecorderAnswer::parse(&serde_json::to_vec(&status).unwrap()).unwrap()
    }

    /// Studio waits for the answer to a Discard of the take under review.
    fn discarding(now: Instant) -> (Cx, OrchestrationPanel, String) {
        let (cx, mut panel, uuid) = panel_in(GuidedState::ReviewReady, now);
        let discard = panel.model.prepare(EpisodeAction::Discard, now).unwrap();
        panel.pending_episode = Some(discard);
        panel.command_sent_at = Some(now);
        (cx, panel, uuid)
    }

    fn text(cx: &Cx, panel: &OrchestrationPanel, path: &[LiveId]) -> String {
        panel.root.widget(cx, path).text()
    }

    #[test]
    fn a_recorder_error_never_reads_as_a_discarded_take() {
        for (language, says) in [
            (
                Language::English,
                "The recorder did not confirm the discard: unknown episode 'e'. The take may still \
                 exist. Click Discard & Retry to ask again, or Abandon Wait to close this review",
            ),
            (
                Language::Chinese,
                "录制器没有确认丢弃：unknown episode 'e'。这条录制可能还在。\
                 可以再点丢弃并重试，或点放弃等待结束这次审核",
            ),
        ] {
            let now = Instant::now();
            let (mut cx, mut panel, uuid) = discarding(now);
            panel.language = language;
            panel.apply_recorder_answer(
                answer(json!({"state":"IDLE", "episode_uuid": uuid,
                              "error": "unknown\n\tepisode \u{202e}'e'\u{7}"})),
                now,
            );
            panel.render(&mut cx, now);
            assert_eq!(text(&cx, &panel, ids!(message)), says);
            assert!(!visible(&cx, &panel, ids!(kept_take)));
            // Still under review: nothing says that the take is gone.
            assert!(panel.pending_episode.is_none());
            assert_eq!(panel.model.state(), GuidedState::ReviewReady);
            assert_eq!(
                text(&cx, &panel, ids!(step)),
                said(language, "Ready for review", "待审核")
            );
        }
    }

    #[test]
    fn a_review_the_recorder_does_not_hold_can_be_closed_in_studio() {
        let now = Instant::now();
        let (mut cx, mut panel, uuid) = discarding(now);
        let commands = panel_with_commands(&mut panel);
        let refused =
            || answer(json!({"state":"IDLE", "episode_uuid": uuid, "error": "unknown episode"}));
        panel.apply_recorder_answer(refused(), now);
        panel.render(&mut cx, now);
        // Asking again is possible, and gives the same answer.
        assert!(enabled(&cx, &panel, ids!(discard)));
        panel.send_episode(EpisodeAction::Discard, now).unwrap();
        assert_eq!(next_command(&commands).unwrap()["cmd"], "discard_episode");
        panel.sending = None;
        panel.apply_recorder_answer(refused(), now);
        panel.render(&mut cx, now);
        assert!(enabled(&cx, &panel, ids!(abandon)));
        panel.abandon_recorder_wait();
        panel.render(&mut cx, now);
        assert_eq!(panel.model.state(), GuidedState::Idle);
        assert_eq!(
            text(&cx, &panel, ids!(message)),
            "Review closed in Studio only. The recorder did not confirm the discard"
        );
        assert!(!enabled(&cx, &panel, ids!(abandon)));
        assert!(next_command(&commands).is_none(), "nothing is sent for it");
    }

    #[test]
    fn only_a_refusal_by_a_recorder_without_the_take_lets_its_review_be_closed() {
        let now = Instant::now();
        // The recorder still has the take: it stays under review.
        let (mut cx, mut panel, uuid) = discarding(now);
        panel.apply_recorder_answer(
            answer(json!({"state":"REVIEW_READY", "episode_uuid": uuid,
                          "error": "cannot discard episode 'e': busy"})),
            now,
        );
        panel.render(&mut cx, now);
        assert_eq!(
            text(&cx, &panel, ids!(message)),
            "Recorder rejected the request. cannot discard episode 'e': busy"
        );
        assert!(!enabled(&cx, &panel, ids!(abandon)));
        // A review nobody tried to discard.
        let (mut cx, mut panel, _) = panel_in(GuidedState::ReviewReady, now);
        panel.render(&mut cx, now);
        assert!(!enabled(&cx, &panel, ids!(abandon)));
    }

    /// Which answers to each command count as done although they carry an error: only those whose
    /// state says by itself that the recorder did it.
    #[test]
    fn an_error_confirms_only_what_the_recorders_state_proves() {
        let now = Instant::now();
        let confirmed = |action: EpisodeAction, from: GuidedState, state: RecorderState, step| {
            let (_cx, panel, uuid) = panel_in(from, now);
            let pending = panel.model.prepare(action, now).unwrap();
            let uuid = match &pending.command {
                RecorderCmd::StartEpisode { episode_uuid, .. } => episode_uuid.clone(),
                _ => uuid,
            };
            let mut status = episode_status(state, &uuid);
            status.current_step_index = step;
            let without = pending.confirmed_by(&status);
            status.error = Some("no".into());
            (without, pending.confirmed_by(&status))
        };
        use EpisodeAction::{Discard, Mark, Start, Stop, Upload};
        use GuidedState::{Idle, Recording, ReviewReady};
        use RecorderState as R;
        // IDLE with an error says that the recorder does not have the episode: no command was done.
        assert_eq!(confirmed(Discard, ReviewReady, R::Idle, 0), (true, false));
        for (action, from) in [
            (Start(false), Idle),
            (Mark, Recording),
            (Stop, Recording),
            (Upload, ReviewReady),
        ] {
            assert_eq!(confirmed(action, from, R::Idle, 0), (false, false));
        }
        // A second Start of the episode being recorded, or a Mark of the step it is in.
        assert_eq!(confirmed(Start(false), Idle, R::Recording, 0), (true, true));
        assert_eq!(confirmed(Mark, Recording, R::Recording, 1), (true, true));
        assert_eq!(confirmed(Mark, Recording, R::Recording, 0), (false, false));
        // The recording ended, if only with an error, which the page then shows.
        assert_eq!(confirmed(Stop, Recording, R::Error, 0), (true, true));
        assert_eq!(confirmed(Stop, Recording, R::Recording, 0), (false, false));
        assert_eq!(
            confirmed(Upload, ReviewReady, R::ReviewReady, 0),
            (false, false)
        );
        assert_eq!(confirmed(Upload, ReviewReady, R::Error, 0), (true, true));
    }

    const RECOVER: &str = "python -m dorobot.pipeline.discarded restore \
                           0b6f0c5e-3c1d-4c53-9f1c-0a5c7f0f6a11 --root /data/dorobot/recordings";

    #[test]
    fn a_discarded_take_that_is_kept_says_until_when_and_how_to_recover_it() {
        let until = local_time("2026-12-22T10:00:00+00:00").unwrap();
        for (language, end, says) in [
            (
                Language::English,
                json!("2026-12-22T10:00:00+00:00"),
                format!(
                    "Take discarded, but kept until {until}. \
                     An engineer can recover it on the recorder's computer:"
                ),
            ),
            (
                Language::English,
                Value::Null,
                "Take discarded, but kept. \
                 An engineer can recover it on the recorder's computer:"
                    .into(),
            ),
            (
                Language::Chinese,
                json!("2026-12-22T10:00:00+00:00"),
                format!("这条录制已丢弃，但会保留到 {until}。工程人员可以在录制电脑上恢复它："),
            ),
            (
                Language::Chinese,
                Value::Null,
                "这条录制已丢弃，但仍然保留着。工程人员可以在录制电脑上恢复它：".into(),
            ),
        ] {
            let now = Instant::now();
            let (mut cx, mut panel, uuid) = discarding(now);
            panel.language = language;
            panel.apply_recorder_answer(
                answer(json!({"state":"IDLE", "episode_uuid": uuid, "discard": {
                    "kept": true, "folder": "/data/dorobot/recordings/discarded/e",
                    "auto_delete_from": end, "recover": RECOVER,
                }})),
                now,
            );
            panel.render(&mut cx, now);
            assert_eq!(panel.model.state(), GuidedState::Idle);
            assert!(visible(&cx, &panel, ids!(kept_take)));
            assert_eq!(text(&cx, &panel, ids!(kept_take_text)), says);
            assert_eq!(text(&cx, &panel, ids!(kept_take_command)), RECOVER);
            // A repeat says nothing new, and leaves it there.
            panel.apply_recorder_answer(
                answer(json!({"state":"IDLE", "episode_uuid": uuid, "repeat": true})),
                now,
            );
            panel.render(&mut cx, now);
            assert!(visible(&cx, &panel, ids!(kept_take)));
        }
    }

    #[test]
    fn a_take_that_is_gone_or_replaced_by_another_shows_nothing_about_keeping() {
        let now = Instant::now();
        let kept = json!({"kept": true, "folder": "f", "auto_delete_from": null, "recover": "r"});
        // Where the recorder deletes at once, and before Task 20, as before.
        for discard in [
            Value::Null,
            json!({"kept": false, "folder": null, "auto_delete_from": null, "recover": null}),
            json!("kept"),
        ] {
            let (mut cx, mut panel, uuid) = discarding(now);
            panel.apply_recorder_answer(
                answer(json!({"state":"IDLE", "episode_uuid": uuid, "discard": discard})),
                now,
            );
            panel.render(&mut cx, now);
            assert_eq!(panel.model.state(), GuidedState::Idle);
            assert!(!visible(&cx, &panel, ids!(kept_take)));
            assert_eq!(text(&cx, &panel, ids!(message)), "");
        }
        // Another episode's answer, and a repeat, are not about the take that was discarded.
        let (mut cx, mut panel, uuid) = discarding(now);
        for (about, repeat) in [("another", false), (uuid.as_str(), true)] {
            panel.apply_recorder_answer(
                answer(
                    json!({"state":"IDLE", "episode_uuid": about, "discard": kept,
                              "repeat": repeat}),
                ),
                now,
            );
            panel.render(&mut cx, now);
            assert!(!visible(&cx, &panel, ids!(kept_take)));
        }
        // The next recording is another take.
        let (mut cx, mut panel, uuid) = discarding(now);
        panel.apply_recorder_answer(
            answer(json!({"state":"IDLE", "episode_uuid": uuid, "discard": kept})),
            now,
        );
        panel.render(&mut cx, now);
        assert!(visible(&cx, &panel, ids!(kept_take)));
        let start = panel
            .model
            .prepare(EpisodeAction::Start(false), now)
            .unwrap();
        let RecorderCmd::StartEpisode { episode_uuid, .. } = &start.command else {
            panic!()
        };
        let recording = episode_status(RecorderState::Recording, episode_uuid);
        panel.pending_episode = Some(start);
        panel.apply_recorder_status(recording, now);
        panel.render(&mut cx, now);
        assert!(!visible(&cx, &panel, ids!(kept_take)));
    }

    /// Whether a label's colour has this switched on.
    fn lit(cx: &mut Cx, panel: &OrchestrationPanel, label: &[LiveId], what: LiveId) -> bool {
        let label = panel.root.widget(cx, label);
        let label = label.borrow::<Label>().unwrap();
        let mut value = [f32::NAN];
        let draw = &label.draw_text.draw_vars;
        draw.get_instance(cx, what, &mut value);
        assert!(value[0] == 0.0 || value[0] == 1.0, "{value:?}");
        value[0] == 1.0
    }

    /// The safety line as shown: its text, and whose colour it has.
    fn line(cx: &mut Cx, panel: &OrchestrationPanel) -> Option<(String, Tone)> {
        let mut lit = |what| self::lit(cx, panel, ids!(safety_line), what);
        let tone = match (lit(live_id!(alarm)), lit(live_id!(plain))) {
            (true, false) => Tone::Alarm,
            (false, false) => Tone::Warning,
            (false, true) => Tone::Detail,
            (true, true) => panic!("two colours"),
        };
        visible(cx, panel, ids!(safety_line)).then(|| (text(cx, panel, ids!(safety_line)), tone))
    }

    /// The recovery hint as shown.
    fn hint(cx: &Cx, panel: &OrchestrationPanel) -> Option<String> {
        visible(cx, panel, ids!(recover_hint)).then(|| text(cx, panel, ids!(recover_hint_text)))
    }

    fn says(text: &str, alarm: bool) -> Option<(String, Tone)> {
        let tone = if alarm { Tone::Alarm } else { Tone::Warning };
        Some((text.into(), tone))
    }

    fn confirmed() -> Option<(String, Tone)> {
        Some(("Stop confirmed by the robot".into(), Tone::Detail))
    }

    /// The same of a driver that does not hold the arm and so freezes nothing.
    fn confirmed_free() -> Option<(String, Tone)> {
        let text = "Stop confirmed by the robot — it isn't holding the arms";
        Some((text.into(), Tone::Detail))
    }

    const SILENT: &str = "Robot driver not responding — use the robot's remote";
    const SILENT_FREE: &str = "Robot driver not responding — call the engineer";
    const SILENT_UNKNOWN: &str = "Robot driver not responding — if the arms are held up, \
                                  use the robot's remote; if not, call the engineer";
    const UNCONFIRMED: &str = "Stop NOT confirmed — use the robot's remote";
    const STOPPED_TELEOP: &str = "Teleop stopped — recalibrate if the headset reconnected, \
                                  then Stand / Reset and Enable Teleop again";

    /// The gate forwards under the Enable `m-1`, and the driver reported 100 ms before.
    fn teleop() -> RobotStateMsg {
        RobotStateMsg {
            arm_mode: named("arm_sdk"),
            robot: Some(RobotReport {
                status_age: StatusAge::Ms(100),
                ..healthy_report()
            }),
            phase: GatePhase::Follow,
            ..granted(GateState::Teleop, "m-1")
        }
    }

    fn report(state: &mut RobotStateMsg) -> &mut RobotReport {
        state.robot.as_mut().unwrap()
    }

    fn aged(mut state: RobotStateMsg, age: u64) -> RobotStateMsg {
        report(&mut state).status_age = StatusAge::Ms(age);
        state
    }

    /// The gate latched an E-stop and the driver reported ESTOPPED with this freeze.
    fn latched(freeze: Option<&str>) -> RobotStateMsg {
        let mut state = RobotStateMsg {
            gate_state: GateState::Estopped,
            robot_state: Some("ESTOPPED".into()),
            ..aged(leased_arm(freeze), 0)
        };
        report(&mut state).stop_confirmed = freeze != Some("unconfirmed");
        state
    }

    fn lost_teleop() -> RobotStateMsg {
        aged(leased_arm(None), 0)
    }

    fn in_fault(fault: &str, prompt: Option<&str>) -> RobotStateMsg {
        let mut state = aged(faulted(prompt), 0);
        state.arm_mode = named("arm_sdk");
        report(&mut state).fault = named(fault);
        report(&mut state).freeze = named("unconfirmed");
        state
    }

    /// A panel with teleop enabled on an RNC/1 robot, every control idle.
    fn following(now: Instant) -> (Cx, OrchestrationPanel) {
        let (mut cx, mut panel) = handback_ready(now);
        panel.model.arp = ArpState::TeleopEnabled;
        panel.control_status = "unitree_g1_23dof_dex1 · Teleop enabled".into();
        panel.apply_robot_state(&mut cx, teleop(), now);
        panel.render(&mut cx, now);
        assert_eq!(line(&mut cx, &panel), None);
        (cx, panel)
    }

    #[test]
    fn each_state_shows_in_both_languages_in_its_colour_and_goes_again() {
        let now = Instant::now();
        let (mut cx, mut panel) = following(now);
        let mut unconfirmed = latched(Some("unconfirmed"));
        // Without Studio following the latch: that is another test's.
        unconfirmed.gate_state = GateState::Leased;
        let left = "fsm_left_allowlist:801";
        for (state, english, chinese, alarm) in [
            (
                aged(teleop(), 1001),
                SILENT,
                "机器人驱动没有响应——请用机器人遥控器",
                true,
            ),
            (
                unconfirmed,
                UNCONFIRMED,
                "停止未确认——请用机器人遥控器",
                true,
            ),
            (
                in_fault("write_failed", None),
                "Robot fault: write_failed",
                "机器人故障：write_failed",
                false,
            ),
            (
                in_fault(left, None),
                "Robot left the allowed motion mode — the software no longer commands the arms; \
                 they may still move. Keep clear, call the engineer",
                "机器人离开了允许的运动模式——软件不再向手臂发命令，但手臂可能还会动。\
                 请远离手臂，并叫工程人员",
                false,
            ),
            // Whatever prompt comes: no hint (ruling F-a).
            (
                in_fault(left, Some("prompt-1")),
                "Robot left the allowed motion mode — the software no longer commands the arms; \
                 they may still move. Keep clear, call the engineer",
                "机器人离开了允许的运动模式——软件不再向手臂发命令，但手臂可能还会动。\
                 请远离手臂，并叫工程人员",
                false,
            ),
            (
                lost_teleop(),
                STOPPED_TELEOP,
                "遥操作已停止——头显重连过就先重新标定，再点站立 / 复位和启用遥操",
                false,
            ),
        ] {
            panel.apply_robot_state(&mut cx, state, now);
            for (language, says) in [(Language::English, english), (Language::Chinese, chinese)] {
                panel.language = language;
                panel.render(&mut cx, now);
                assert_eq!(line(&mut cx, &panel), self::says(says, alarm));
                assert_eq!(hint(&cx, &panel), None);
            }
            panel.apply_robot_state(&mut cx, teleop(), now);
            panel.render(&mut cx, now);
            assert_eq!(line(&mut cx, &panel), None, "after {english}");
        }
        // An open prompt is the hint's, which stands where the line would.
        for (fault, english, chinese) in [(
            "telemetry_lost",
            "Feedback recovered — click E-Stop (press and let go) to re-confirm, \
             then Stand / Reset",
            "反馈已恢复——请点击急停（按下再松开）重新确认，然后点站立 / 复位",
        )] {
            panel.apply_robot_state(&mut cx, in_fault(fault, Some("prompt-1")), now);
            for (language, says) in [(Language::English, english), (Language::Chinese, chinese)] {
                panel.language = language;
                panel.render(&mut cx, now);
                assert_eq!(hint(&cx, &panel).as_deref(), Some(says));
                assert_eq!(line(&mut cx, &panel), None);
            }
            panel.apply_robot_state(&mut cx, teleop(), now);
            panel.render(&mut cx, now);
            assert_eq!(hint(&cx, &panel), None);
        }
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn the_texts_have_the_colours_of_the_hosts_theme() {
        use dorobot_studio_core::ui::frame::set_light_mode;
        let _lock = THEME_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _guard = LightModeGuard::new();
        let now = Instant::now();
        let (mut cx, mut panel) = following(now);
        panel.model.arp = ArpState::Estopped;
        let recoverable = in_fault("telemetry_lost", Some("prompt-1"));
        let alarm = latched(Some("unconfirmed"));
        let detail = latched(Some("confirmed"));
        for light in [1.0, 0.0] {
            set_light_mode(light);
            for (state, is_alarm, is_detail) in [
                (alarm.clone(), true, false),
                (detail.clone(), false, true),
                (recoverable.clone(), false, false),
            ] {
                panel.apply_robot_state(&mut cx, state, now);
                panel.render(&mut cx, now);
                for label in [ids!(safety_line), ids!(recover_hint_text)] as [&[LiveId]; 2] {
                    assert_eq!(lit(&mut cx, &panel, label, live_id!(light)), light == 1.0);
                }
                assert_eq!(
                    lit(&mut cx, &panel, ids!(safety_line), live_id!(alarm)),
                    is_alarm
                );
                assert_eq!(
                    lit(&mut cx, &panel, ids!(safety_line), live_id!(plain)),
                    is_detail
                );
            }
            // A detail has the text colour of the labels that set none.
            let mut colour = |label: &[LiveId]| {
                let label = panel.root.widget(&cx, label);
                let label = label.borrow::<Label>().unwrap();
                let mut colour = [f32::NAN; 4];
                let draw = &label.draw_text.draw_vars;
                draw.get_instance(&mut cx, live_id!(color), &mut colour);
                assert!(colour.iter().all(|part| part.is_finite()));
                colour
            };
            assert_eq!(colour(ids!(safety_line)), colour(ids!(control_status)));
        }
        panel.control.take().unwrap().shutdown();
    }

    #[test]
    fn the_line_comes_up_as_time_passes_without_a_message() {
        let now = Instant::now();
        let (mut cx, mut panel) = following(now);
        let at = |cx: &mut Cx, panel: &mut OrchestrationPanel, ms: u64| {
            panel.render(cx, now + Duration::from_millis(ms));
            line(cx, panel)
        };
        // The driver's 100 ms and the message's own age.
        assert_eq!(at(&mut cx, &mut panel, 900), None);
        assert_eq!(at(&mut cx, &mut panel, 901), says(SILENT, true));
        panel.apply_robot_state(&mut cx, teleop(), now + Duration::from_millis(950));
        assert_eq!(at(&mut cx, &mut panel, 1000), None);
        // It leaves out how old the driver's status is: what it said last gets older.
        let mut ageless = teleop();
        report(&mut ageless).status_age = StatusAge::Unknown;
        let later = now + Duration::from_millis(1400);
        panel.apply_robot_state(&mut cx, ageless.clone(), later);
        assert_eq!(at(&mut cx, &mut panel, 1850), None);
        assert_eq!(at(&mut cx, &mut panel, 1851), says(SILENT, true));
        panel.control.take().unwrap().shutdown();
        // A gate that never says it, nor when it made its messages.
        let (mut cx, mut panel) = handback_ready(now);
        report(&mut ageless).sent = None;
        panel.apply_robot_state(&mut cx, ageless, now);
        assert_eq!(at(&mut cx, &mut panel, 2000), None);
        assert_eq!(at(&mut cx, &mut panel, 2001), says(SILENT, true));
        panel.control.take().unwrap().shutdown();
    }

    /// After a stop that was confirmed, too, and while its prompt is still open: nothing that
    /// would ask for a click on a robot that may not hear it.
    #[test]
    fn a_silent_driver_shows_over_everything_else() {
        let now = Instant::now();
        let (mut cx, mut panel) = following(now);
        panel.model.arp = ArpState::Estopped;
        panel.model.latch_stop();
        panel.apply_robot_state(&mut cx, latched(Some("confirmed")), now);
        panel.render(&mut cx, now);
        assert_eq!(line(&mut cx, &panel), confirmed());
        let later = now + Duration::from_millis(1001);
        panel.render(&mut cx, later);
        assert_eq!(line(&mut cx, &panel), says(SILENT, true));

        let mut window = Window::new(&mut cx);
        let recoverable = in_fault("telemetry_lost", Some("prompt-1"));
        panel.apply_robot_state(&mut cx, recoverable.clone(), now);
        panel.render(&mut cx, now);
        window.draw(&mut cx, &panel);
        assert!(hint(&cx, &panel).is_some());
        panel.render(&mut cx, later);
        assert_eq!(hint(&cx, &panel), None);
        assert_eq!(line(&mut cx, &panel), says(SILENT, true));
        // The hint was gone, so it must be drawn again before a click confirms its prompt.
        window.only_estop = true;
        panel.apply_robot_state(&mut cx, recoverable, later);
        panel.render(&mut cx, later);
        window.mouse_down(&mut cx, &mut panel);
        window.mouse_up(&mut cx, &mut panel, false);
        assert_eq!(window.take_stops(), plain());
        panel.control.take().unwrap().shutdown();
    }

    /// The page reads its messages only while it is shown: one that waited is as old as it is.
    #[test]
    fn a_message_that_waited_for_the_page_is_not_fresh() {
        use zenoh::Wait;
        let mut live = live(HashMap::new());
        let send = |live: &Live| {
            let message = json!({
                "stream": "robot.state", "schema": "robot.state.v1",
                "payload": {
                    "gate_state": "LEASED", "phase": "NONE", "robot_state": "HOLDING",
                    "arm_mode": "arm_sdk", "robot": {"status_age_ms": 50, "freeze": null},
                },
            });
            let topic = "robot/g1-lab-01/state";
            live.session.put(topic, message.to_string()).wait().unwrap();
        };
        let poll = |live: &mut Live| {
            let now = Instant::now();
            live.panel.poll_io(&mut live.cx, now);
            live.panel.render(&mut live.cx, now);
            line(&mut live.cx, &live.panel)
        };
        send(&live);
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(poll(&mut live), says(SILENT, true));
        send(&live);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(poll(&mut live), None);
    }

    #[test]
    fn a_gate_that_sends_nothing_after_connect_reads_as_a_silent_driver() {
        let now = Instant::now();
        let connected = |caps| ControlUpdate {
            action: Some(ControlAction::Connect),
            generation: 0,
            state: ArpState::Connected,
            stopping: false,
            result: Ok(()),
            connected: true,
            capabilities: Some(caps),
            pending_enable: None,
            handback: None,
            stop_unconfirmed: false,
            refused: false,
            stop_id: None,
        };
        for (caps, says) in [
            // Nothing says who carries the arm.
            (handback_caps(), says(SILENT_UNKNOWN, true)),
            (generic_caps(), None),
        ] {
            let (mut cx, mut panel) = panel_fixture(now);
            panel.apply_control_update(connected(caps), now);
            panel.render(&mut cx, now + Duration::from_millis(2000));
            assert_eq!(line(&mut cx, &panel), None);
            panel.render(&mut cx, now + Duration::from_millis(2001));
            assert_eq!(line(&mut cx, &panel), says);
            // An E-Stop fails, and the link goes: the advert was all that Studio ever got.
            panel.memory().stop_ended(false, now);
            panel.watch(panel.watched_robot.clone(), now);
            panel.model.arp = ArpState::Disconnected;
            panel.render(&mut cx, now);
            assert_eq!(line(&mut cx, &panel), says);
        }
    }

    // Rule 6.
    #[test]
    fn the_remote_is_named_only_while_the_arm_may_be_held() {
        let mut replies = pending_enable_replies();
        replies.insert(
            GENERIC_ENABLE,
            json!({"refused": "NOT_READY", "msg": "source_missing"}),
        );
        let silent = |live: &mut Live, arm_mode: Option<&str>, handed_back: Option<&str>| {
            let mut state = aged(lost_teleop(), 5000);
            state.arm_mode = arm_mode.into();
            if let Some(id) = handed_back {
                state.handback = Said::Value(HandbackReport {
                    id: id.into(),
                    status: "done".into(),
                    reason: None,
                });
            }
            live.show(state);
            line(&mut live.cx, &live.panel)
        };
        let enable = |live: &mut Live| {
            let mode = TeleopMode::Named("arm_sdk".into());
            let enable = ControlAction::Enable(mode);
            live.panel.control_request(enable).unwrap();
        };
        // Seen idle before its driver went silent.
        let idle = || {
            let mut state = lost_teleop();
            state.arm_mode = Said::Null;
            state
        };
        // A refused Enable leaves the arm with the robot, and its reason on screen (rule 9).
        let mut refused = live(replies);
        refused.show(idle());
        assert_eq!(silent(&mut refused, None, None), says(SILENT_FREE, true));
        enable(&mut refused);
        assert_eq!(silent(&mut refused, None, None), says(SILENT, true));
        settle(&mut refused.panel);
        assert_eq!(silent(&mut refused, None, None), says(SILENT_FREE, true));
        assert_eq!(
            text(&refused.cx, &refused.panel, ids!(control_status)),
            "The robot rejected the request (NOT_READY: source_missing). \
             Check gateway permissions and robot state"
        );
        drop(refused);
        // An accepted one holds it, until a hand-back is done.
        let mut accepted = live(pending_enable_replies());
        enable(&mut accepted);
        settle(&mut accepted.panel);
        assert_eq!(silent(&mut accepted, None, None), says(SILENT, true));
        let free = says(SILENT_FREE, true);
        assert_eq!(silent(&mut accepted, None, Some("hb-1")), free);
        // An E-Stop overtakes the Enable, whose answer is then never read: in doubt it holds the
        // arm, and a hand-back still ends that.
        enable(&mut accepted);
        accepted.panel.emergency_stop(&mut accepted.cx).unwrap();
        settle(&mut accepted.panel);
        assert_eq!(
            silent(&mut accepted, None, Some("hb-1")),
            says(SILENT, true)
        );
        assert_eq!(silent(&mut accepted, None, Some("hb-2")), free);
        // Another robot's arm is another matter, and this one's is not forgotten.
        assert_eq!(
            silent(&mut accepted, Some("arm_sdk"), Some("hb-2")),
            says(SILENT, true)
        );
        let connect = |live: &mut Live, robot: &str| {
            let field = live.panel.root.text_input(&live.cx, ids!(robot_id));
            field.set_text(&mut live.cx, robot);
            live.panel.connect_arp(&mut live.cx).unwrap();
            live.panel.model.arp = ArpState::Connected;
        };
        for (robot, says) in [
            ("g1-lab-02", says(SILENT_UNKNOWN, true)),
            ("g1-lab-01", says(SILENT, true)),
            ("g1-lab-02", says(SILENT_UNKNOWN, true)),
        ] {
            connect(&mut accepted, robot);
            assert_eq!(silent(&mut accepted, None, None), says, "{robot}");
        }
        accepted.show(idle());
        assert_eq!(silent(&mut accepted, None, None), free);
        connect(&mut accepted, "g1-lab-01");
        assert_eq!(silent(&mut accepted, None, None), says(SILENT, true));
    }

    /// Studio was restarted and finds a driver that is silent already, whatever its last word was.
    #[test]
    fn a_restarted_studio_does_not_claim_to_know_who_carries_the_arm() {
        let chinese = "机器人驱动没有响应——手臂还被托着就用机器人遥控器，否则请叫工程人员";
        let done = HandbackReport {
            id: "hb-1".into(),
            status: "done".into(),
            reason: None,
        };
        for (age, handback) in [
            (StatusAge::Never, Said::Null),
            (StatusAge::Ms(60_000), Said::Null),
            // From before the restart: the arm may have been taken again since.
            (StatusAge::Ms(60_000), Said::Value(done)),
        ] {
            let now = Instant::now();
            let (mut cx, mut panel) = panel_fixture(now);
            panel.model.arp = ArpState::Connected;
            let mut state = lost_teleop();
            state.arm_mode = Said::Null;
            state.handback = handback;
            report(&mut state).status_age = age;
            for (language, says) in [
                (Language::English, says(SILENT_UNKNOWN, true)),
                (Language::Chinese, says(chinese, true)),
            ] {
                panel.language = language;
                panel.apply_robot_state(&mut cx, state.clone(), now);
                panel.render(&mut cx, now);
                assert_eq!(line(&mut cx, &panel), says, "{age:?}");
            }
            // The driver comes up and says so itself.
            panel.language = Language::English;
            report(&mut state).status_age = StatusAge::Ms(0);
            panel.apply_robot_state(&mut cx, state.clone(), now);
            panel.render(&mut cx, now);
            assert_eq!(line(&mut cx, &panel), None);
            report(&mut state).status_age = age;
            panel.apply_robot_state(&mut cx, state, now);
            panel.render(&mut cx, now);
            assert_eq!(line(&mut cx, &panel), says(SILENT_FREE, true), "{age:?}");
        }
    }

    /// The usual emergency: the spotter damps the robot with the remote, then someone clicks
    /// E-Stop, which a robot in a fault does not confirm (row 2b).
    #[test]
    fn an_estop_after_the_remote_still_says_to_keep_clear() {
        let mut live = live(HashMap::new());
        live.gateway.answer_with(gate_never_confirms);
        let left = |prompt: Option<&str>| in_fault("fsm_left_allowlist:801", prompt);
        let mode = "Robot left the allowed motion mode — the software no longer commands the \
                    arms; they may still move. Keep clear, call the engineer";
        live.show(left(None));
        assert_eq!(line(&mut live.cx, &live.panel), says(mode, false));
        live.draw();
        assert_eq!(live.click(), plain());
        let english = "Stop NOT confirmed — the software no longer commands the arms; they may \
                       still move. Keep clear; if the robot moves, use its remote, and call the \
                       engineer";
        let chinese = "停止未确认——软件不再向手臂发命令，但手臂可能还会动。请远离手臂；\
                       机器人还在动就用遥控器，并叫工程人员";
        for prompt in [None, Some("prompt-1")] {
            let mut state = left(prompt);
            state.gate_state = GateState::Estopped;
            for (language, says) in [
                (Language::English, says(english, true)),
                (Language::Chinese, says(chinese, true)),
            ] {
                live.panel.language = language;
                live.show(state.clone());
                assert_eq!(line(&mut live.cx, &live.panel), says);
                assert_eq!(hint(&live.cx, &live.panel), None, "{prompt:?}");
            }
            live.panel.language = Language::English;
            live.show(aged(state, 1001));
            assert_eq!(line(&mut live.cx, &live.panel), says(SILENT, true));
        }
    }

    /// I-2 of the final review, ruling F-a. After the robot left the allowed mode a confirming
    /// click would make the driver write to the arms of a robot that somebody has just damped. An
    /// older driver may still open a prompt then: the page asks for no click, and a click names no
    /// prompt, also if the hint was drawn just before the message came.
    #[test]
    fn after_the_robot_left_the_allowed_mode_no_click_confirms_anything() {
        let left = || in_fault("fsm_left_allowlist:801", Some("prompt-1"));
        let mode = "Robot left the allowed motion mode — the software no longer commands the \
                    arms; they may still move. Keep clear, call the engineer";
        let mut live = live(HashMap::new());
        live.show(left());
        assert_eq!(hint(&live.cx, &live.panel), None);
        assert_eq!(line(&mut live.cx, &live.panel), says(mode, false));
        live.draw();
        assert_eq!(live.click(), plain());
        assert_eq!(live.stops_of(tap), plain());
        // The hint was drawn for another fault, and the message comes between two draw passes.
        let mut live = self::live(HashMap::new());
        live.show(in_fault("telemetry_lost", Some("prompt-1")));
        live.draw();
        let now = Instant::now();
        let message = live.gate_knows(left(), now);
        live.panel.apply_robot_state(&mut live.cx, message, now);
        assert_eq!(live.click(), plain());
        assert!(live
            .gateway
            .params("stop")
            .iter()
            .all(|stop| stop.get("recover_prompt").is_none()));
    }

    /// M-3 of the final review. A robot that does not answer the capability request at Connect is
    /// taken for a G1 behind the old gate, whose Release Control damps it. Once `robot.state`
    /// carries the driver's report, the page no longer says so.
    #[test]
    fn release_control_damps_nothing_where_the_driver_reports() {
        for has_report in [true, false] {
            let mut live = live(HashMap::new());
            live.panel.model.capabilities = None;
            live.panel.memories.clear();
            live.panel.render(&mut live.cx, Instant::now());
            assert!(visible(&live.cx, &live.panel, ids!(release_warning)));
            let mut state = teleop();
            if !has_report {
                state.robot = None;
            }
            live.show(state);
            let shown = visible(&live.cx, &live.panel, ids!(release_warning));
            assert_eq!(shown, !has_report);
        }
    }

    // Rule 7.
    #[test]
    fn a_silent_driver_takes_enable_and_return_arm_away_but_never_the_stops() {
        const BUTTONS: [&[LiveId]; 5] = [
            ids!(enable),
            ids!(handback),
            ids!(estop),
            ids!(reset),
            ids!(release),
        ];
        let now = Instant::now();
        let (mut cx, mut panel) = handback_ready(now);
        panel.model.reset_until = Some(now);
        let buttons = |cx: &mut Cx, panel: &mut OrchestrationPanel, state| {
            panel.apply_robot_state(cx, state, now);
            panel.render(cx, now);
            BUTTONS.map(|button| enabled(cx, panel, button))
        };
        let held = || aged(leased_arm(Some("confirmed")), 0);
        assert_eq!(buttons(&mut cx, &mut panel, held()), [true; 5]);
        panel.return_arm(now).unwrap();
        assert_eq!(
            buttons(&mut cx, &mut panel, aged(held(), 1001)),
            [false, false, true, true, true]
        );
        assert_eq!(line(&mut cx, &panel), says(SILENT, true));
        // The half-confirmed Return arm is gone with it, and neither goes out from a late click.
        assert!(panel.handback_confirm_until.is_none());
        assert!(panel.return_arm(now).is_err());
        let refusal = panel.enable(TeleopMode::ArmSdk, now).unwrap_err();
        assert_eq!(
            refusal,
            "The robot driver does not respond. Wait for it before enabling teleop"
        );
        assert_eq!(buttons(&mut cx, &mut panel, held()), [true; 5]);
        // The other states leave the buttons as they are without this line.
        let fault = in_fault("write_failed", None);
        assert_eq!(
            buttons(&mut cx, &mut panel, fault),
            [true, false, true, true, true]
        );
        panel.model.arp = ArpState::Estopped;
        panel.model.latch_stop();
        let stopped = latched(Some("confirmed"));
        for state in [stopped.clone(), aged(stopped, 1001)] {
            assert_eq!(
                buttons(&mut cx, &mut panel, state),
                [false, false, true, true, true]
            );
        }
        panel.control.take().unwrap().shutdown();
    }

    // Row 5 and rule 8, through the gate's own messages.
    #[test]
    fn teleop_that_stopped_names_the_gates_reason_and_is_not_called_enabled() {
        use zenoh::Wait;
        let mut live = live(pending_enable_replies());
        let since = enable_pending(&mut live);
        let status = |live: &Live| text(&live.cx, &live.panel, ids!(control_status));
        // Pending: the gate does not forward yet, and nothing has stopped.
        let mut pending = lost_teleop();
        pending.mode.pending = named("m-1");
        live.show(pending);
        assert_eq!(line(&mut live.cx, &live.panel), None);
        live.show(teleop());
        live.panel.settle_pending_enable(since);
        settle(&mut live.panel);
        live.show(teleop());
        assert_eq!(
            status(&live),
            "unitree_g1_23dof_dex1 · Teleop enabled · Following"
        );
        assert_eq!(line(&mut live.cx, &live.panel), None);

        live.show(lost_teleop());
        assert_eq!(line(&mut live.cx, &live.panel), says(STOPPED_TELEOP, false));
        assert_eq!(status(&live), "unitree_g1_23dof_dex1 · Teleop stopped");
        // The reason of another Enable is not this one's.
        for (mode_id, reason, says) in [
            ("m-0", "boot_changed", STOPPED_TELEOP.to_owned()),
            (
                "m-1",
                "stream_lost",
                STOPPED_TELEOP.replace("stopped —", "stopped (stream_lost) —"),
            ),
        ] {
            let event = json!({
                "stream": "robot.safety_event",
                "payload": {"event": "mode_lost",
                            "details": {"reason": reason, "mode_id": mode_id}},
            });
            let topic = robot_safety_event_topic("g1-lab-01");
            live.session.put(topic, event.to_string()).wait().unwrap();
            std::thread::sleep(Duration::from_millis(100));
            live.panel.poll_io(&mut live.cx, Instant::now());
            live.show(lost_teleop());
            assert_eq!(line(&mut live.cx, &live.panel), self::says(&says, false));
        }
        // A silent driver stops teleop too: the more urgent one shows, the lease line stays right.
        live.show(aged(lost_teleop(), 1001));
        assert_eq!(line(&mut live.cx, &live.panel), says(SILENT, true));
        assert_eq!(status(&live), "unitree_g1_23dof_dex1 · Teleop stopped");
        // The two buttons that it names, one after the other, are the way out.
        let buttons = |live: &Live| {
            [ids!(reset) as &[LiveId], ids!(enable)]
                .map(|button| enabled(&live.cx, &live.panel, button))
        };
        live.show(lost_teleop());
        assert_eq!(buttons(&live), [true, false]);
        live.panel.control_request(ControlAction::Reset).unwrap();
        settle(&mut live.panel);
        live.show(lost_teleop());
        assert_eq!(line(&mut live.cx, &live.panel), None);
        assert_eq!(
            status(&live),
            "unitree_g1_23dof_dex1 · Exclusive lease held"
        );
        // After the reset countdown.
        live.panel.model.reset_until = Some(Instant::now());
        live.show(lost_teleop());
        assert_eq!(buttons(&live), [true, true]);
    }

    /// The gate leaves TELEOP before it answers: no teleop was lost, and nothing needs doing.
    #[test]
    fn studios_own_reset_or_release_never_reads_as_a_lost_teleop() {
        for button in [ids!(reset) as &[LiveId], ids!(release)] {
            let mut live = live(HashMap::new());
            live.panel.model.arp = ArpState::TeleopEnabled;
            live.show(teleop());
            live.clicks(button);
            live.show(lost_teleop());
            assert_eq!(line(&mut live.cx, &live.panel), None, "{button:?}");
            // A more urgent state shows as ever.
            live.show(in_fault("write_failed", None));
            let fault = says("Robot fault: write_failed", false);
            assert_eq!(line(&mut live.cx, &live.panel), fault, "{button:?}");
            settle(&mut live.panel);
            live.show(lost_teleop());
            assert_eq!(line(&mut live.cx, &live.panel), None, "{button:?}");
            // It failed, or it is another request that waits: then teleop was lost.
            live.panel.model.arp = ArpState::TeleopEnabled;
            live.show(lost_teleop());
            assert_eq!(line(&mut live.cx, &live.panel), says(STOPPED_TELEOP, false));
            let request = live.panel.control_request(ControlAction::Handback);
            request.unwrap();
            live.show(lost_teleop());
            assert_eq!(line(&mut live.cx, &live.panel), says(STOPPED_TELEOP, false));
            settle(&mut live.panel);
        }
    }

    /// The gateway never gets a confirmation from the robot.
    fn gate_never_confirms(op: &str, _: &Value) -> (Duration, Option<&'static str>) {
        let refusal = (op == "stop").then_some("STOP_UNCONFIRMED: robot did not report ESTOPPED");
        (Duration::ZERO, refusal)
    }

    // Row 2, its second half.
    #[test]
    fn an_unconfirmed_estop_shows_until_the_robot_confirms_one() {
        let ways: [(&str, fn(&mut Live)); 3] = [
            ("the robot reports it", |live| {
                live.show(latched(Some("confirmed")));
            }),
            ("another E-Stop is confirmed", |live| {
                live.gateway.answer_with(|_, _| (Duration::ZERO, None));
                live.draw();
                assert_eq!(live.click(), plain());
            }),
            ("Stand / Reset gets through", |live| {
                live.gateway.answer_with(|_, _| (Duration::ZERO, None));
                live.panel.control_request(ControlAction::Reset).unwrap();
                settle(&mut live.panel);
            }),
        ];
        for (way, confirm) in ways {
            let mut live = live(HashMap::new());
            live.gateway.answer_with(gate_never_confirms);
            live.show(teleop());
            live.draw();
            assert_eq!(live.click(), plain());
            for before in [teleop(), lost_teleop(), latched(Some("unconfirmed"))] {
                live.show(before);
                assert_eq!(
                    line(&mut live.cx, &live.panel),
                    says(UNCONFIRMED, true),
                    "{way}"
                );
            }
            confirm(&mut live);
            // Only the driver's own word is left of it, and that says confirmed or nothing.
            live.show(latched(Some("confirmed")));
            assert_eq!(line(&mut live.cx, &live.panel), confirmed(), "{way}");
        }
    }

    /// Nobody reads the answer to an E-Stop once its link is gone, and no `robot.state` comes.
    #[test]
    fn an_estop_whose_link_goes_first_is_unconfirmed() {
        let ways: [fn(&mut Live); 2] = [
            |live| {
                live.clicks(ids!(unlink));
                assert!(live.panel.recorder.is_none());
            },
            // The worker died.
            |live| {
                let (_, updates) = std::sync::mpsc::channel();
                live.panel.control.as_mut().unwrap().updates = updates;
                live.panel.poll_arp(Instant::now());
            },
        ];
        for (index, go) in ways.into_iter().enumerate() {
            let mut live = live(HashMap::new());
            live.gateway.answer_with(|op, _| {
                let wait = if op == "stop" { 500 } else { 0 };
                (Duration::from_millis(wait), None)
            });
            live.show(teleop());
            live.draw();
            live.press();
            live.release();
            live.show(teleop());
            assert_eq!(line(&mut live.cx, &live.panel), None, "still waiting");
            go(&mut live);
            // The last message is still fresh, then it is not any more.
            let now = Instant::now();
            live.panel.render(&mut live.cx, now);
            let says = says(UNCONFIRMED, true);
            assert_eq!(line(&mut live.cx, &live.panel), says, "{index}");
            live.panel
                .render(&mut live.cx, now + Duration::from_millis(2001));
            let later = line(&mut live.cx, &live.panel);
            assert_eq!(later, self::says(SILENT, true), "{index}");
        }
    }

    // ---- the gate is dead: whatever is clicked, no message comes any more ----

    impl Live {
        /// The gate and the robot behind it are gone; its last message arrived a while ago.
        fn gate_dies(&mut self, last: RobotStateMsg) {
            let before = Instant::now() - Duration::from_millis(2100);
            self.panel.apply_robot_state(&mut self.cx, last, before);
            let nobody = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap();
            self.gateway = FakeGateway::start(nobody);
            self.robot = FakeRobot::start(&self.session, "nobody", json!({}));
        }

        /// Teleop was released and `Return arm` not clicked; then the gate dies.
        fn gate_dies_with_the_arm_held(&mut self) {
            self.panel.control_request(ControlAction::Release).unwrap();
            settle(&mut self.panel);
            self.gate_dies(lost_teleop());
            self.reads_silent("the gate died");
        }

        /// Click a button of the page that is there to be clicked.
        fn clicks(&mut self, button: &[LiveId]) {
            assert!(enabled(&self.cx, &self.panel, button), "{button:?}");
            let button = self.panel.root.button(&self.cx, button).widget_uid();
            let clicked = self.cx.capture_actions(|cx| {
                cx.widget_action(button, ButtonAction::Clicked(KeyModifiers::default()));
            });
            let now = Instant::now();
            self.panel
                .action(&mut self.cx, &clicked, now)
                .unwrap()
                .unwrap();
            self.panel.render(&mut self.cx, now);
        }

        /// The line as the page shows it now, in both languages.
        fn reads_silent(&mut self, when: &str) {
            for (language, text) in [
                (Language::Chinese, "机器人驱动没有响应——请用机器人遥控器"),
                (Language::English, SILENT),
            ] {
                self.panel.language = language;
                self.panel.render(&mut self.cx, Instant::now());
                let line = line(&mut self.cx, &self.panel);
                assert_eq!(line, says(text, true), "{when}");
            }
        }

        /// The same on every timer tick until `done`.
        fn reads_silent_until(&mut self, when: &str, done: fn(&Self) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                self.reads_silent(when);
                if done(self) {
                    break;
                }
                assert!(Instant::now() < deadline, "{when}: never done");
                std::thread::sleep(Duration::from_millis(20));
                self.panel.poll_io(&mut self.cx, Instant::now());
            }
        }

        /// E-Stop, until it ended without a confirmation.
        fn estop_fails(&mut self) {
            self.draw();
            self.press();
            self.reads_silent("E-Stop pressed");
            self.release();
            self.reads_silent_until("E-Stop clicked", |live| {
                !live.panel.control_busy && live.panel.telemetry_stop.is_none()
            });
            assert!(self.panel.memory().stop_unconfirmed());
        }

        fn connects_to(&mut self, robot: &str) {
            let field = self.panel.root.text_input(&self.cx, ids!(robot_id));
            field.set_text(&mut self.cx, robot);
            self.clicks(ids!(arp_connect));
        }
    }

    fn can_connect(live: &Live) -> bool {
        enabled(&live.cx, &live.panel, ids!(arp_connect))
    }

    /// "Claim Control or Connect again to reconnect", says the robot control block.
    #[test]
    fn connecting_again_to_a_dead_gate_keeps_the_alarm() {
        let mut live = live(HashMap::new());
        live.gate_dies_with_the_arm_held();
        live.reads_silent_until("the link went", can_connect);
        live.clicks(ids!(arp_connect));
        live.reads_silent_until("Connect clicked", can_connect);
        live.estop_fails();
        // It takes a message to end it.
        live.show(teleop());
        assert_ne!(line(&mut live.cx, &live.panel), says(SILENT, true));
    }

    #[test]
    fn disconnecting_from_a_dead_gate_keeps_the_alarm() {
        let mut live = live(HashMap::new());
        live.gate_dies(teleop());
        live.estop_fails();
        live.clicks(ids!(unlink));
        live.reads_silent("Disconnect clicked");
        assert!(live.panel.control.is_none());
        let link = RecorderLink::from_session(live.session.clone(), "g1-lab-01".into());
        live.panel.recorder = Some(link.unwrap());
        live.reads_silent("telemetry connected again");
        // Over Zenoh only.
        live.estop_fails();
        live.clicks(ids!(arp_connect));
        live.reads_silent_until("Connect clicked", can_connect);
    }

    /// The gate dies just as the tester disconnects: the alarm comes up without a link too.
    #[test]
    fn the_alarm_comes_up_after_disconnect() {
        unstalled(|| {
            let mut live = live(HashMap::new());
            let shown = Instant::now();
            live.show(teleop());
            live.draw();
            live.press();
            live.release();
            settle(&mut live.panel);
            live.clicks(ids!(unlink));
            let says = line(&mut live.cx, &live.panel);
            if shown.elapsed() > STALL {
                return false;
            }
            assert_eq!(says, None);
            // The host goes on ticking until then.
            assert!(live.panel.wants_periodic_sync());
            std::thread::sleep(Duration::from_millis(2100));
            assert!(live.panel.wants_periodic_sync());
            live.reads_silent("without a message");
            std::thread::sleep(Duration::from_millis(2000));
            assert!(!live.panel.wants_periodic_sync());
            live.reads_silent("still");
            true
        });
    }

    /// Everything else that drops the last message or the capabilities, or might.
    #[test]
    fn nothing_that_is_clicked_ends_the_alarm_of_a_dead_gate() {
        type Act = fn(&mut Live);
        let acts: [(&str, Act); 9] = [
            ("another robot and back", |live| {
                live.reads_silent_until("the link went", can_connect);
                live.connects_to("g1-lab-02");
                // Studio knows nothing of that one.
                assert_eq!(line(&mut live.cx, &live.panel), None);
                wait_for("the other robot", || {
                    live.panel.poll_io(&mut live.cx, Instant::now());
                    live.panel.render(&mut live.cx, Instant::now());
                    assert_eq!(line(&mut live.cx, &live.panel), None);
                    can_connect(live)
                });
                live.connects_to("g1-lab-01");
            }),
            ("other gateway settings", |live| {
                live.reads_silent_until("the link went", can_connect);
                for (field, value) in [
                    (ids!(gateway_url) as &[LiveId], "no address"),
                    (ids!(gateway_token), ""),
                ] {
                    let field = live.panel.root.text_input(&live.cx, field);
                    field.set_text(&mut live.cx, value);
                    live.reads_silent(value);
                }
                assert!(live.panel.connect_arp(&mut live.cx).is_err());
            }),
            ("the worker died, then Connect", |live| {
                let (_, updates) = std::sync::mpsc::channel();
                live.panel.control.as_mut().unwrap().updates = updates;
                live.panel.poll_arp(Instant::now());
                live.reads_silent("the worker died");
                live.clicks(ids!(arp_connect));
            }),
            ("Connect, then Claim Control", |live| {
                live.reads_silent_until("the link went", can_connect);
                live.clicks(ids!(arp_connect));
                live.reads_silent_until("Connect clicked", can_connect);
                live.clicks(ids!(lease));
            }),
            ("a gateway without the robot behind it", |live| {
                live.reads_silent_until("the link went", can_connect);
                live.clicks(ids!(arp_connect));
                live.reads_silent_until("Connect clicked", can_connect);
                for caps in [None, Some(generic_caps())] {
                    let update = ControlUpdate {
                        action: Some(ControlAction::Connect),
                        generation: live.panel.control.as_ref().unwrap().generation(),
                        state: ArpState::Connected,
                        stopping: false,
                        result: Ok(()),
                        connected: true,
                        capabilities: caps,
                        pending_enable: None,
                        handback: None,
                        stop_unconfirmed: false,
                        refused: false,
                        stop_id: None,
                    };
                    live.panel.apply_control_update(update, Instant::now());
                    live.reads_silent("no hand-back in its advert");
                }
            }),
            ("Release Control", |live| {
                live.panel.control_request(ControlAction::Release).unwrap();
            }),
            ("Stand / Reset", |live| {
                live.panel.control_request(ControlAction::Reset).unwrap();
            }),
            ("the device ID", |live| {
                live.panel.change_device_id(&mut live.cx);
            }),
            // The page polls and draws only while it is shown.
            ("the page was hidden", |_| {
                std::thread::sleep(Duration::from_millis(500));
            }),
        ];
        std::thread::scope(|scope| {
            for (act, go) in acts {
                scope.spawn(move || {
                    let mut live = live(HashMap::new());
                    live.gate_dies_with_the_arm_held();
                    go(&mut live);
                    live.reads_silent_until(act, |live| !live.panel.control_busy);
                    live.estop_fails();
                });
            }
        });
    }

    /// The lease goes with the gate: its worker stops the robot, and nobody confirms it.
    #[test]
    fn a_lease_lost_to_a_dead_gate_keeps_the_alarm() {
        let mut live = live(HashMap::new());
        live.gate_dies(teleop());
        live.reads_silent_until("the lease was lost", |live| {
            live.panel.model.arp == ArpState::Estopped && !live.panel.control_busy
        });
        live.clicks(ids!(unlink));
        live.reads_silent("Disconnect clicked");
    }

    /// A healthy robot is not called silent because Studio connects to it again.
    #[test]
    fn connecting_again_to_a_healthy_robot_raises_nothing() {
        let mut live = live(HashMap::new());
        live.panel.control_request(ControlAction::Release).unwrap();
        settle(&mut live.panel);
        live.show(lost_teleop());
        live.clicks(ids!(unlink));
        let link = RecorderLink::from_session(live.session.clone(), "g1-lab-01".into());
        live.panel.recorder = Some(link.unwrap());
        live.panel.render(&mut live.cx, Instant::now());
        live.clicks(ids!(arp_connect));
        assert_eq!(line(&mut live.cx, &live.panel), None);
        settle(&mut live.panel);
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), None);
        live.show(lost_teleop());
        assert_eq!(line(&mut live.cx, &live.panel), None);
    }

    /// A hand-back that Studio did not see, because another robot was connected.
    #[test]
    fn an_old_handback_proves_nothing_after_a_change_of_robot() {
        let mut live = live(HashMap::new());
        live.show(teleop());
        for robot in ["g1-lab-02", "g1-lab-01"] {
            live.panel.model.arp = ArpState::Disconnected;
            live.panel.control_busy = false;
            live.panel.render(&mut live.cx, Instant::now());
            live.connects_to(robot);
        }
        let mut state = aged(lost_teleop(), 60_000);
        state.arm_mode = Said::Null;
        state.handback = Said::Value(HandbackReport {
            id: "hb-9".into(),
            status: "done".into(),
            reason: None,
        });
        live.show(state);
        live.reads_silent("an old hand-back");
    }

    /// Two confirming clicks on end: neither's plain stop raises anything.
    #[test]
    fn a_second_click_at_once_raises_nothing_either() {
        let mut live = click_ready(gate_in_fault);
        for _ in 0..2 {
            live.press();
            live.show(latched_in_fault());
            assert_eq!(line(&mut live.cx, &live.panel), None);
            live.release();
            live.show(latched_in_fault());
            assert_eq!(line(&mut live.cx, &live.panel), None);
        }
        settle(&mut live.panel);
        live.show(latched(Some("confirmed")));
        assert_eq!(line(&mut live.cx, &live.panel), confirmed());
    }

    /// Without the driver's help only Stand / Reset ends the alarm, not the gateway's word on
    /// another stop.
    #[test]
    fn a_reset_ends_the_alarm_by_itself_and_the_answer_to_a_stop_does_not() {
        for by_reset in [false, true] {
            let mut live = live(HashMap::new());
            live.gateway.answer_with(gate_never_confirms);
            live.show(lost_teleop());
            live.draw();
            live.click();
            live.show(lost_teleop());
            assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
            live.gateway.answer_with(|_, _| (Duration::ZERO, None));
            if by_reset {
                live.panel.control_request(ControlAction::Reset).unwrap();
                settle(&mut live.panel);
            } else {
                live.draw();
                live.click();
            }
            live.show(lost_teleop());
            let alarm = says(UNCONFIRMED, true).filter(|_| !by_reset);
            assert_eq!(line(&mut live.cx, &live.panel), alarm, "{by_reset}");
            live.show(latched(Some("confirmed")));
            assert_eq!(line(&mut live.cx, &live.panel), confirmed(), "{by_reset}");
        }
    }

    /// Nothing answers a stop that goes out without a gateway: only `robot.state` can confirm it.
    #[test]
    fn a_stop_over_telemetry_is_unconfirmed_until_the_robot_reports_it() {
        let mut live = live(HashMap::new());
        live.show(teleop());
        live.draw();
        live.panel.control.take().unwrap().shutdown();
        live.press();
        live.release();
        live.show(teleop());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        wait_for("the stop", || !live.stops_received().is_empty());
        std::thread::sleep(Duration::from_millis(5));
        live.show(latched(Some("confirmed")));
        assert_eq!(line(&mut live.cx, &live.panel), confirmed());
    }

    // ---- T15-h: the plain stop of a confirming click raises nothing ----

    /// The gate latched the plain stop of a click; the fault and its prompt are still there.
    fn latched_in_fault() -> RobotStateMsg {
        RobotStateMsg {
            gate_state: GateState::Estopped,
            ..in_fault("telemetry_lost", Some("prompt-1"))
        }
    }

    fn click_ready(answer: crate::test_robot::Answer) -> Live {
        let mut live = live(HashMap::new());
        live.gateway.answer_with(answer);
        live.show(in_fault("telemetry_lost", Some("prompt-1")));
        live.draw();
        live
    }

    /// Wait for the plain stop's own answer while E-Stop is still held.
    fn plain_stop_ends(live: &mut Live) {
        settle(&mut live.panel);
        assert_eq!(
            live.panel.control_status,
            "Stop sent. The robot is in a fault and has not confirmed the E-stop yet"
        );
    }

    #[test]
    fn a_confirming_click_never_flashes_an_unconfirmed_stop() {
        fn quick(op: &str, params: &Value) -> (Duration, Option<&'static str>) {
            let (_, refusal) = gate_in_fault(op, params);
            (Duration::ZERO, refusal)
        }
        // Each look comes before the driver could be silent, or the run counts for nothing.
        for waits in [true, false] {
            unstalled(|| {
                // As `click_ready`, timed from the message that the press goes by.
                let mut live = live(HashMap::new());
                live.gateway
                    .answer_with(if waits { gate_in_fault } else { quick });
                let shown = Instant::now();
                live.show(in_fault("telemetry_lost", Some("prompt-1")));
                live.draw();
                // Slow: the plain stop still waits for its answer when E-Stop is let go.
                live.press();
                live.show(latched_in_fault());
                let pressed = line(&mut live.cx, &live.panel);
                if shown.elapsed() > STALL {
                    return false;
                }
                assert_eq!(pressed, None);
                if !waits {
                    plain_stop_ends(&mut live);
                    let Some(reads) = live.reads_in_time(latched_in_fault()) else {
                        return false;
                    };
                    assert_eq!(reads, None);
                }
                assert!(hint(&live.cx, &live.panel).is_some());
                live.release();
                let Some(reads) = live.reads_in_time(latched_in_fault()) else {
                    return false;
                };
                assert_eq!(reads, None);
                // The gate repeats its message until the robot confirms. Its answer to the stop
                // can be here before the next one.
                let mut stalled = false;
                wait_for("the naming stop's answer", || {
                    let shown = Instant::now();
                    live.show(latched_in_fault());
                    live.panel.poll_arp(Instant::now());
                    live.panel.render(&mut live.cx, Instant::now());
                    let reads = line(&mut live.cx, &live.panel);
                    stalled = shown.elapsed() > STALL;
                    assert!(stalled || reads.is_none(), "{reads:?}");
                    stalled || !live.panel.control_busy
                });
                if stalled {
                    return false;
                }
                let Some(reads) = live.reads_in_time(latched(Some("confirmed"))) else {
                    return false;
                };
                assert_eq!(reads, confirmed());
                // A newer message that takes it back counts.
                let Some(reads) = live.reads_in_time(latched(Some("unconfirmed"))) else {
                    return false;
                };
                assert_eq!(reads, says(UNCONFIRMED, true));
                assert_eq!(
                    live.sent_after(0),
                    confirms("prompt-1"),
                    "the click confirmed nothing"
                );
                true
            });
        }
    }

    #[test]
    fn the_naming_stops_own_result_counts() {
        let mut live = click_ready(gate_never_confirms);
        live.press();
        live.release();
        live.show(latched_in_fault());
        assert_eq!(line(&mut live.cx, &live.panel), None);
        settle(&mut live.panel);
        // At once, and with the next message.
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        live.show(latched_in_fault());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        // The hint stays: another click on E-Stop is the way out.
        assert!(hint(&live.cx, &live.panel).is_some());
    }

    #[test]
    fn a_click_that_confirms_nothing_leaves_the_plain_stop_to_count() {
        // Let go beside E-Stop.
        let mut live = click_ready(gate_never_confirms);
        live.press();
        plain_stop_ends(&mut live);
        live.show(latched_in_fault());
        assert_eq!(line(&mut live.cx, &live.panel), None);
        live.window.mouse_up(&mut live.cx, &mut live.panel, true);
        live.show(latched_in_fault());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        // That stays while the next click is under way.
        live.draw();
        live.press();
        live.show(latched_in_fault());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        live.release();
        settle(&mut live.panel);

        // Held for long: a stop that is not confirmed by then is worth knowing.
        let mut live = click_ready(gate_never_confirms);
        live.press();
        plain_stop_ends(&mut live);
        let now = Instant::now() + Duration::from_millis(2100);
        live.panel
            .apply_robot_state(&mut live.cx, latched_in_fault(), now);
        live.panel.render(&mut live.cx, now);
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));

        // The gate opened another prompt meanwhile: the release names none.
        let mut live = click_ready(gate_never_confirms);
        live.press();
        let mut other = latched_in_fault();
        report(&mut other).recover_prompt = named("prompt-2");
        live.show(other.clone());
        live.release();
        settle(&mut live.panel);
        live.show(other);
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
    }

    #[test]
    fn a_stop_in_a_fault_without_a_prompt_is_unconfirmed_at_once() {
        let mut live = live(HashMap::new());
        live.gateway.answer_with(gate_never_confirms);
        live.show(in_fault("telemetry_lost", None));
        live.draw();
        live.press();
        let mut fault = latched_in_fault();
        report(&mut fault).recover_prompt = Said::Null;
        live.show(fault);
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        live.release();
    }

    // ---- T19-f: only a confirmed stop reads as one ----

    /// Press and let go of E-Stop at a healthy gate, and wait for its answer.
    fn estop_works(live: &mut Live) {
        live.draw();
        live.press();
        live.release();
        settle(&mut live.panel);
    }

    #[test]
    fn the_robots_own_word_confirms_the_newest_stop_until_the_reset() {
        let mut live = live(HashMap::new());
        live.show(lost_teleop());
        estop_works(&mut live);
        // The gate's answer is not the robot's word.
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), None);
        live.show(latched(Some("confirmed")));
        assert_eq!(line(&mut live.cx, &live.panel), confirmed());
        live.panel.language = Language::Chinese;
        live.show(latched(Some("confirmed")));
        let chinese = Some(("机器人已确认停止".into(), Tone::Detail));
        assert_eq!(line(&mut live.cx, &live.panel), chinese);
        live.panel.language = Language::English;
        // Another E-Stop: what the robot said before it does not answer it.
        estop_works(&mut live);
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), None);
        live.show(latched(Some("confirmed")));
        assert_eq!(line(&mut live.cx, &live.panel), confirmed());
        // Stand / Reset ends it at once, whenever the gate's next message comes.
        live.clicks(ids!(reset));
        settle(&mut live.panel);
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), None);
        let mut rearmed = lost_teleop();
        report(&mut rearmed).freeze = named("confirmed");
        live.show(rearmed);
        assert_eq!(line(&mut live.cx, &live.panel), None);
    }

    /// The gate and its driver stopped; the driver had nothing to freeze.
    fn nothing_frozen() -> RobotStateMsg {
        RobotStateMsg {
            arm_mode: Said::Null,
            ..latched(None)
        }
    }

    // T19-g.
    #[test]
    fn a_stop_that_froze_nothing_reads_by_who_carries_the_arm() {
        let both = |live: &mut Live, state: RobotStateMsg, english, chinese: (&str, Tone)| {
            live.show(state);
            assert_eq!(line(&mut live.cx, &live.panel), english);
            live.panel.language = Language::Chinese;
            live.panel.render(&mut live.cx, Instant::now());
            let chinese = Some((chinese.0.into(), chinese.1));
            assert_eq!(line(&mut live.cx, &live.panel), chinese);
            live.panel.language = Language::English;
            live.panel.render(&mut live.cx, Instant::now());
        };
        let free = ("机器人已确认停止（手臂没有被托着）", Tone::Detail);
        let red = ("停止未确认——请用机器人遥控器", Tone::Alarm);
        // Before the first Enable, as in every session.
        let mut live = live(HashMap::new());
        let mut idle = lost_teleop();
        idle.arm_mode = Said::Null;
        live.show(idle.clone());
        for _ in 0..2 {
            estop_works(&mut live);
            live.panel.render(&mut live.cx, Instant::now());
            assert_eq!(line(&mut live.cx, &live.panel), None);
            both(&mut live, nothing_frozen(), confirmed_free(), free);
        }
        live.clicks(ids!(reset));
        settle(&mut live.panel);
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), None);
        // With the arm held it does not count, though the gate took it for an answer.
        live.show(lost_teleop());
        estop_works(&mut live);
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), None, "no flash");
        both(&mut live, nothing_frozen(), says(UNCONFIRMED, true), red);
        // Nor does another E-Stop end it, at no moment.
        live.draw();
        live.press();
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        live.release();
        settle(&mut live.panel);
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        both(&mut live, nothing_frozen(), says(UNCONFIRMED, true), red);
        // A hand-back that Studio sees done does.
        let mut done = nothing_frozen();
        done.handback = Said::Value(HandbackReport {
            id: "hb-1".into(),
            status: "done".into(),
            reason: None,
        });
        both(&mut live, done, confirmed_free(), free);
        // So does Stand / Reset, and a fault has its own row.
        live.show(lost_teleop());
        live.show(nothing_frozen());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        let mut fault = nothing_frozen();
        fault.robot_state = Some("FAULT".into());
        report(&mut fault).fault = named("write_failed");
        live.show(fault);
        let write_failed = says("Robot fault: write_failed", false);
        assert_eq!(line(&mut live.cx, &live.panel), write_failed);
        live.show(nothing_frozen());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
        live.clicks(ids!(reset));
        settle(&mut live.panel);
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), None);
    }

    // T19-h.
    #[test]
    fn a_refused_enable_holds_no_arm_only_if_it_is_the_one_that_studio_waits_for() {
        let mut idle = lost_teleop();
        idle.arm_mode = Said::Null;
        let refuse = |live: &mut Live, mode_id: &str, reason: &str| {
            live.panel.apply_enable_refusal(EnableRefused {
                mode_id: mode_id.into(),
                reason: reason.into(),
            });
            live.panel.settle_pending_enable(Instant::now());
            settle(&mut live.panel);
        };
        // Then an E-Stop that has nothing to freeze, and what the line says of it.
        let stops = |live: &mut Live| {
            estop_works(live);
            live.show(nothing_frozen());
            line(&mut live.cx, &live.panel)
        };
        let not_confirmed = says(UNCONFIRMED, true);
        let ready = |state: &RobotStateMsg| {
            let mut live = live(pending_enable_replies());
            live.show(state.clone());
            live
        };
        for reason in [
            "fsm_allowlist_empty",
            "fsm_unavailable",
            "fsm_not_allowed:1",
        ] {
            // Not held before, also after two of them; held before.
            for (before, shown) in [
                (&idle, confirmed_free()),
                (&lost_teleop(), not_confirmed.clone()),
            ] {
                let mut live = ready(before);
                for _ in 0..2 {
                    enable_pending(&mut live);
                    refuse(&mut live, "m-1", reason);
                    let status = format!("Arm mode refused ({reason})");
                    assert_eq!(live.panel.control_status, status);
                }
                assert_eq!(stops(&mut live), shown, "{reason}");
            }
            // It came before the gateway's answer.
            let mut live = ready(&idle);
            let enable = ControlAction::Enable(TeleopMode::Named("arm_sdk".into()));
            live.panel.control_request(enable).unwrap();
            refuse(&mut live, "m-1", reason);
            refuse(&mut live, "m-0", "older");
            assert_eq!(live.panel.model.pending_enable, None);
            assert_eq!(stops(&mut live), confirmed_free(), "{reason}");
            // Another Enable's, then none: Studio withdraws its own. Its refusal comes too late.
            let mut live = ready(&idle);
            let since = enable_pending(&mut live);
            refuse(&mut live, "m-0", reason);
            assert!(live.panel.model.pending_enable.is_some());
            live.panel
                .settle_pending_enable(since + ENABLE_GRANT_TIMEOUT);
            settle(&mut live.panel);
            assert_eq!(live.panel.control_status, "Arm mode timed out");
            refuse(&mut live, "m-1", reason);
            assert_eq!(stops(&mut live), not_confirmed, "{reason}");
            // An E-Stop overtook it.
            let mut live = ready(&idle);
            enable_pending(&mut live);
            live.draw();
            live.press();
            refuse(&mut live, "m-1", reason);
            live.release();
            settle(&mut live.panel);
            live.show(nothing_frozen());
            assert_eq!(line(&mut live.cx, &live.panel), not_confirmed, "{reason}");
        }
        // Any other refusal may come after the driver took the arm.
        for reason in ["robot_not_ready", "estopped", "fsm_left_allowlist:1"] {
            let mut live = ready(&idle);
            enable_pending(&mut live);
            refuse(&mut live, "m-1", reason);
            assert_eq!(stops(&mut live), not_confirmed, "{reason}");
        }
    }

    /// The driver dies while a stop is latched, and E-Stop is clicked: the gate's next message is
    /// new, but what the driver says in it is from before the click.
    #[test]
    fn only_a_report_from_after_the_estop_confirms_it() {
        let mut idle = lost_teleop();
        idle.arm_mode = Said::Null;
        let frozen = latched(Some("confirmed"));
        for (before, stop, shown) in [
            (&idle, nothing_frozen(), confirmed_free()),
            (&idle, frozen.clone(), confirmed()),
            (&lost_teleop(), frozen, confirmed()),
        ] {
            let mut live = live(HashMap::new());
            live.show(before.clone());
            estop_works(&mut live);
            live.show(stop.clone());
            assert_eq!(line(&mut live.cx, &live.panel), shown);
            let died = Instant::now();
            std::thread::sleep(Duration::from_millis(100));
            estop_works(&mut live);
            // A message every moment, until the report in it is too old.
            loop {
                let age = died.elapsed().as_millis() as u64;
                if age > 950 {
                    break;
                }
                live.show(aged(stop.clone(), age));
                assert_eq!(line(&mut live.cx, &live.panel), None, "{age} ms");
                std::thread::sleep(Duration::from_millis(20));
            }
            live.show(aged(stop.clone(), 1001));
            let silent = line(&mut live.cx, &live.panel).unwrap();
            assert_eq!(silent.1, Tone::Alarm, "{silent:?}");
            // The driver reports again.
            live.show(stop.clone());
            assert_eq!(line(&mut live.cx, &live.panel), shown);
            // Nor is a message from before Stand / Reset that comes after its answer.
            std::thread::sleep(Duration::from_millis(20));
            live.clicks(ids!(reset));
            settle(&mut live.panel);
            live.show(aged(stop, 190));
            assert_eq!(line(&mut live.cx, &live.panel), None);
        }
        // Nor does such a report raise anything by itself.
        let mut live = live(HashMap::new());
        live.show(lost_teleop());
        estop_works(&mut live);
        live.show(aged(nothing_frozen(), 900));
        assert_eq!(line(&mut live.cx, &live.panel), None);
        live.show(nothing_frozen());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
    }

    impl Live {
        /// The dataflow is stopped: no message comes any more, and nobody answers.
        fn dataflow_stops(&mut self) {
            let nobody = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap();
            self.gateway = FakeGateway::start(nobody);
            self.robot = FakeRobot::start(&self.session, "nobody", json!({}));
        }

        /// What the line says on every timer tick for this long, and since when; only the changes.
        fn watches(&mut self, how_long: Duration) -> Vec<(Duration, Option<(String, Tone)>)> {
            let start = Instant::now();
            let mut seen: Vec<(Duration, Option<(String, Tone)>)> = Vec::new();
            while start.elapsed() < how_long {
                let now = Instant::now();
                self.panel.poll_io(&mut self.cx, now);
                self.panel.render(&mut self.cx, now);
                let line = line(&mut self.cx, &self.panel);
                if seen.last().is_none_or(|(_, last)| *last != line) {
                    seen.push((start.elapsed(), line));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            seen
        }
    }

    /// `Disconnect` after `Release Control`, or the dataflow is stopped with the page open.
    #[test]
    fn an_ordinary_end_of_a_session_raises_nothing() {
        let mut idle = lost_teleop();
        idle.arm_mode = Said::Null;
        let ends: [(&str, fn(&mut Live)); 2] = [
            ("Disconnect", |live| live.clicks(ids!(unlink))),
            ("the dataflow stops", Live::dataflow_stops),
        ];
        std::thread::scope(|scope| {
            for (end, ends) in ends {
                for (state, held) in [(idle.clone(), false), (lost_teleop(), true)] {
                    scope.spawn(move || {
                        let mut live = live(HashMap::new());
                        live.panel.control_request(ControlAction::Release).unwrap();
                        settle(&mut live.panel);
                        live.show(state);
                        assert_eq!(line(&mut live.cx, &live.panel), None);
                        ends(&mut live);
                        let seen = live.watches(Duration::from_millis(4500));
                        let texts: Vec<_> = seen.iter().map(|(_, line)| line.clone()).collect();
                        if held {
                            assert_eq!(texts, [None, says(SILENT, true)], "{end}: {seen:?}");
                            let after = seen[1].0.as_millis();
                            assert!((800..1500).contains(&after), "{end}: {seen:?}");
                        } else {
                            assert_eq!(texts, [None], "{end}: {seen:?}");
                        }
                    });
                }
            }
        });
    }

    /// A row 2 or 3b that only the last message raised, when that message is dropped.
    #[test]
    fn an_unconfirmed_stop_and_keep_clear_stay_through_disconnect() {
        type Act = fn(&mut Live);
        let acts: [(&str, Act); 3] = [
            ("Disconnect", |live| live.clicks(ids!(unlink))),
            ("Connect", |live| {
                live.panel.model.arp = ArpState::Disconnected;
                live.panel.render(&mut live.cx, Instant::now());
                live.clicks(ids!(arp_connect));
            }),
            ("an E-Stop of another robot, then back", |live| {
                live.panel.control.take().unwrap().shutdown();
                live.panel.model.arp = ArpState::Disconnected;
                live.draw();
                let field = live.panel.root.text_input(&live.cx, ids!(robot_id));
                field.set_text(&mut live.cx, "g1-lab-02");
                live.panel.stop_robot(&mut live.cx, None).unwrap();
                field.set_text(&mut live.cx, "g1-lab-01");
                live.panel.watch("g1-lab-01".into(), Instant::now());
            }),
        ];
        let mut unfrozen = latched(Some("unconfirmed"));
        let mut not_held = unfrozen.clone();
        not_held.arm_mode = Said::Null;
        report(&mut unfrozen).fault = named("write_failed");
        let mut out_of_mode = unfrozen.clone();
        report(&mut out_of_mode).fault = named("fsm_left_allowlist:1");
        let mut left = out_of_mode.clone();
        left.gate_state = GateState::Leased;
        left.robot_state = Some("FAULT".into());
        std::thread::scope(|scope| {
            for (act, go) in acts {
                for (before, state) in [
                    (lost_teleop(), nothing_frozen()),
                    (lost_teleop(), unfrozen.clone()),
                    (not_held.clone(), not_held.clone()),
                    (lost_teleop(), out_of_mode.clone()),
                    (lost_teleop(), left.clone()),
                ] {
                    // The first look after the act comes before the driver could be silent, or the
                    // run counts for nothing.
                    scope.spawn(move || {
                        unstalled(|| {
                            let mut live = live(HashMap::new());
                            live.show(before.clone());
                            live.panel.control_request(ControlAction::Release).unwrap();
                            settle(&mut live.panel);
                            // The gate stopped by itself.
                            live.panel.model.estopped = true;
                            let at = Instant::now();
                            live.show(state.clone());
                            assert!(!live.panel.memory().stop_unconfirmed());
                            let shown = line(&mut live.cx, &live.panel);
                            if at.elapsed() > STALL {
                                return false;
                            }
                            let (text, tone) = shown.clone().unwrap();
                            let is_left = text.starts_with("Robot left the allowed motion mode");
                            assert!(is_left || text.starts_with("Stop NOT confirmed"), "{text}");
                            assert_eq!(tone == Tone::Alarm, !is_left);
                            go(&mut live);
                            // The same text, then row 1 without a gap.
                            let watched = Instant::now();
                            let seen = live.watches(Duration::from_millis(2600));
                            if (watched + seen[0].0).duration_since(at) > STALL {
                                return false;
                            }
                            assert_eq!(seen[0].1, shown, "{act}: {seen:?}");
                            assert_eq!(seen.len(), 2, "{act}: {seen:?}");
                            let (silent, tone) = seen[1].1.clone().unwrap();
                            assert!(
                                silent.starts_with("Robot driver not responding"),
                                "{seen:?}"
                            );
                            assert_eq!(tone, Tone::Alarm);
                            true
                        })
                    });
                }
            }
        });
    }

    /// Nothing is known any more from the moment Studio or the robot lets go.
    #[test]
    fn a_remembered_or_old_confirmation_is_none() {
        // With the link: the driver's age is added up, then it counts as silent.
        let now = Instant::now();
        let (mut cx, mut panel) = handback_ready(now);
        panel.model.arp = ArpState::Estopped;
        panel.apply_robot_state(&mut cx, latched(Some("confirmed")), now);
        for (after, says) in [
            (0, confirmed()),
            (1000, confirmed()),
            (1001, says(SILENT, true)),
        ] {
            panel.render(&mut cx, now + Duration::from_millis(after));
            assert_eq!(line(&mut cx, &panel), says, "{after}");
        }
        panel.control.take().unwrap().shutdown();
        // The message goes with the connection.
        let acts: [fn(&mut Live); 2] = [
            |live| live.clicks(ids!(unlink)),
            |live| live.panel.connect_arp(&mut live.cx).unwrap(),
        ];
        for act in acts {
            let mut live = live(HashMap::new());
            live.show(lost_teleop());
            estop_works(&mut live);
            live.show(latched(Some("confirmed")));
            assert_eq!(line(&mut live.cx, &live.panel), confirmed());
            act(&mut live);
            live.panel.render(&mut live.cx, Instant::now());
            assert_eq!(line(&mut live.cx, &live.panel), None);
        }
    }

    /// Without a gateway E-Stop goes to the robot ID on the page, whatever robot Studio listens to.
    #[test]
    fn one_robots_word_never_confirms_the_stop_of_another() {
        let mut live = live(HashMap::new());
        let send = |live: &mut Live| live.arrives(&Wire::stopped());
        live.show(teleop());
        live.panel.control.take().unwrap().shutdown();
        live.panel.model.arp = ArpState::Disconnected;
        assert_eq!(send(&mut live), confirmed());
        let field = live.panel.root.text_input(&live.cx, ids!(robot_id));
        // Studio knows the other one from before.
        let memory = live.panel.memories.entry("g1-lab-02".into()).or_default();
        memory.see(&teleop(), Instant::now());
        field.set_text(&mut live.cx, "g1-lab-02");
        live.draw();
        live.press();
        live.release();
        for _ in 0..2 {
            assert_eq!(send(&mut live), says(UNCONFIRMED, true));
        }
        // Back to the first one: its own stop is not confirmed either, only sent.
        field.set_text(&mut live.cx, "g1-lab-01");
        live.draw();
        live.press();
        live.release();
        live.panel.render(&mut live.cx, Instant::now());
        assert_eq!(line(&mut live.cx, &live.panel), says(UNCONFIRMED, true));
    }

    type Recorded = (u64, Vec<&'static str>);

    /// In ms, a little before the message arrived.
    fn made_at(words: &[&str]) -> u64 {
        words[14].parse().unwrap()
    }

    /// The payload of a recorded `robot.state`.
    fn recorded_payload(words: &[&str]) -> Value {
        let given = |word: &str| (word != "-").then(|| word.to_owned());
        let handback = given(words[4]).map(|handback| {
            let mut parts = handback.split(':').map(str::to_owned);
            let mut part = || parts.next().filter(|part| part != "-");
            json!({"id": part(), "status": part(), "reason": part()})
        });
        json!({
            "gate_state": words[0], "phase": words[1], "robot_state": given(words[2]),
            "arm_mode": given(words[3]), "handback": handback,
            "mode": {"pending": given(words[5]), "granted": given(words[6])},
            "robot": {
                "status_age_ms": given(words[7]).map(|age| age.parse::<u64>().unwrap()),
                "freeze": given(words[8]),
                "fault": given(words[9]), "recoverable": words[10] == "yes",
                "recover_prompt": given(words[11]).map(|id| json!({"id": id})),
                "stop_confirmed": words[12] == "yes", "stop_request": given(words[13]),
                "sent": {"boot": boot_id(), "mono_ns": made_at(words) * 1_000_000},
            },
        })
    }

    fn recorded_state(words: &[&str]) -> RobotStateMsg {
        let message = Wire(recorded_payload(words)).payload("");
        parse_robot_state(message.as_bytes()).unwrap()
    }

    fn recorded_scenarios() -> Vec<(&'static str, Vec<Recorded>)> {
        let mut scenarios: Vec<(&str, Vec<Recorded>)> = Vec::new();
        for line in crate::recorded::RECORDED.lines() {
            if let Some(name) = line.strip_prefix("# ") {
                scenarios.push((name, Vec::new()));
                continue;
            }
            let mut words = line.split(' ');
            let t = words.next().unwrap().parse().unwrap();
            let (_, events) = scenarios.last_mut().unwrap();
            events.push((t, words.collect()));
        }
        scenarios
    }

    /// What the page says of a stop: rows 6, 6b and 2 (and 2b).
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Says {
        Confirmed,
        NothingHeld,
        NotConfirmed,
    }

    /// Play a scenario through the page: from when to when it said what of a stop. Studio starts
    /// at `from`; later than 0 the clicks were another Studio's. The gate dies at `gate_dies`, if
    /// not before. Panics if the recording does not bear out a confirmation, or if a stop that
    /// froze nothing while the arm may be held is not shown as unconfirmed.
    fn stops_in(events: &[Recorded], from: u64, gate_dies: u64) -> Vec<(Says, u64, u64)> {
        // Later than any real clock the page reads while this runs.
        let base = Instant::now() + Duration::from_secs(3600);
        let (mut cx, mut panel) = panel_fixture(base);
        idle_control(&mut panel);
        panel.model.arp = ArpState::Connected;
        panel.model.capabilities = Some(handback_caps());
        panel.model.robot = None;
        panel.model.estopped = false;
        panel.connected_at = Some(base + Duration::from_millis(from));
        let ended = |action, state, result: Result<(), &str>| ControlUpdate {
            action,
            generation: 0,
            state,
            stopping: false,
            result: result.map_err(Into::into),
            connected: false,
            capabilities: None,
            pending_enable: None,
            handback: None,
            stop_unconfirmed: result.is_err(),
            refused: false,
            stop_id: None,
        };
        let enable = || Some(ControlAction::Enable(TeleopMode::Named("arm_sdk".into())));
        // From the recording alone: what the newest message proves of a stop, since the last
        // E-Stop; whether that one failed; and until when Studio may take to notice that the
        // driver or the gate is dead.
        let (mut proven, mut failed, mut dead) = (None, false, None);
        let mut stopped_at = 0;
        // The id of Studio's newest stop, unless a reset got through since, and whether the gate
        // has named it.
        let (mut own_stop, mut is_named) = (None, false);
        // Whether the driver got the newest stop of all, and the gate a report from after that.
        let mut is_answered = events[..events.partition_point(|(t, _)| *t < from)]
            .iter()
            .rfind(|(_, words)| ["asked", "answered"].contains(&words[0]))
            .is_some_and(|(_, words)| words[0] == "answered");
        // Whether the arm may be held, as far as Studio can know, also without the last Enable,
        // and the last hand-back.
        let (mut held, mut held_before, mut handback) = (false, false, String::new());
        let dies = |t: u64, words: &[&str]| match words {
            // Also its last report, if that was still on its way.
            ["driver", "killed" | "heard", ..] => Some(t + 1000),
            ["gate", "killed"] => Some(t + 2000),
            _ => None,
        };
        let mut spans: Vec<(Says, u64, u64)> = Vec::new();
        let mut shown = None;
        let mut look =
            |cx: &mut Cx,
             panel: &mut OrchestrationPanel,
             t: u64,
             now: Instant,
             (proven, failed, dead): (Option<Says>, bool, Option<u64>)| {
                panel.render(cx, now);
                let line = line(cx, panel);
                let says = match &line {
                    said if *said == confirmed() => Some(Says::Confirmed),
                    said if *said == confirmed_free() => Some(Says::NothingHeld),
                    Some((text, Tone::Alarm)) if text.starts_with("Stop NOT confirmed") => {
                        Some(Says::NotConfirmed)
                    }
                    _ => None,
                };
                let is_dead = dead.is_some_and(|noticed| t > noticed);
                if says.is_some_and(|says| says != Says::NotConfirmed) {
                    assert!(says == proven && !failed && !is_dead, "{t}: {line:?}");
                }
                if proven == Some(Says::NotConfirmed) {
                    let is_alarm = matches!(line, Some((_, Tone::Alarm)));
                    assert!(is_alarm, "{t}: {line:?}");
                }
                // A Studio that was just started hears nothing for a moment.
                if is_dead && (from == 0 || t > from + 2000) {
                    assert_eq!(line.as_ref().unwrap().1, Tone::Alarm, "{t}: {line:?}");
                }
                match says {
                    Some(_) if shown == says => spans.last_mut().unwrap().2 = t,
                    Some(says) => spans.push((says, t, t)),
                    None => {}
                }
                shown = says;
            };
        let end = events.last().unwrap().0.min(gate_dies) + 3000;
        let (before, events) = events.split_at(events.partition_point(|(t, _)| *t < from));
        for (t, words) in before {
            if words[0] == "note" && words[1] == "driver" {
                dead = dies(*t, &words[1..]);
            }
        }
        let mut events = events.iter().peekable();
        let mut order = 0;
        for tick in (from..=end).step_by(100) {
            while let Some((t, words)) = events.next_if(|(t, _)| *t <= tick) {
                if *t >= gate_dies {
                    dead = dead.or(dies(gate_dies, &["gate", "killed"]));
                    continue;
                }
                // Later than whatever was recorded in the same millisecond before it.
                order += 1;
                let now = base + Duration::from_millis(*t) + Duration::from_micros(order);
                let (kind, words) = words.split_first().unwrap();
                match *kind {
                    "state" => {
                        let at = base + Duration::from_millis(made_at(words));
                        let at = at + Duration::from_micros(order);
                        panel.apply_robot_state(&mut cx, recorded_state(words), at);
                        if words[3] != "-" {
                            (held, held_before) = (true, true);
                        } else if words[4] != handback && words[4].contains(":done:") {
                            held = false;
                        }
                        handback = words[4].into();
                        // The driver said so after that E-Stop.
                        let age = words[7].parse::<u64>();
                        let is_stopped = [words[0], words[2], words[9], words[11]]
                            == ["ESTOPPED", "ESTOPPED", "-", "-"]
                            && age
                                .is_ok_and(|age| made_at(words).saturating_sub(age) >= stopped_at);
                        // And the gate confirms that one, or a later one of somebody else.
                        let is_own = own_stop == Some(words[13]);
                        let is_answer = own_stop.is_none() || is_own || is_named;
                        is_named |= is_own;
                        proven = match words[8] {
                            "-" if is_stopped && held => Some(Says::NotConfirmed),
                            _ if !is_stopped || !is_answer || !is_answered => None,
                            _ if words[12] != "yes" => None,
                            "confirmed" => Some(Says::Confirmed),
                            "-" => Some(Says::NothingHeld),
                            _ => None,
                        };
                        failed &= proven.is_none_or(|says| says == Says::NotConfirmed);
                    }
                    "asked" | "answered" => is_answered = *kind == "answered",
                    "note" if ["driver", "gate"].contains(&words[0]) => dead = dies(*t, words),
                    "note" => {}
                    "reset" => {
                        // As `control_request` does.
                        panel.control_busy = from == 0;
                        panel.ending_teleop = from == 0;
                    }
                    "event" if from == 0 && words[0] == "enable_refused" => {
                        if words[2].starts_with("fsm_not_allowed:") {
                            held = held_before;
                        }
                        panel.apply_enable_refusal(EnableRefused {
                            mode_id: words[1].into(),
                            reason: words[2].into(),
                        });
                    }
                    "event" => {}
                    "stop" => {
                        failed = false;
                        // Studio knows nothing of another one's click. Its own ends no alarm.
                        if from == 0 {
                            proven = proven.filter(|says| *says == Says::NotConfirmed);
                            stopped_at = *t;
                            (own_stop, is_named) = (Some(words[1]), false);
                            panel.model.latch_stop();
                            panel.model.arp = ArpState::Estopped;
                            panel.memory().stop_sent(words[1], now);
                            let naming = panel.control.as_ref().map(ControlLink::generation);
                            panel.estop_press = (words[0] == "naming").then_some(EstopPress {
                                at: now,
                                was_unconfirmed: true,
                                naming,
                                answered: None,
                            });
                        }
                    }
                    _ if from > 0 => {}
                    "enable" => {
                        held_before = std::mem::replace(&mut held, true);
                        panel.memory().enable_sent(now);
                    }
                    "enable_pending" => {
                        let mut update = ended(enable(), ArpState::LeaseHeld, Ok(()));
                        update.pending_enable = Some(words[0].into());
                        panel.apply_control_update(update, now);
                    }
                    "enable_confirmed" => {
                        let action = Some(ControlAction::ConfirmEnable(words[0].into()));
                        let update = ended(action, ArpState::TeleopEnabled, Ok(()));
                        panel.apply_control_update(update, now);
                    }
                    "stop_ended" => {
                        failed = words[0] != "confirmed";
                        let result = if failed { Err("no answer") } else { Ok(()) };
                        let action = Some(ControlAction::Estop);
                        let mut update = ended(action, ArpState::Estopped, result);
                        update.stop_id = Some(words[1].into());
                        panel.apply_control_update(update, now);
                    }
                    "reset_ended" => {
                        let (state, result) = match words[0] {
                            "ok" => (ArpState::LeaseHeld, Ok(())),
                            _ => (ArpState::Estopped, Err("no answer")),
                        };
                        proven = proven.filter(|_| result.is_err());
                        (failed, stopped_at) = (result.is_err(), *t);
                        // It sends a stop of its own only if the last one was not confirmed.
                        let sent = words.get(1).copied();
                        if result.is_ok() || sent.is_some() {
                            (own_stop, is_named) = (sent, false);
                        }
                        let mut update = ended(Some(ControlAction::Reset), state, result);
                        update.stop_id = sent.map(Into::into);
                        panel.apply_control_update(update, now);
                    }
                    "lease_lost" => {
                        let mut update = ended(None, ArpState::Estopped, Err("no heartbeat"));
                        update.stopping = true;
                        panel.apply_control_update(update, now);
                    }
                    other => panic!("{other}"),
                }
                // As `settle_pending_enable` does, with the answer of the control worker.
                let pending = panel.model.pending_enable.as_ref().map(|(id, _)| id);
                let refusals = panel.enable_refusals.iter();
                let mut refusals = refusals.filter(|refusal| Some(&refusal.mode_id) == pending);
                if let Some(EnableRefused { mode_id, reason }) = refusals.next().cloned() {
                    let action = Some(ControlAction::RefuseEnable { mode_id, reason });
                    panel.apply_control_update(ended(action, ArpState::LeaseHeld, Ok(())), now);
                }
                look(&mut cx, &mut panel, *t, now, (proven, failed, dead));
            }
            let now = base + Duration::from_millis(tick) + Duration::from_micros(order + 1);
            look(&mut cx, &mut panel, tick, now, (proven, failed, dead));
        }
        panel.control.take().unwrap().shutdown();
        spans
    }

    /// The real gate and driver: after a confirmed stop the text comes with the next message and
    /// stays until the reset, a fault or silence; it never shows otherwise, nor in a Studio that is
    /// started later.
    #[test]
    fn recorded_robots_confirm_exactly_their_confirmed_stops() {
        use Says::*;
        let scenarios = recorded_scenarios();
        // To the last look before it ended; between messages the page is looked at every 100 ms.
        let stops: HashMap<&str, Vec<(Says, u64, u64)>> = HashMap::from([
            // Until the driver is silent for a second.
            (
                "driver_killed_after_confirmed_stop",
                vec![(Confirmed, 2605, 5000)],
            ),
            // The plain stops in the fault confirm nothing, only the click that names the prompt.
            (
                "cable_pulled",
                vec![(NotConfirmed, 6605, 10605), (Confirmed, 10605, 11605)],
            ),
            // Out of the allowed mode no prompt comes (ruling F-a): neither E-Stop is confirmed,
            // nor the stop of the Stand / Reset that fails.
            ("remote_then_estop", vec![(NotConfirmed, 4105, 14000)]),
            // Until the robot leaves the allowed mode.
            (
                "estop_then_remote",
                vec![(Confirmed, 2605, 4400), (NotConfirmed, 4500, 11000)],
            ),
            ("handback_then_remote", vec![(NotConfirmed, 4805, 7800)]),
            ("handback_interrupted", vec![(Confirmed, 3305, 4805)]),
            // Studio follows the gate's stop with its own.
            ("vr_stop_healthy", vec![(Confirmed, 2605, 4105)]),
            // Left X, then another client's stop: each takes the text away until the driver has
            // answered that one, here in the same millisecond. The last left X comes after the
            // driver's end, and is never confirmed.
            (
                "stopped_again_by_others",
                vec![
                    (Confirmed, 2605, 3905),
                    (Confirmed, 3905, 5105),
                    (Confirmed, 5105, 6635),
                ],
            ),
            // The first E-Stop got no answer. The driver is back at 10120 and has nothing to
            // freeze, so neither its reports nor the gate's answer to the second E-Stop at 12105
            // end the alarm, only the reset.
            (
                "driver_killed_following",
                vec![(NotConfirmed, 10120, 13105)],
            ),
            // The driver dies while a stop is latched. The gate repeats its last report, which says
            // nothing of the next E-Stop, and a second later it answers that this one is not
            // confirmed. By then the driver has been silent for longer, and the page says that.
            (
                "driver_killed_while_latched_then_estop",
                vec![(Confirmed, 2605, 4400)],
            ),
            (
                "driver_killed_while_latched_before_the_first_enable",
                vec![(NothingHeld, 1100, 2900)],
            ),
            // The gate restarts first, and does not know of the stop.
            (
                "gate_restarted_and_driver_killed_while_latched",
                vec![(Confirmed, 2605, 4105)],
            ),
            // The arm was never held, or is not held any more.
            (
                "stopped_before_the_first_enable",
                vec![(NothingHeld, 1100, 2600), (NothingHeld, 3600, 5100)],
            ),
            ("stopped_after_a_handback", vec![(NothingHeld, 4605, 6105)]),
            // The driver refused that Enable for the robot's motion mode (T19-h).
            (
                "stopped_after_a_refused_enable",
                vec![(NothingHeld, 3600, 5100)],
            ),
            // A report about the first stop, made before the next one at 3660, reaches the gate at
            // 3920. It confirms nothing, and nothing else comes from that driver.
            (
                "late_report_then_estop_driver_dead",
                vec![(Confirmed, 2605, 3620), (NotConfirmed, 4660, 4900)],
            ),
            (
                "late_report_then_left_x_driver_dead",
                vec![(Confirmed, 2605, 3660)],
            ),
            // The second click is answered after the first one: by then the driver is silent.
            (
                "late_report_then_two_clicks_driver_dead",
                vec![(Confirmed, 2605, 3620)],
            ),
            // This driver lives: its answer to the next stop is there 320 ms after that.
            (
                "late_report_then_estop",
                vec![(Confirmed, 2605, 3620), (Confirmed, 3980, 6300)],
            ),
            (
                "late_report_then_left_x",
                vec![(Confirmed, 2605, 3660), (Confirmed, 3980, 5900)],
            ),
            (
                "late_report_then_two_clicks",
                vec![(Confirmed, 2605, 3620), (Confirmed, 4020, 6400)],
            ),
            // The driver's answer to left X at 3905 comes after the first Stand / Reset was refused.
            // The second one sends a stop of its own.
            (
                "left_x_just_before_a_reset",
                vec![
                    (Confirmed, 2605, 3905),
                    (Confirmed, 4225, 5005),
                    (Confirmed, 5325, 5600),
                ],
            ),
        ]);
        assert_eq!(scenarios.len(), 27);
        for name in stops.keys() {
            assert!(scenarios.iter().any(|(scenario, _)| scenario == name));
        }
        std::thread::scope(|scope| {
            for (name, events) in &scenarios {
                let stops = stops.get(name).cloned().unwrap_or_default();
                scope.spawn(move || {
                    assert_eq!(stops_in(events, 0, u64::MAX), stops, "{name}");
                    for (t, words) in events.iter().filter(|(_, words)| words[0] == "note") {
                        for later in [300, 1400] {
                            eprintln!("{name}, Studio started {later} ms after {words:?}");
                            stops_in(events, t + later, u64::MAX);
                        }
                    }
                    if *name == "driver_killed_after_confirmed_stop" {
                        // The gate dies instead: its last message came at 3620.
                        let until_silent = [(Confirmed, 2605, 4600)];
                        assert_eq!(stops_in(events, 0, 4105), until_silent);
                    }
                    if *name == "driver_killed_following" {
                        // T19-e: a Studio started after the driver cannot know of its arm.
                        let late = [(NothingHeld, 10620, 12105), (NothingHeld, 12105, 13105)];
                        assert_eq!(stops_in(events, 10385, u64::MAX), late);
                    }
                });
            }
        });
    }

    // ---- T19-j: a tester may relax only on evidence with an identity, a time and a value ----

    use dorobot_studio_core::guided_session::monotonic_ns;

    fn boot_id() -> String {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
        id.trim().into()
    }

    /// A `robot.state` as the gate puts it on the wire, made when it was written down here.
    #[derive(Clone, Debug)]
    struct Wire(Value);

    impl Wire {
        /// The gate and the driver stopped, and the robot took the driver's frozen pose. No client
        /// asked for it: left X did, say.
        fn stopped() -> Self {
            Self(json!({
                "gate_state": "ESTOPPED", "phase": "NONE", "robot_state": "ESTOPPED",
                "lease_holder": null, "arm_mode": "arm_sdk",
                "mode": {"pending": null, "granted": null}, "handback": null,
                "robot": {
                    "freeze": "confirmed", "fault": null, "recoverable": false,
                    "recover_prompt": null, "status_age_ms": 0,
                    "stop_confirmed": true, "stop_request": null,
                    "sent": {"boot": boot_id(), "mono_ns": monotonic_ns().unwrap()},
                },
            }))
        }

        /// Nothing is stopped, teleop is off, and the driver holds the arm.
        fn leased() -> Self {
            Self::stopped()
                .set("gate_state", "LEASED")
                .set("robot_state", "HOLDING")
                .set("robot.freeze", Value::Null)
                .set("robot.stop_confirmed", false)
        }

        /// The same, and the robot's own controller has the arm.
        fn idle() -> Self {
            Self::leased().set("arm_mode", Value::Null)
        }

        /// Put a field, or take it away (`path` with dots).
        fn change(mut self, path: &str, value: Option<Value>) -> Self {
            let (parent, key) = match path.rsplit_once('.') {
                Some((parent, key)) => (format!("/{}", parent.replace('.', "/")), key),
                None => (String::new(), path),
            };
            let parent = self.0.pointer_mut(&parent).unwrap().as_object_mut();
            match value {
                Some(value) => parent.unwrap().insert(key.into(), value),
                None => parent.unwrap().remove(key),
            };
            self
        }

        fn set(self, path: &str, value: impl Into<Value>) -> Self {
            self.change(path, Some(value.into()))
        }

        fn without(self, path: &str) -> Self {
            self.change(path, None)
        }

        /// The newest stop that a client asked for is this one.
        fn of(self, stop: &str) -> Self {
            self.set("robot.stop_request", stop)
        }

        fn payload(&self, ts: &str) -> String {
            json!({
                "stream": "robot.state", "schema": "robot.state.v1", "seq": 7, "ts": ts,
                "payload": self.0,
            })
            .to_string()
        }
    }

    /// So long without the driver's word, and the page may say that it is not responding: rightly,
    /// on a machine this busy. Below the second that it takes, with room for one more look.
    const STALL: Duration = Duration::from_millis(800);

    /// Run a test that the driver's messages keep alive until one run was not stalled by the
    /// machine. Each run says whether it was not; it fails the test only for what it is about.
    fn unstalled(mut run: impl FnMut() -> bool) {
        for _ in 0..10 {
            if run() {
                return;
            }
            eprintln!("The machine stalled the driver's messages: the run counts for nothing");
        }
        panic!("The machine stalled ten runs in a row");
    }

    impl Live {
        /// A message made now: what the line says of it, read while it is fresh. A busy machine
        /// may take longer, and then the robot sends another one.
        fn arrives_fresh(&mut self, made: impl Fn() -> Wire) -> Option<(String, Tone)> {
            for _ in 0..10 {
                let message = made();
                let at = Instant::now();
                let says = self.arrives(&message);
                if at.elapsed() < STALL {
                    return says;
                }
                eprintln!("The machine stalled the message: the robot sends another one");
            }
            panic!("The machine stalled ten messages in a row");
        }

        /// The message, shown and read now: none if the machine took longer than `STALL` for that,
        /// from before `show`, which dates it. The run then counts for nothing.
        fn reads_in_time(&mut self, robot: RobotStateMsg) -> Option<Option<(String, Tone)>> {
            let shown = Instant::now();
            self.show(robot);
            let says = line(&mut self.cx, &self.panel);
            (shown.elapsed() <= STALL).then_some(says)
        }

        /// The message reaches Studio now, whenever it was made: what the line says then.
        fn arrives(&mut self, message: &Wire) -> Option<(String, Tone)> {
            self.arrives_stamped(message, "2026-12-16T10:00:00.000Z")
        }

        /// The same with this wall-clock time on it.
        fn arrives_stamped(&mut self, message: &Wire, ts: &str) -> Option<(String, Tone)> {
            use zenoh::Wait;
            let topic = robot_state_topic("g1-lab-01");
            self.session.put(topic, message.payload(ts)).wait().unwrap();
            std::thread::sleep(Duration::from_millis(50));
            self.now_reads()
        }

        /// What the line says on the next timer tick.
        fn now_reads(&mut self) -> Option<(String, Tone)> {
            let now = Instant::now();
            self.panel.poll_io(&mut self.cx, now);
            self.panel.render(&mut self.cx, now);
            line(&mut self.cx, &self.panel)
        }

        fn stop_ids(&self) -> Vec<String> {
            let stops = self.stops_received();
            stops.into_iter().map(|(_, id)| id).collect()
        }

        /// Click E-Stop, with an answer of the gateway: the id of that stop.
        fn stops(&mut self) -> String {
            estop_works(self);
            self.stop_ids().pop().unwrap()
        }
    }

    fn reads_confirmed(line: &Option<(String, Tone)>) -> bool {
        matches!(line, Some((_, Tone::Detail)))
    }

    // P0 of the external review.
    #[test]
    fn a_message_from_before_the_click_confirms_nothing_however_late_it_comes() {
        std::thread::scope(|scope| {
            for (before, after) in [(40, 3060), (40, 900), (40, 100), (900, 60)] {
                let firsts: [(fn() -> Wire, _); 3] = [
                    (Wire::leased, None),
                    (Wire::leased, Some("another client's")),
                    (Wire::idle, None),
                ];
                for (first, whose) in firsts {
                    let case = format!("{before} ms before, {after} ms after, {whose:?}");
                    scope.spawn(move || {
                        unstalled(|| {
                            let mut live = live(HashMap::new());
                            assert_eq!(live.arrives_fresh(first), None, "{case}");
                            let frees = first().0["arm_mode"].is_null();
                            let stopped = || match frees {
                                true => Wire::stopped()
                                    .set("arm_mode", Value::Null)
                                    .set("robot.freeze", Value::Null),
                                false => Wire::stopped(),
                            };
                            let mut early = stopped();
                            if let Some(whose) = whose {
                                early = early.of(whose);
                            }
                            let made = early.0["robot"]["sent"]["mono_ns"].as_u64();
                            std::thread::sleep(Duration::from_millis(before));
                            let clicked = Instant::now();
                            let stop = live.stops();
                            let delivered = clicked + Duration::from_millis(after);
                            std::thread::sleep(delivered.saturating_duration_since(Instant::now()));
                            let says = live.arrives(&early);
                            assert!(!reads_confirmed(&says), "{case}: {says:?}");
                            // The page took it in, unless it was under way for too long: as
                            // the slowest case means it to be, or because the machine held the
                            // click up. That one proves nothing, and the case runs again.
                            let robot = live.panel.model.robot.as_ref();
                            let sent = robot.and_then(|(state, _)| state.sent());
                            let applied = sent.is_some_and(|sent| Some(sent.mono_ns) == made);
                            let too_late =
                                Duration::from_millis(before + after) > ROBOT_STATE_FRESH;
                            if too_late {
                                assert!(!applied, "{case}: taken in after more than 2 s");
                            } else if !applied {
                                return false;
                            }
                            // The robot's answer to it, made and delivered as always.
                            let says = live.arrives_fresh(|| stopped().of(&stop));
                            let free = confirmed_free().filter(|_| frees);
                            assert_eq!(says, free.or(confirmed()), "{case}");
                            true
                        })
                    });
                }
            }
        });
    }

    // P0-b.
    #[test]
    fn another_report_of_an_earlier_stop_does_not_confirm_the_newest() {
        for theirs in [false, true] {
            let mut live = live(HashMap::new());
            live.arrives(&Wire::leased());
            let first = match theirs {
                true => "another client's".to_owned(),
                false => live.stops(),
            };
            assert_eq!(live.arrives(&Wire::stopped().of(&first)), confirmed());
            let second = live.stops();
            assert_ne!(first, second);
            // The second stop is still on its way: whatever the gate says is of the first one.
            for _ in 0..3 {
                assert_eq!(live.arrives(&Wire::stopped().of(&first)), None);
            }
            assert_eq!(live.arrives(&Wire::stopped().of(&second)), confirmed());
        }
    }

    /// One look at the page while a recording is played.
    struct Look {
        /// The last event before it.
        event: usize,
        /// In ms, as in the recording.
        t: u64,
        line: Option<(String, Tone)>,
        status: String,
        /// The machine kept the driver's newest message from the page for so long that the page
        /// may say that the driver is not responding.
        stalled: bool,
    }

    /// Play a recording over the wire in real time, from just before its first stop: each message
    /// when the gate sent it, with the ids of this page's own stops, and each click a real one. The
    /// gateway gives the first E-Stop its answer at once, the others this `answer`.
    fn played(
        live: &mut Live,
        events: &[Recorded],
        answer: crate::test_robot::Answer,
    ) -> Vec<Look> {
        use zenoh::Wait;
        let first = events.iter().position(|(_, words)| words[0] == "stop");
        let mut before = events[..first.unwrap()].iter();
        let from = before.rposition(|(_, words)| words[0] == "state").unwrap();
        // When the recording began, if it is at `t` now.
        let began = |t: u64| {
            let at = Instant::now() - Duration::from_millis(t);
            (at, monotonic_ns().unwrap() - t * 1_000_000)
        };
        // The newest message sent: when it was made, and how old the driver's report in it was.
        let mut newest_made: Option<(Instant, Duration)> = None;
        let look = |live: &mut Live, event: usize, start: Instant, newest: Option<(Instant, _)>| {
            let line = live.now_reads();
            let t = start.elapsed().as_millis() as u64;
            let status = live.panel.control_status.clone();
            let stalled =
                newest.is_some_and(|(made, age): (Instant, Duration)| made.elapsed() + age > STALL);
            Look {
                event,
                t,
                line,
                status,
                stalled,
            }
        };
        // The stop that Studio has sent and the recording has not named yet.
        let newest = |live: &Live, ids: &HashMap<&str, String>| {
            let mut newest = None;
            wait_for("the stop", || {
                let mut sent = live.stop_ids().into_iter();
                newest = sent.rfind(|id| !ids.values().any(|known| known == id));
                newest.is_some()
            });
            newest.unwrap()
        };
        let (mut start, mut start_ns) = began(events[from].0);
        let mut ids: HashMap<&str, String> = HashMap::new();
        let mut seen = Vec::new();
        for (event, (t, words)) in events.iter().enumerate().skip(from) {
            // Drawing may take a while: not at the time of the click.
            if words[0] == "stop" {
                live.draw();
            }
            while start.elapsed() < Duration::from_millis(*t) {
                seen.push(look(live, event - 1, start, newest_made));
                std::thread::sleep(Duration::from_millis(5));
            }
            let (kind, words) = words.split_first().unwrap();
            match *kind {
                "state" => {
                    let made = start_ns + made_at(words) * 1_000_000;
                    let payload = recorded_payload(words);
                    let age = payload["robot"]["status_age_ms"].as_u64().unwrap_or(0);
                    let made_here = start + Duration::from_millis(made_at(words));
                    newest_made = Some((made_here, Duration::from_millis(age)));
                    let mut message = Wire(payload).set("robot.sent.mono_ns", made);
                    if words[13] != "-" {
                        if !ids.contains_key(words[13]) {
                            // A Stand / Reset sent it.
                            let stop = newest(live, &ids);
                            ids.insert(words[13], stop);
                        }
                        message = message.of(&ids[words[13]]);
                    }
                    let topic = robot_state_topic("g1-lab-01");
                    let sent = live.session.put(topic, message.payload(""));
                    sent.wait().unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                }
                "stop" => {
                    if !ids.is_empty() {
                        live.gateway.answer_with(answer);
                    }
                    live.press();
                    live.release();
                    // However long that took: what comes next was made after the click.
                    (start, start_ns) = began(*t);
                    let stop = newest(live, &ids);
                    ids.insert(words[1], stop);
                }
                "reset" => {
                    let mut later = events[event..].iter();
                    let ended = later.find(|(_, words)| words[0] == "reset_ended");
                    let refused = ended.unwrap().1[1] != "ok";
                    live.gateway.answer_with(match refused {
                        false => answer,
                        true => |op, _| {
                            let refusal = (op == "rearm").then_some("STOP_UNCONFIRMED");
                            (Duration::ZERO, refusal)
                        },
                    });
                    live.clicks(ids!(reset));
                    // The gate refuses at once: the page has its answer before what comes next.
                    if refused {
                        settle(&mut live.panel);
                    }
                    (start, start_ns) = began(*t);
                }
                _ => {}
            }
            seen.push(look(live, event, start, newest_made));
        }
        let sent: std::collections::HashSet<_> = live.stop_ids().into_iter().collect();
        assert_eq!(sent.len(), ids.len(), "Studio stopped the robot by itself");
        seen
    }

    /// Board #366. A report about the last stop was on its way when somebody asked for the next one.
    /// Only the driver's answer to that one confirms it, and a driver that is gone gives none. Nor
    /// does the gateway's answer raise an alarm while the driver lives, before its word or after.
    #[test]
    fn a_late_report_about_the_last_stop_never_confirms_the_next() {
        let scenarios = recorded_scenarios();
        let find = |name: &str| &scenarios.iter().find(|(it, _)| *it == name).unwrap().1;
        let check = |name: &str, answer: crate::test_robot::Answer| {
            let events = find(name);
            let last = |is: &dyn Fn(&[&str]) -> bool| events.iter().rposition(|(_, it)| is(it));
            let asked = last(&|words| words[0] == "asked").unwrap();
            let says_from = |event: usize| {
                let mut rest = events[event..].iter();
                event + rest.position(|(_, words)| words[0] == "state").unwrap()
            };
            // The page knows of its own click at once, of left X from the gate.
            let is_click = events[asked - 1].1[0] == "stop";
            let overtaken = match is_click {
                true => asked - 1,
                false => says_from(asked),
            };
            let answered = last(&|words| words[0] == "answered").filter(|it| *it > asked);
            let seen = played(&mut live(HashMap::new()), events, answer);
            let says = |from: usize, to: usize| {
                let seen = seen
                    .iter()
                    .filter(move |look| (from..to).contains(&look.event));
                seen.map(|look| (look.t, &look.line))
            };
            let mut first = says(0, overtaken);
            assert!(first.any(|(_, line)| *line == confirmed()), "{name}");
            let end = answered.map_or(events.len(), says_from);
            for (t, line) in says(overtaken, end) {
                assert!(!reads_confirmed(line), "{name}, {t}: {line:?}");
                let is_alarm = matches!(line, Some((_, Tone::Alarm)));
                assert!(answered.is_none() || !is_alarm, "{name}, {t}: {line:?}");
            }
            for (t, line) in says(end, events.len()) {
                assert_eq!(*line, confirmed(), "{name}, {t}");
            }
            if answered.is_none() {
                // Its last report came a second before.
                let heard = last(&|words| words.starts_with(&["note", "driver", "heard"]));
                let silent = events[heard.unwrap()].0 + 1000;
                for (t, line) in says(overtaken, end) {
                    let is_silent = *line == says_silent();
                    assert!(!is_silent || t >= silent, "{name}, {t}: {line:?}");
                    assert!(is_silent || t <= silent + 500, "{name}, {t}: {line:?}");
                }
            }
        };
        let never = |op: &str, _: &Value| match op {
            "stop" => (
                Duration::from_secs(1),
                Some("STOP_UNCONFIRMED: robot did not report ESTOPPED"),
            ),
            _ => (Duration::ZERO, None),
        };
        // The driver's word is there 320 ms after the stop.
        let before_it = |op: &str, _: &Value| {
            let delay = 250 * u64::from(op == "stop");
            (Duration::from_millis(delay), None)
        };
        let after_it = |op: &str, _: &Value| {
            let delay = 450 * u64::from(op == "stop");
            (Duration::from_millis(delay), None)
        };
        let cases: [(&str, crate::test_robot::Answer); 8] = [
            ("late_report_then_estop_driver_dead", never),
            ("late_report_then_left_x_driver_dead", never),
            ("late_report_then_two_clicks_driver_dead", never),
            ("late_report_then_estop", before_it),
            ("late_report_then_estop", after_it),
            ("late_report_then_left_x", before_it),
            ("late_report_then_two_clicks", before_it),
            ("late_report_then_two_clicks", after_it),
        ];
        std::thread::scope(|scope| {
            for (name, answer) in cases {
                let check = &check;
                scope.spawn(move || check(name, answer));
            }
        });
    }

    /// The gate rearms only once the driver has got left X too. The page says why Stand / Reset did
    /// nothing, and the next one works.
    #[test]
    fn a_reset_right_after_left_x_is_refused_and_the_next_one_works() {
        let mut scenarios = recorded_scenarios().into_iter();
        let is_it = |(name, _): &(&str, _)| *name == "left_x_just_before_a_reset";
        let (_, events) = scenarios.find(is_it).unwrap();
        unstalled(|| {
            let mut live = live(HashMap::new());
            // As long as the driver's answer takes, to the stop and to the release.
            let seen = played(&mut live, &events, |op, _| {
                let delay = 320 * u64::from(["stop", "rearm"].contains(&op));
                (Duration::from_millis(delay), None)
            });
            let mut is_answered = false;
            let mut lines = Vec::new();
            for (event, (_, words)) in events.iter().enumerate() {
                match words[0] {
                    "asked" => is_answered = false,
                    "answered" => is_answered = true,
                    _ => {}
                }
                // The page knows of it with the next message.
                let is_known = !["asked", "answered", "note"].contains(&words[0]);
                for look in seen.iter().filter(|look| is_known && look.event == event) {
                    let (t, line) = (look.t, &look.line);
                    // However busy the machine.
                    assert!(is_answered || !reads_confirmed(line), "{t}: {line:?}");
                    // Where it stalled, the page may say that the driver is not responding.
                    if look.stalled {
                        continue;
                    }
                    assert!(!matches!(line, Some((_, Tone::Alarm))), "{t}: {line:?}");
                    if lines.last() != Some(line) {
                        lines.push(line.clone());
                    }
                }
            }
            let yes = confirmed;
            let expected = [None, yes(), None, yes(), None, yes(), None];
            // A stall as long as one of them hides it.
            if lines != expected && seen.iter().any(|look| look.stalled) {
                return false;
            }
            assert_eq!(lines, expected);
            let refused = "Emergency stop still active. The robot had not confirmed the stop yet.";
            let is_told = |look: &&Look| look.status.starts_with(refused);
            let told: Vec<_> = seen.iter().filter(is_told).map(|look| look.t).collect();
            assert!(told[0] < 4225, "before the driver's answer: {}", told[0]);
            settle(&mut live.panel);
            assert_eq!(live.panel.model.arp, ArpState::LeaseHeld);
            assert!(!live.panel.control_status.starts_with(refused));
            true
        });
    }

    // P0-c.
    #[test]
    fn the_wall_clock_is_no_evidence() {
        let mut live = live(HashMap::new());
        live.arrives(&Wire::leased());
        let early = Wire::stopped();
        std::thread::sleep(Duration::from_millis(100));
        let stop = live.stops();
        std::thread::sleep(Duration::from_millis(200));
        // Delivered 300 ms after it was made; the clock went back 250 ms in between.
        let wall = |ago: i64| {
            let at = capture_utc_ns() as i64 / 1_000_000 - ago;
            let at = format!("@{}.{:03}", at / 1000, at % 1000);
            let date = std::process::Command::new("date")
                .args(["-u", "-d", &at, "+%FT%T.%3NZ"])
                .output();
            String::from_utf8(date.unwrap().stdout)
                .unwrap()
                .trim()
                .to_owned()
        };
        let says = live.arrives_stamped(&early, &wall(50));
        assert!(!reads_confirmed(&says), "{says:?}");
        // Nor does it say anything against the real answer.
        for ago in [-3_600_000, 0, 3_600_000] {
            let says = live.arrives_stamped(&Wire::stopped().of(&stop), &wall(ago));
            assert_eq!(says, confirmed(), "{ago}");
        }
    }

    // P1.
    #[test]
    fn a_missing_or_wrong_freeze_is_no_null() {
        let mut live = live(HashMap::new());
        assert_eq!(live.arrives(&Wire::idle()), None);
        let stop = live.stops();
        let stopped = || Wire::stopped().of(&stop).set("arm_mode", Value::Null);
        for (freeze, says) in [
            (None, None),
            (Some(json!(false)), None),
            (Some(json!(0)), None),
            (Some(json!("")), None),
            (Some(json!({})), None),
            (Some(Value::Null), confirmed_free()),
            (None, None),
            (Some(json!("confirmed")), confirmed()),
        ] {
            let message = stopped().change("robot.freeze", freeze.clone());
            assert_eq!(live.arrives(&message), says, "{freeze:?}");
        }
    }

    /// `None` takes the field away.
    type Change = (&'static str, Option<Value>);

    fn changed(message: Wire, changes: &[Change]) -> Wire {
        let change = |message: Wire, (path, value): &Change| message.change(path, value.clone());
        changes.iter().fold(message, change)
    }

    #[test]
    fn a_field_that_is_missing_or_wrong_confirms_nothing() {
        let wrong = [
            None,
            Some(json!(false)),
            Some(json!("")),
            Some(json!([])),
            Some(json!({"id": ""})),
            Some(json!({"status": "done"})),
        ];
        let fields = [
            "robot.freeze",
            "robot.fault",
            "robot.recover_prompt",
            "robot.status_age_ms",
            "robot.stop_request",
            "robot.stop_confirmed",
            "robot.sent",
            "arm_mode",
            "mode",
            "mode.pending",
            "mode.granted",
            "handback",
        ];
        let mut cases: Vec<Change> = fields
            .into_iter()
            .flat_map(|field| wrong.iter().map(move |value| (field, value.clone())))
            .collect();
        cases.extend([
            ("arm_mode", Some(json!("unknown"))),
            ("robot.stop_confirmed", Some(Value::Null)),
            ("robot.stop_confirmed", Some(json!("true"))),
            ("robot.stop_confirmed", Some(json!(1))),
            ("robot.status_age_ms", Some(json!("0"))),
            ("robot.status_age_ms", Some(json!(-1))),
            ("robot.sent", Some(Value::Null)),
            ("robot", None),
            ("robot", Some(Value::Null)),
        ]);
        std::thread::scope(|scope| {
            for first in [Wire::leased(), Wire::idle()] {
                let cases = &cases;
                scope.spawn(move || {
                    let frees = first.0["arm_mode"].is_null();
                    let mut live = live(HashMap::new());
                    live.arrives(&first);
                    let stop = live.stops();
                    let stopped = || match frees {
                        true => Wire::stopped()
                            .set("arm_mode", Value::Null)
                            .set("robot.freeze", Value::Null),
                        false => Wire::stopped(),
                    };
                    for (field, value) in cases {
                        let case = format!("{field}: {value:?}, {frees}");
                        let message = stopped().of(&stop).change(field, value.clone());
                        let says = live.arrives(&message);
                        assert!(!reads_confirmed(&says), "{case}: {says:?}");
                    }
                    let free = confirmed_free().filter(|_| frees);
                    let says = live.arrives(&stopped().of(&stop));
                    assert_eq!(says, free.clone().or(confirmed()));
                    // An explicit null is a later stop of a client that gave it no id.
                    assert_eq!(live.arrives(&stopped()), free.or(confirmed()));
                });
            }
        });
    }

    /// What an alarm rests on stays until a message says otherwise. One that leaves it out, or
    /// says it in a way nobody can read, does not.
    #[test]
    fn an_incomplete_message_ends_no_alarm() {
        let cases: [(Change, Vec<Change>); 2] = [
            (
                ("robot.freeze", Some(json!("unconfirmed"))),
                vec![
                    ("robot.freeze", None),
                    ("robot.freeze", Some(json!(""))),
                    ("robot.freeze", Some(json!(false))),
                    ("robot.freeze", Some(json!("failed"))),
                    ("robot.status_age_ms", None),
                    ("robot.status_age_ms", Some(json!("0"))),
                    ("robot.sent", None),
                    ("robot.sent", Some(Value::Null)),
                    ("robot.sent.mono_ns", None),
                    ("robot.sent.boot", Some(json!(7))),
                    ("robot", None),
                ],
            ),
            (
                ("robot.status_age_ms", Some(json!(1500))),
                vec![
                    ("robot.status_age_ms", None),
                    ("robot.status_age_ms", Some(json!(""))),
                    ("robot.status_age_ms", Some(json!(-1))),
                    ("robot.sent", None),
                    ("robot.sent", Some(Value::Null)),
                    ("robot.sent.mono_ns", None),
                    ("robot.sent.mono_ns", Some(json!("1"))),
                    ("robot", None),
                ],
            ),
        ];
        for ((field, raises), incomplete) in cases {
            let mut live = live(HashMap::new());
            live.panel.model.estopped = true;
            live.arrives(&Wire::leased());
            let bad = || Wire::stopped().set("robot.stop_confirmed", false);
            for (missing, value) in incomplete {
                let alarm = live.arrives(&bad().change(field, raises.clone()));
                assert_eq!(alarm.as_ref().unwrap().1, Tone::Alarm, "{alarm:?}");
                let says = live.arrives(&bad().change(missing, value.clone()));
                assert_eq!(says, alarm, "{missing}: {value:?}");
                // A whole one does.
                let says = live.arrives(&Wire::stopped());
                assert_eq!(says, confirmed(), "{missing}: {value:?}");
            }
        }
    }

    /// The gate stops the robot no more, but its driver still has no frozen pose, or the message
    /// doesn't say so.
    #[test]
    fn an_unconfirmed_or_missing_freeze_ends_no_alarm() {
        for freeze in [Some(json!("unconfirmed")), None] {
            let mut live = live(HashMap::new());
            live.arrives(&Wire::leased());
            let fault = || {
                Wire::leased()
                    .set("robot_state", "FAULT")
                    .set("robot.fault", "write_failed")
                    .set("robot.freeze", "unconfirmed")
            };
            // Nobody stopped it yet.
            assert_ne!(live.arrives(&fault()), says(UNCONFIRMED, true));
            let stopped = fault().set("gate_state", "ESTOPPED");
            assert_eq!(live.arrives(&stopped), says(UNCONFIRMED, true));
            let later = fault().change("robot.freeze", freeze.clone());
            assert_eq!(live.arrives(&later), says(UNCONFIRMED, true), "{freeze:?}");
            assert_eq!(live.arrives(&Wire::stopped()), confirmed());
        }
    }

    /// A gate that never says when it made its messages leaves that out of every one.
    #[test]
    fn a_gate_that_dates_no_message_can_end_an_alarm() {
        let changes: [Change; 4] = [
            ("robot.sent", None),
            ("robot.status_age_ms", None),
            ("robot.status_age_ms", Some(json!("0"))),
            ("robot.freeze", Some(json!("failed"))),
        ];
        for (field, value) in changes {
            let mut live = live(HashMap::new());
            live.panel.model.estopped = true;
            live.arrives(&Wire::leased().without("robot.sent"));
            let bad = || {
                Wire::stopped()
                    .set("robot.stop_confirmed", false)
                    .without("robot.sent")
            };
            let says_so = live.arrives(&bad().set("robot.freeze", "unconfirmed"));
            assert_eq!(says_so, says(UNCONFIRMED, true));
            let line = live.arrives(&bad().change(field, value.clone()));
            assert_eq!(line, None, "{field}: {value:?}");
        }
    }

    /// How the gate dates a message, and what that message can prove.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Dated {
        /// Made on this computer, now.
        Here,
        /// Nobody can tell how long it was under way.
        Elsewhere,
        /// Not at all, or wrongly.
        Badly,
        /// It isn't made yet.
        InTheFuture,
    }

    #[test]
    fn what_a_message_proves_depends_on_how_it_is_dated() {
        use Dated::*;
        let boot = || Some(json!(boot_id()));
        let now = || Some(json!(monotonic_ns().unwrap()));
        let sent = |boot: Option<Value>, mono_ns: Option<Value>| {
            let mut sent = json!({});
            let fields = [("boot", boot), ("mono_ns", mono_ns)];
            for (key, value) in fields {
                value.map(|value| sent[key] = value);
            }
            Some(sent)
        };
        type Sent<'a> = Box<dyn Fn() -> Option<Value> + Sync + 'a>;
        let other = "00000000-0000-4000-8000-000000000000";
        let cases: Vec<(Dated, Sent)> = vec![
            (Here, Box::new(|| sent(boot(), now()))),
            (Elsewhere, Box::new(|| sent(Some(json!(other)), now()))),
            (Elsewhere, Box::new(|| sent(Some(Value::Null), now()))),
            (Elsewhere, Box::new(|| sent(None, now()))),
            (Badly, Box::new(|| None)),
            (Badly, Box::new(|| Some(Value::Null))),
            (Badly, Box::new(|| sent(boot(), None))),
            (Badly, Box::new(|| sent(boot(), Some(Value::Null)))),
            (Badly, Box::new(|| sent(boot(), Some(json!("1"))))),
            (Badly, Box::new(|| sent(boot(), Some(json!(-1))))),
            (Badly, Box::new(|| sent(boot(), Some(json!(1.5))))),
            (Badly, Box::new(|| sent(Some(json!("")), now()))),
            (Badly, Box::new(|| sent(Some(json!(7)), now()))),
            (
                InTheFuture,
                Box::new(|| sent(boot(), Some(json!(monotonic_ns().unwrap() + 5_000_000_000)))),
            ),
        ];
        // A message that doesn't count leaves the page with the one before it, or with none: each
        // look comes before the driver could be silent for that one, or the case counts for
        // nothing. A message that counts is made and read at once (`arrives_fresh`).
        let check = |dated: &Dated, sent: &Sent| {
            let case = format!("{dated:?}: {:?}", sent());
            let dated_so = |message: Wire| message.change("robot.sent", sent());
            let send =
                |live: &mut Live, made: &dyn Fn() -> Wire| live.arrives_fresh(|| dated_so(made()));
            let only = |is: bool, says: Option<(String, Tone)>| says.filter(|_| is);
            let counts = matches!(dated, Here | Elsewhere);
            unstalled(|| {
                // Studio's own stop: its id is enough, if the message is dated at all.
                let mut own = live(HashMap::new());
                let shown = Instant::now();
                own.arrives(&Wire::leased());
                let stop = own.stops();
                let says = own.arrives(&dated_so(Wire::stopped().of(&stop)));
                if shown.elapsed() > STALL {
                    return false;
                }
                assert_eq!(says, only(counts, confirmed()), "{case}");
                // A stop that Studio did not send: the time must say it, here after a reset too.
                let mut theirs = live(HashMap::new());
                let connected = Instant::now();
                theirs.panel.model.estopped = true;
                for _ in 0..2 {
                    let says = theirs.arrives(&dated_so(Wire::stopped()));
                    if connected.elapsed() > STALL {
                        return false;
                    }
                    assert_eq!(says, only(*dated == Here, confirmed()), "{case}");
                    theirs.clicks(ids!(reset));
                    settle(&mut theirs.panel);
                    theirs.panel.model.estopped = true;
                }
                // An arm that nothing is known of.
                let mut unknown = live(HashMap::new());
                send(&mut unknown, &Wire::idle);
                assert_eq!(
                    unknown.panel.memory().arm() == Arm::NotHeld,
                    *dated == Here,
                    "{case}"
                );
                // A hand-back seen to be done.
                let mut held = live(HashMap::new());
                held.arrives_fresh(Wire::leased);
                let done = json!({"id": "hb-1", "status": "done", "reason": null});
                send(&mut held, &|| Wire::idle().set("handback", done.clone()));
                assert_eq!(
                    held.panel.memory().arm() == Arm::NotHeld,
                    *dated == Here,
                    "{case}"
                );
                // Row 1.
                // Silent for the driver's age alone, never for the time that the message took.
                let mut silent = live(HashMap::new());
                silent.arrives_fresh(Wire::leased);
                let old = || Wire::leased().set("robot.status_age_ms", 1500);
                assert_eq!(silent.arrives_fresh(old), says_silent(), "{case}");
                let says = send(&mut silent, &Wire::leased);
                assert_eq!(says, only(!counts, says_silent()), "{case}");
                // It spoils nothing for the next one.
                assert_eq!(
                    own.arrives_fresh(|| Wire::stopped().of(&stop)),
                    confirmed(),
                    "{case}"
                );
                assert_eq!(silent.arrives_fresh(Wire::leased), None, "{case}");
                true
            });
        };
        std::thread::scope(|scope| {
            for (dated, sent) in &cases {
                let check = &check;
                scope.spawn(move || check(dated, sent));
            }
        });
    }

    fn says_silent() -> Option<(String, Tone)> {
        says(SILENT, true)
    }

    /// A message that newer ones overtook, or that was made before whatever happened since.
    #[test]
    fn an_old_message_changes_nothing() {
        type Act = fn(&mut Live);
        let reconnects: Act = |live| {
            live.panel.control.take().unwrap().shutdown();
            live.panel.model.arp = ArpState::Connected;
            live.panel.render(&mut live.cx, Instant::now());
            live.clicks(ids!(unlink));
            let link = RecorderLink::from_session(live.session.clone(), "g1-lab-01".into());
            live.panel.recorder = Some(link.unwrap());
            live.panel.render(&mut live.cx, Instant::now());
            live.clicks(ids!(arp_connect));
            settle(&mut live.panel);
            live.panel.model.estopped = true;
        };
        let elsewhere: Act = |live| {
            live.panel.model.arp = ArpState::Disconnected;
            for robot in ["g1-lab-02", "g1-lab-01"] {
                live.panel.render(&mut live.cx, Instant::now());
                live.connects_to(robot);
                wait_for(robot, || {
                    live.panel.poll_io(&mut live.cx, Instant::now());
                    !live.panel.control_busy
                });
                live.panel.model.arp = ArpState::Disconnected;
            }
            live.panel.model.estopped = true;
        };
        let resets: Act = |live| {
            live.clicks(ids!(reset));
            settle(&mut live.panel);
        };
        let acts: [(&str, Act, bool); 4] = [
            ("a newer message came first", |_| (), true),
            ("Disconnect and Connect", reconnects, true),
            ("another robot and back", elsewhere, true),
            ("Stand / Reset", resets, false),
        ];
        std::thread::scope(|scope| {
            for (act, go, newer) in acts {
                scope.spawn(move || {
                    let mut live = live(HashMap::new());
                    live.panel.model.estopped = true;
                    live.arrives(&Wire::leased());
                    let (early, late) = (Wire::stopped(), Wire::stopped());
                    let unfrozen = Wire::stopped()
                        .set("robot.freeze", "unconfirmed")
                        .set("robot.stop_confirmed", false);
                    assert_eq!(live.arrives(&early), confirmed(), "{act}");
                    if newer {
                        live.arrives(&Wire::leased());
                    }
                    go(&mut live);
                    let before = live.now_reads();
                    assert!(!reads_confirmed(&before), "{act}: {before:?}");
                    let stops = live.stop_ids().len();
                    for old in [late, unfrozen] {
                        assert_eq!(live.arrives(&old), before, "{act}");
                        settle(&mut live.panel);
                    }
                    assert_eq!(live.stop_ids().len(), stops, "{act}: Studio followed it");
                    assert_eq!(live.arrives(&Wire::stopped()), confirmed(), "{act}");
                });
            }
        });
    }

    /// Row 1 ends with a driver that reports now, not with one that did when the message was made.
    #[test]
    fn an_old_message_does_not_end_a_silence() {
        // The messages stopped: the newest one is under way for more than two seconds.
        let mut live = live(HashMap::new());
        live.arrives(&Wire::leased());
        let late = Wire::leased();
        std::thread::sleep(Duration::from_millis(2300));
        assert_eq!(live.now_reads(), says_silent());
        assert_eq!(live.arrives(&late), says_silent());
        assert_eq!(live.arrives(&Wire::leased()), None);
        // The driver's age and the time under way add up.
        let late = Wire::leased().set("robot.status_age_ms", 400);
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(live.arrives(&late), says_silent());
        // A newer one says that the driver is silent.
        let healthy = Wire::leased();
        let silent = Wire::leased().set("robot.status_age_ms", 1200);
        assert_eq!(live.arrives(&silent), says_silent());
        assert_eq!(live.arrives(&healthy), says_silent());
        assert_eq!(live.arrives(&Wire::leased()), None);
    }

    /// The first message after Connect is no reason for an alarm either, if it is old.
    #[test]
    fn an_old_message_raises_no_silence() {
        let late = Wire::leased();
        std::thread::sleep(Duration::from_millis(2100));
        let mut live = live(HashMap::new());
        assert_eq!(live.arrives(&late), None);
        assert_eq!(live.arrives(&Wire::leased()), None);
    }

    /// The gate repeats its last hand-back in every message.
    #[test]
    fn a_hand_back_from_before_an_enable_frees_no_arm() {
        let done = |id: &str| json!({"id": id, "status": "done", "reason": null});
        let granted = || {
            Wire::leased()
                .set("gate_state", "TELEOP")
                .set("robot_state", "RUNNING")
                .set("mode.granted", "m-1")
                .set("handback", done("hb-1"))
        };
        // Before the Enable is granted, and after.
        for is_granted in [false, true] {
            let mut live = live(pending_enable_replies());
            live.arrives(&Wire::leased());
            let late = Wire::idle().set("handback", done("hb-1"));
            enable_pending(&mut live);
            if is_granted {
                live.arrives(&granted());
                settle(&mut live.panel);
            }
            live.arrives(&late);
            assert_eq!(live.panel.memory().arm(), Arm::Held, "{is_granted}");
            // The same hand-back in a later message says nothing new.
            live.arrives(&Wire::idle().set("handback", done("hb-1")));
            assert_eq!(live.panel.memory().arm(), Arm::Held, "{is_granted}");
            // One that is done after it does.
            live.arrives(&Wire::idle().set("handback", done("hb-2")));
            assert_eq!(live.panel.memory().arm(), Arm::NotHeld, "{is_granted}");
        }
        // The same for the first report of an arm that nothing is known of.
        let mut live = live(pending_enable_replies());
        let late = Wire::idle();
        enable_pending(&mut live);
        live.arrives(&late);
        assert_eq!(live.panel.memory().arm(), Arm::Held);
    }

    /// Two stops that Studio did not send, or not last.
    #[test]
    fn another_clients_stop_counts_if_it_came_after_studios() {
        let mut live = live(HashMap::new());
        live.arrives(&Wire::leased());
        let stop = live.stops();
        // Nothing says yet that the gate has Studio's stop.
        assert_eq!(live.arrives(&Wire::stopped().of("theirs")), None);
        assert_eq!(live.arrives(&Wire::stopped()), None);
        let waits = |message: Wire| message.set("robot.stop_confirmed", false);
        assert_eq!(live.arrives(&waits(Wire::stopped().of(&stop))), None);
        // Now it does. The next one is newer, and the robot confirmed that.
        assert_eq!(live.arrives(&waits(Wire::stopped().of("theirs"))), None);
        assert_eq!(live.arrives(&Wire::stopped().of("theirs")), confirmed());
        // Also if Studio's and theirs come before the page looks again.
        let stop = live.stops();
        assert_eq!(live.arrives(&Wire::stopped().of("theirs")), None);
        let topic = robot_state_topic("g1-lab-01");
        for of in [stop.as_str(), "theirs too"] {
            use zenoh::Wait;
            let message = waits(Wire::stopped().of(of)).payload("");
            live.session.put(&topic, message).wait().unwrap();
        }
        assert_eq!(live.arrives(&Wire::stopped().of("theirs too")), confirmed());
        // Nobody can tell when a message from another computer was made.
        let there = |of: &str| Wire::stopped().of(of).set("robot.sent.boot", "another");
        assert_eq!(live.arrives(&there("theirs too")), None);
        assert_eq!(live.arrives(&there(&stop)), confirmed());
    }

    #[test]
    fn left_x_after_a_confirmed_stop_waits_for_the_driver_again() {
        let mut live = live(HashMap::new());
        live.arrives(&Wire::leased());
        let stop = live.stops();
        let stopped = || Wire::stopped().of(&stop);
        assert_eq!(live.arrives(&stopped()), confirmed());
        // The driver lives, and answers this one too.
        let asked = || stopped().set("robot.stop_confirmed", false);
        assert_eq!(live.arrives(&asked().set("robot.status_age_ms", 150)), None);
        assert_eq!(live.arrives(&stopped()), confirmed());
        // The driver is dead.
        for age in [300, 800] {
            let says = live.arrives(&asked().set("robot.status_age_ms", age));
            assert_eq!(says, None);
        }
        let says = live.arrives(&asked().set("robot.status_age_ms", 1001));
        assert_eq!(says, says_silent());
    }

    #[test]
    fn a_restarted_gate_confirms_only_what_it_saw() {
        unstalled(|| {
            let mut live = live(HashMap::new());
            live.arrives_fresh(Wire::leased);
            let stop = live.stops();
            // It knows of no stop, and has not heard of the driver: silent for that alone, read
            // before the driver could be silent for the message before it.
            let fresh = || Wire::idle().set("gate_state", "IDLE");
            let started = || {
                fresh()
                    .set("robot_state", Value::Null)
                    .set("robot.status_age_ms", Value::Null)
            };
            let shown = Instant::now();
            let stopped = live.arrives(&Wire::stopped().of(&stop));
            let restarted = live.arrives(&started());
            if shown.elapsed() > STALL {
                return false;
            }
            assert_eq!(stopped, confirmed());
            assert_eq!(restarted, says_silent());
            assert_eq!(live.arrives_fresh(fresh), None);
            // Left X stops it later. A stop that only the one before it got is confirmed by
            // nobody: read at once after the click, or the run counts for nothing.
            let shown = Instant::now();
            let left_x = live.arrives(&Wire::stopped());
            live.gateway.answer_with(gate_never_confirms);
            let lost = live.stops();
            let clicked = live.now_reads();
            if shown.elapsed() > STALL {
                return false;
            }
            assert_eq!(left_x, confirmed());
            assert_eq!(clicked, says(UNCONFIRMED, true));
            assert_eq!(live.arrives_fresh(Wire::stopped), says(UNCONFIRMED, true));
            assert_eq!(
                live.arrives_fresh(|| Wire::stopped().of(&lost)),
                confirmed()
            );
            true
        });
    }

    #[test]
    fn a_confirming_click_is_confirmed_by_its_second_stop() {
        let mut live = live(HashMap::new());
        let fault = || {
            Wire::stopped()
                .set("robot_state", "FAULT")
                .set("robot.fault", "telemetry_lost")
                .set("robot.freeze", "unconfirmed")
                .set("robot.recoverable", true)
                .set("robot.stop_confirmed", false)
                .set("robot.recover_prompt", json!({"id": "prompt-1"}))
        };
        live.arrives(&Wire::leased());
        live.panel.model.estopped = true;
        live.arrives(&fault());
        live.stops();
        let mut stops = live.stop_ids();
        stops.dedup();
        assert_eq!(stops.len(), 2, "{stops:?}");
        let says = live.arrives(&Wire::stopped().of(&stops[0]));
        assert!(!reads_confirmed(&says), "{says:?}");
        assert_eq!(live.arrives(&Wire::stopped().of(&stops[1])), confirmed());
    }

    /// E-Stop is pressed again while the confirming stop still waits. That one goes out last, so the
    /// gate names it from then on, and Studio may have missed every message that named the press.
    #[test]
    fn a_press_while_a_confirming_stop_waits_leaves_that_one_the_newest() {
        let check = |hears_the_press: bool, boot: String| {
            let case = format!("hears the press: {hears_the_press}, boot {boot}");
            let mut live = live(HashMap::new());
            live.arrives(&Wire::leased());
            let fault = Wire::stopped()
                .set("gate_state", "LEASED")
                .set("robot_state", "FAULT")
                .set("robot.fault", "telemetry_lost")
                .set("robot.recoverable", true)
                .set("robot.stop_confirmed", false)
                .set("robot.recover_prompt", json!({"id": "prompt-1"}));
            live.arrives(&fault);
            live.draw();
            // Long enough for the rest to be asked for while the first stop runs.
            live.gateway.answer_with(|op, _| {
                let delay = 600 * u64::from(op == "stop");
                (Duration::from_millis(delay), None)
            });
            live.press();
            live.release();
            live.draw();
            live.press();
            live.window.mouse_up(&mut live.cx, &mut live.panel, true);
            settle(&mut live.panel);
            let prompts = live.gateway.params("stop");
            assert_eq!(prompts.last().unwrap()["recover_prompt"], "prompt-1");
            let last = live.gateway.stops.lock().unwrap().last().unwrap().1.clone();
            let ids = live.stop_ids();
            let pressed = ids.iter().rfind(|id| **id != last).unwrap();
            assert!(ids[0] != *pressed && ids[0] != last, "{case}: {ids:?}");
            let says = |live: &mut Live, stop: &str, confirmed: bool| {
                let message = Wire::stopped().of(stop).set("robot.sent.boot", &*boot);
                live.arrives(&message.set("robot.stop_confirmed", confirmed))
            };
            if hears_the_press {
                assert_eq!(says(&mut live, pressed, false), None, "{case}");
                assert_eq!(says(&mut live, pressed, true), None, "{case}");
            }
            assert_eq!(says(&mut live, &last, false), None, "{case}");
            assert_eq!(says(&mut live, &last, true), confirmed(), "{case}");
        };
        std::thread::scope(|scope| {
            for hears_the_press in [false, true] {
                for boot in [boot_id(), "another".into()] {
                    let check = &check;
                    scope.spawn(move || check(hears_the_press, boot));
                }
            }
        });
    }

    /// One click, one id: in the robot's override, sent at once and again by the worker, and in
    /// the gateway's stop.
    #[test]
    fn every_request_of_a_stop_carries_the_id_made_at_the_click() {
        let mut live = live(HashMap::new());
        live.arrives(&Wire::leased());
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..3 {
            live.stops();
            let ids = live.stop_ids().split_off(3 * seen.len());
            assert_eq!(ids.len(), 3, "{ids:?}");
            assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
            assert!(!ids[0].is_empty() && !seen.contains(&ids[0]), "{ids:?}");
            seen.push(ids[0].clone());
        }
        // Over Zenoh alone. Only the robot's own report can confirm that one, by its id.
        live.panel.control.take().unwrap().shutdown();
        live.panel.model.arp = ArpState::Disconnected;
        let before = live.stop_ids().len();
        live.draw();
        live.press();
        live.release();
        wait_for("the stop", || live.stop_ids().len() > before);
        let stop = live.stop_ids().pop().unwrap();
        assert!(!seen.contains(&stop));
        assert_eq!(
            live.arrives(&Wire::stopped().of(&seen[2])),
            says(UNCONFIRMED, true)
        );
        assert_eq!(live.arrives(&Wire::stopped().of(&stop)), confirmed());
    }

    /// Nobody clicked: the worker stops the robot by itself. What confirms an earlier stop doesn't
    /// confirm that one.
    #[test]
    fn a_stop_that_the_worker_makes_is_the_newest_one_too() {
        let refused = json!({"refused": "SAFETY_VETO", "msg": "estop"});
        let no_beats = HashMap::from([("robot.heartbeat", refused)]);
        type Cause = fn(&mut Live);
        let causes: [(&str, HashMap<&'static str, Value>, Cause); 3] = [
            // It reads the gateway's epoch with a stop, and fails.
            ("Stand / Reset", HashMap::new(), |live| {
                live.gateway.answer_with(gate_never_confirms);
                live.stops();
                let before = live.stop_ids();
                live.arrives(&Wire::stopped().of(before.last().unwrap()));
                live.clicks(ids!(reset));
                settle(&mut live.panel);
            }),
            ("the lease is lost", HashMap::new(), |live| {
                live.gateway.answer_with(|op, _| {
                    let refusal = (op == "heartbeat").then_some("SESSION_EXPIRED");
                    (Duration::ZERO, refusal)
                });
            }),
            ("the robot's heartbeat fails", no_beats, |live| {
                let mode = TeleopMode::Named("arm_sdk".into());
                let enable = live.panel.control_request(ControlAction::Enable(mode));
                enable.unwrap();
            }),
        ];
        for (cause, replies, go) in causes {
            let mut live = live(replies);
            live.arrives(&Wire::leased());
            let before = live.stop_ids();
            go(&mut live);
            wait_for(cause, || {
                live.now_reads();
                live.stop_ids().len() > before.len() && !live.panel.control_busy
            });
            std::thread::sleep(Duration::from_millis(100));
            let stop = live.stop_ids().pop().unwrap();
            let earlier = match live.stop_ids().iter().rfind(|id| **id != stop) {
                Some(id) => id.clone(),
                None => "an earlier one".into(),
            };
            for _ in 0..2 {
                let says = live.arrives(&Wire::stopped().of(&earlier));
                assert!(!reads_confirmed(&says), "{cause}: {says:?}");
            }
            let says = live.arrives(&Wire::stopped().of(&stop));
            assert_eq!(says, confirmed(), "{cause}");
        }
    }

    /// The gate can name the worker's stop before the worker tells the page about it.
    #[test]
    fn a_stop_that_the_gate_named_before_the_page_knew_it_counts_as_named() {
        for is_early in [false, true] {
            let mut live = live(HashMap::new());
            live.arrives(&Wire::leased());
            live.gateway.answer_with(|op, _| {
                let is_stop = op == "stop";
                let refusal = is_stop.then_some("STOP_UNCONFIRMED: robot did not report ESTOPPED");
                (Duration::from_millis(800 * u64::from(is_stop)), refusal)
            });
            let stop = live.stops();
            assert_eq!(live.arrives(&Wire::stopped().of(&stop)), confirmed());
            assert_eq!(live.arrives(&Wire::stopped().of("theirs")), confirmed());
            let before = live.stop_ids().len();
            live.clicks(ids!(reset));
            wait_for("its stop", || live.stop_ids().len() > before);
            let reset = live.stop_ids().pop().unwrap();
            assert_ne!(reset, stop);
            let named = || {
                let message = Wire::stopped().of(&reset);
                message.set("robot.stop_confirmed", false)
            };
            if is_early {
                assert!(live.panel.control_busy);
                assert_eq!(live.arrives(&named()), None);
                assert!(live.panel.control_busy, "the page knows it already");
            }
            settle(&mut live.panel);
            if !is_early {
                // The gate named only others, all from before it.
                for of in [&stop, "theirs"] {
                    assert_eq!(live.arrives(&Wire::stopped().of(of)), None, "{of}");
                }
                assert_eq!(live.arrives(&Wire::stopped()), None);
                assert_eq!(live.arrives(&named()), None);
            }
            let says = live.arrives(&Wire::stopped().of("theirs too"));
            assert_eq!(says, confirmed(), "{is_early}");
            // What it named before the next click is not from after that.
            live.stops();
            for of in [&stop, &reset, "theirs", "theirs too"] {
                let says = live.arrives(&Wire::stopped().of(of));
                assert!(!reads_confirmed(&says), "{of}: {says:?}");
            }
        }
    }

    /// The second click comes just when the worker has taken the first stop. What comes of that one
    /// answers only the first one.
    #[test]
    fn a_click_as_the_worker_takes_a_stop_is_the_newest_one() {
        for heartbeat_fails in [false, true] {
            let refused = json!({"refused": "SAFETY_VETO", "msg": "estop"});
            let replies = heartbeat_fails.then_some(("robot.heartbeat", refused));
            let mut live = live(replies.into_iter().collect());
            live.arrives(&Wire::leased());
            live.draw();
            live.gateway.answer_with(|op, _| {
                let delay = 600 * u64::from(op == "stop");
                (Duration::from_millis(delay), None)
            });
            let (ids, go_on) = live.panel.control.as_ref().unwrap().pause_at_stops();
            if heartbeat_fails {
                let mode = TeleopMode::Named("arm_sdk".into());
                let enable = live.panel.control_request(ControlAction::Enable(mode));
                enable.unwrap();
            } else {
                live.press();
                live.release();
            }
            let first = ids.recv_timeout(Duration::from_secs(3)).unwrap();
            live.now_reads();
            let case = format!("the first one is the heartbeat's: {heartbeat_fails}");
            let says = live.arrives(&Wire::stopped().of(&first));
            assert!(reads_confirmed(&says), "{case}: {says:?}");
            live.press();
            live.release();
            drop(go_on);
            let clicked = Instant::now();
            while live.panel.control_busy || clicked.elapsed() < Duration::from_millis(1500) {
                let says = live.arrives(&Wire::stopped().of(&first));
                assert!(!reads_confirmed(&says), "{case}: {says:?}");
            }
            let second = ids.try_recv().unwrap();
            assert_ne!(first, second);
            let says = live.arrives(&Wire::stopped().of(&second));
            assert_eq!(says, confirmed(), "{case}");
        }
    }

    /// The page was hidden, or Zenoh was slow: too old to say how the robot is. But its driver has
    /// taken the arm.
    #[test]
    fn a_very_old_message_still_says_that_the_arm_was_taken() {
        for frees in [false, true] {
            let mut live = live(HashMap::new());
            live.arrives(&Wire::idle());
            assert_eq!(live.panel.memory().arm(), Arm::NotHeld);
            let mut late = Wire::leased();
            if frees {
                late = late.set("arm_mode", Value::Null);
            }
            std::thread::sleep(Duration::from_millis(2100));
            assert_eq!(
                live.arrives(&late),
                says(SILENT_FREE, true).filter(|_| frees).or(says_silent())
            );
            let arm = if frees { Arm::NotHeld } else { Arm::Held };
            assert_eq!(live.panel.memory().arm(), arm);
        }
    }

    /// The gateway's answer can overtake the robot's message, but not stand in for it.
    #[test]
    fn a_confirming_click_waits_for_the_robots_next_word_and_no_longer() {
        let fault = || {
            Wire::stopped()
                .set("robot_state", "FAULT")
                .set("robot.fault", "telemetry_lost")
                .set("robot.freeze", "unconfirmed")
                .set("robot.recoverable", true)
                .set("robot.stop_confirmed", false)
                .set("robot.recover_prompt", json!({"id": "prompt-1"}))
        };
        // The click, read at once after the robot's message, or again on a new page.
        let clicked = || {
            let mut clicked = None;
            unstalled(|| {
                let mut live = live(HashMap::new());
                live.arrives_fresh(Wire::leased);
                let shown = Instant::now();
                live.arrives(
                    &fault()
                        .set("gate_state", "LEASED")
                        .set("robot.freeze", "confirmed"),
                );
                let stop = live.stops();
                let answered = live.now_reads();
                if shown.elapsed() > STALL {
                    return false;
                }
                assert_eq!(answered, None, "answered");
                clicked = Some((live, stop));
                true
            });
            clicked.unwrap()
        };
        // It is confirmed.
        let (mut live, stop) = clicked();
        assert_eq!(
            live.arrives_fresh(|| Wire::stopped().of(&stop)),
            confirmed()
        );
        // It is not, after all.
        let (mut live, stop) = clicked();
        assert_eq!(
            live.arrives_fresh(|| fault().of(&stop)),
            says(UNCONFIRMED, true)
        );
        // Nor later, and Studio drops the message that says so. Each look comes before the
        // driver could be silent, or the run counts for nothing.
        unstalled(|| {
            let (mut live, stop) = clicked();
            let shown = Instant::now();
            let mut seen = vec![live.arrives(&Wire::stopped().of(&stop))];
            seen.push(live.arrives(&fault().of(&stop)));
            live.clicks(ids!(unlink));
            for look in 0..3 {
                std::thread::sleep(Duration::from_millis(100 * u64::from(look > 0)));
                seen.push(live.now_reads());
            }
            if shown.elapsed() > STALL {
                return false;
            }
            assert_eq!(seen[0], confirmed());
            assert_eq!(seen[1..], vec![says(UNCONFIRMED, true); 4]);
            true
        });
        // Nothing comes any more.
        let (mut live, _) = clicked();
        std::thread::sleep(ROBOT_STATE_FRESH);
        assert_eq!(live.now_reads(), says_silent());
    }

    // ---- other robots, and the layout ----

    /// The simulated G1 with hands and B601: `robot.state` without `robot`.
    #[test]
    fn a_robot_without_the_drivers_report_looks_as_before() {
        let mut live = live(HashMap::new());
        live.panel.model.capabilities = Some(generic_caps());
        live.gateway.answer_with(gate_never_confirms);
        let legacy = |state: RobotStateMsg| RobotStateMsg {
            robot: None,
            arm_mode: Said::Null,
            mode: GateMode::default(),
            ..state
        };
        live.panel.model.arp = ArpState::TeleopEnabled;
        live.panel.control_status = "unitree_g1_23dof_dex1 · Teleop enabled".into();
        live.show(legacy(lost_teleop()));
        assert_eq!(
            text(&live.cx, &live.panel, ids!(control_status)),
            "unitree_g1_23dof_dex1 · Teleop enabled"
        );
        let estop = |live: &Live| live.rect(ids!(estop_bar));
        live.draw();
        let bar = estop(&live);
        live.click();
        for state in [teleop(), latched(Some("unconfirmed")), latched_in_fault()] {
            for later in [0, 60_000] {
                let now = Instant::now();
                live.panel
                    .apply_robot_state(&mut live.cx, legacy(state.clone()), now);
                let later = now + Duration::from_millis(later);
                live.panel.render(&mut live.cx, later);
                assert_eq!(line(&mut live.cx, &live.panel), None);
                assert_eq!(hint(&live.cx, &live.panel), None);
                live.draw();
                assert_eq!(estop(&live), bar);
            }
        }
    }

    /// Where each row of a drawn label is.
    fn rows_of(live: &Live, path: &[LiveId]) -> Vec<Rect> {
        let mut node = a11y_tree::Node::default();
        let widget = live.panel.root.widget(&live.cx, path);
        if let Some(label) = widget.borrow::<Label>() {
            label.semantics(&live.cx, &mut node);
        }
        if let Some(input) = widget.borrow::<TextInput>() {
            input.semantics(&live.cx, &mut node);
        }
        let lines = node.text.unwrap().lines;
        assert!(!lines.is_empty());
        lines
            .iter()
            .map(|line| Rect {
                pos: dvec2(line.rect.x.into(), line.rect.y.into()),
                size: dvec2(line.rect.w.into(), line.rect.h.into()),
            })
            .collect()
    }

    /// 1024x768 with the widest sidebar, and narrower: E-Stop stays where it is, and every text
    /// is whole, in the page, and over nothing else.
    #[test]
    fn every_text_fits_beside_estop_in_a_small_window() {
        let alone = {
            let (cx, panel, _) = offline();
            panel.root.button(&cx, ids!(estop)).area().rect(&cx)
        };
        // The hint and a red text below it.
        let worst = latched_in_fault();
        let mut latched_out_of_mode = worst.clone();
        report(&mut latched_out_of_mode).fault = named("fsm_left_allowlist:801");
        let mut lost = lost_teleop();
        lost.arm_mode = Said::Null;
        // Nothing says who carries the arm: no fresh report, or an Enable that is starting.
        let mut unknown = latched(Some("unconfirmed"));
        unknown.arm_mode = Said::Null;
        unknown.mode.pending = named("m-9");
        for size in [SMALL, dvec2(480.0, 320.0)] {
            let mut live = live(HashMap::new());
            live.window.size = size;
            live.panel.teleop_mode_id = Some("m-1".into());
            live.panel.model.estopped = true;
            // As long as a reason gets: 120 characters.
            let reasons = ["x".repeat(120), "位".repeat(120), "word ".repeat(60)];
            let lost_because = reasons.map(|reason| (lost.clone(), Some(reason)));
            let states = [
                aged(teleop(), 5000),
                latched(Some("unconfirmed")),
                in_fault(&"x".repeat(300), None),
                in_fault(&"word ".repeat(60), None),
                in_fault("fsm_left_allowlist:801", None),
                in_fault("fsm_left_allowlist:801", Some("prompt-1")),
                latched_out_of_mode.clone(),
                worst.clone(),
                aged(lost.clone(), 5000),
                unknown.clone(),
                lost.clone(),
                latched(Some("confirmed")),
                nothing_frozen(),
            ]
            .map(|state| (state, None));
            for (state, reason) in states.into_iter().chain(lost_because) {
                live.panel.memories.clear();
                let is_stopped = [latched(Some("confirmed")), nothing_frozen()].contains(&state);
                live.panel.model.arp = if is_stopped {
                    ArpState::Estopped
                } else {
                    ArpState::TeleopEnabled
                };
                live.panel.mode_lost = reason.as_ref().map(|reason| ModeLost {
                    mode_id: "m-1".into(),
                    reason: Some(reason.clone()),
                });
                for language in [Language::English, Language::Chinese] {
                    live.panel.language = language;
                    live.show(state.clone());
                    live.draw();
                    let case = format!("{size:?} {language:?} {state:?}");
                    assert_eq!(live.rect(ids!(estop)), alone, "{case}");
                    let line = line(&mut live.cx, &live.panel);
                    assert_eq!(
                        line.as_ref().is_some_and(|(_, tone)| *tone == Tone::Detail),
                        is_stopped,
                        "{case}"
                    );
                    if let Some(reason) = reason.as_deref().and_then(plain_text) {
                        assert_eq!(reason.chars().count(), 120);
                        let (text, _) = line.as_ref().unwrap();
                        assert!(text.contains(&reason), "{case}");
                    }
                    let hint = hint(&live.cx, &live.panel);
                    let mut shown: Vec<&[LiveId]> = Vec::new();
                    shown.extend(
                        hint.is_some()
                            .then_some(ids!(recover_hint_text) as &[LiveId]),
                    );
                    shown.extend(line.is_some().then_some(ids!(safety_line) as &[LiveId]));
                    assert!(!shown.is_empty(), "{case}");
                    let page = Rect {
                        pos: Vec2d::default(),
                        size,
                    };
                    let bar = live.rect(ids!(estop_bar));
                    if hint.is_some() {
                        // The line below it comes and goes without moving it.
                        let with_line = live.rect(ids!(recover_hint_text));
                        let mut recovering = state.clone();
                        recovering.gate_state = GateState::Leased;
                        // Else the alarm of the message before stays.
                        live.panel.memories.clear();
                        live.show(recovering);
                        live.draw();
                        assert!(!visible(&live.cx, &live.panel, ids!(safety_line)));
                        assert_eq!(live.rect(ids!(recover_hint_text)), with_line, "{case}");
                        live.show(state.clone());
                        live.draw();
                    }
                    let mut above = 0.0;
                    for path in shown {
                        assert!(live.in_view(path), "{case}");
                        let rows = rows_of(&live, path);
                        // Nothing is cut off: the last row ends with the text.
                        let last = rows.last().unwrap();
                        let end = last.pos + dvec2(last.size.x - 0.1, last.size.y * 0.5);
                        let label = live.panel.root.widget(&live.cx, path);
                        assert_eq!(
                            label.selection_point_to_char_index(&live.cx, end),
                            Some(label.text().len()),
                            "{case}"
                        );
                        for row in rows {
                            assert!(
                                page.contains(row.pos) && page.contains(row.pos + row.size),
                                "{case}: {row:?}"
                            );
                            assert!(bar.contains(row.pos + row.size), "{case}: {row:?}");
                            assert!(!row.intersects(alone), "{case}: {row:?}");
                            assert!(row.pos.y >= above, "{case}: the rows overlap");
                            above = row.pos.y + row.size.y * 0.5;
                        }
                    }
                }
            }
        }
    }

    // ---- the stop on Grip release ----

    const RELEASE_ON: &str = "Release stop: on";
    const RELEASE_ON_ZH: &str = "松开即停：开";
    const RELEASE_OFF: &str = "Release stop: OFF — current procedure";
    const RELEASE_OFF_ZH: &str = "松开即停：关——照现行规程";

    /// `state` with the gate's verdict on the stop on Grip release, and why it is pending.
    fn releasing(mut state: RobotStateMsg, stop: Said, reason: Said) -> RobotStateMsg {
        state.mode.release_stop = stop;
        state.mode.release_mode_reason = reason;
        state
    }

    /// The line under the safety line as shown: its text, and whose colour it has.
    fn release_line(cx: &mut Cx, panel: &OrchestrationPanel) -> Option<(String, Tone)> {
        let path = ids!(release_stop_line);
        let mut lit = |what| self::lit(cx, panel, path, what);
        let tone = match (lit(live_id!(alarm)), lit(live_id!(plain))) {
            (true, false) => Tone::Alarm,
            (false, false) => Tone::Warning,
            (false, true) => Tone::Detail,
            (true, true) => panic!("two colours"),
        };
        visible(cx, panel, path).then(|| (text(cx, panel, path), tone))
    }

    fn off(language: Language) -> Option<(String, Tone)> {
        let text = said(language, RELEASE_OFF, RELEASE_OFF_ZH);
        Some((text.into(), Tone::Warning))
    }

    /// `following`, on a page that watches the robot, as one connected to it does.
    fn watching(now: Instant) -> (Cx, OrchestrationPanel) {
        let (cx, mut panel) = following(now);
        panel.watched_robot = "g1-lab-01".into();
        (cx, panel)
    }

    /// Review Focus 1. The line says `on` only while the gate's newest message is fresh and says
    /// `on`; anything else, and a message that got old, is OFF.
    #[test]
    fn release_stop_line_is_off_unless_fresh_on() {
        let now = Instant::now();
        let (mut cx, mut panel) = watching(now);
        // The message arrives `now` if there is one; the page is drawn `at`.
        let mut shown = |panel: &mut OrchestrationPanel,
                         state: Option<RobotStateMsg>,
                         at: Instant,
                         language: Language| {
            panel.language = language;
            if let Some(state) = state {
                panel.apply_robot_state(&mut cx, state, now);
            }
            panel.render(&mut cx, at);
            release_line(&mut cx, panel)
        };
        let on = || releasing(teleop(), named("on"), Said::Null);
        let shown_on = |language| {
            Some((
                said(language, RELEASE_ON, RELEASE_ON_ZH).to_owned(),
                Tone::Detail,
            ))
        };
        for language in [Language::English, Language::Chinese] {
            assert_eq!(
                shown(&mut panel, Some(on()), now, language),
                shown_on(language),
                "{language:?}"
            );
            let fresh = now + ROBOT_STATE_FRESH - Duration::from_millis(1);
            assert_eq!(
                shown(&mut panel, None, fresh, language),
                shown_on(language),
                "{language:?}"
            );
            // The same message, too old to say how the robot is.
            assert_eq!(
                shown(&mut panel, None, now + ROBOT_STATE_FRESH, language),
                off(language)
            );
            assert_eq!(
                shown(&mut panel, None, now + 60 * ROBOT_STATE_FRESH, language),
                off(language)
            );
        }
        let pending = |reason: &str| {
            Some((
                format!("Release stop: OFF (pending: {reason})"),
                Tone::Warning,
            ))
        };
        let long = "x".repeat(300);
        for (stop, reason, english) in [
            // The gate's other verdicts, with or without a reason.
            (
                named("legacy"),
                named("no_clutch_keys"),
                off(Language::English),
            ),
            (named("legacy"), Said::Null, off(Language::English)),
            (named("unsupported"), Said::Null, off(Language::English)),
            (Said::Null, Said::Null, off(Language::English)),
            // A gate before the stop on release, or nothing readable.
            (Said::Unknown, Said::Unknown, off(Language::English)),
            (
                Said::Unknown,
                named("partial_clutch_keys"),
                off(Language::English),
            ),
            (named("ON"), Said::Null, off(Language::English)),
            (named("on "), Said::Null, off(Language::English)),
            // Only a pending verdict says why.
            (
                Said::Null,
                named("partial_clutch_keys"),
                pending("partial_clutch_keys"),
            ),
            (
                Said::Null,
                named("malformed\u{202e}\u{200b}\n\u{1b}"),
                pending("malformed"),
            ),
            (Said::Null, named("\u{200b}\u{0}\n"), off(Language::English)),
            // R53. Shortened to 32 characters, the last an ellipsis; a 32 one is whole.
            (
                Said::Null,
                named(&long),
                pending(&format!("{}\u{2026}", "x".repeat(31))),
            ),
            (
                Said::Null,
                named(&"位".repeat(32)),
                pending(&"位".repeat(32)),
            ),
            (
                Said::Null,
                named(&"位".repeat(33)),
                pending(&format!("{}\u{2026}", "位".repeat(31))),
            ),
        ] {
            let state = releasing(teleop(), stop.clone(), reason.clone());
            let case = format!("{stop:?} {reason:?}");
            assert_eq!(
                shown(&mut panel, Some(state.clone()), now, Language::English),
                english,
                "{case}"
            );
            // The same verdict in the Chinese UI, the reason as the gate gave it.
            let chinese = english.clone().map(|(text, tone)| {
                match text.strip_prefix("Release stop: OFF (pending: ") {
                    Some(rest) => {
                        let reason = rest.strip_suffix(')').unwrap();
                        (format!("松开即停：关（待定：{reason}）"), tone)
                    }
                    None if text == RELEASE_OFF => off(Language::Chinese).unwrap(),
                    None => (text, tone),
                }
            });
            assert_eq!(
                shown(&mut panel, Some(state.clone()), now, Language::Chinese),
                chinese,
                "{case}"
            );
            // Whatever it says while fresh, it is OFF once old.
            let later = now + ROBOT_STATE_FRESH;
            assert_eq!(
                shown(&mut panel, None, later, Language::English),
                off(Language::English),
                "{case}"
            );
            assert_eq!(
                shown(&mut panel, None, later, Language::Chinese),
                off(Language::Chinese),
                "{case}"
            );
            // A fresh `on` after it is on again.
            assert_eq!(
                shown(&mut panel, Some(on()), now, Language::English),
                shown_on(Language::English),
                "{case}"
            );
        }
        // The same rule on its own: no fresh message is no fresh `on`.
        for language in [Language::English, Language::Chinese] {
            let (text, _) = off(language).unwrap();
            assert_eq!(release_stop_text(None, language), text);
            assert_eq!(
                release_stop_text(Some(&on()), language),
                said(language, RELEASE_ON, RELEASE_ON_ZH)
            );
        }
        // R51. Another robot, before its gate says anything: OFF, not silence.
        panel.watch("g1-lab-02".into(), now);
        for language in [Language::English, Language::Chinese] {
            assert_eq!(shown(&mut panel, None, now, language), off(language));
        }
        // A page that watches no robot at all has no line.
        let (mut cx, mut idle) = panel_fixture(now);
        assert!(idle.watched_robot.is_empty());
        idle.render(&mut cx, now);
        assert_eq!(release_line(&mut cx, &idle), None);
    }

    /// #398 P1-1. The Isaac gate has no `robot` block, and its `on` counts like the RNC/1 gate's:
    /// the same `mode` gives the same line.
    #[test]
    fn release_stop_line_rule_is_the_same_for_both_gates() {
        let now = Instant::now();
        let (mut cx, mut panel) = watching(now);
        let message = |payload: Value| {
            let envelope = json!({
                "stream": "robot.state", "schema": "robot.state.v1", "seq": 1,
                "payload": payload,
            });
            parse_robot_state(&serde_json::to_vec(&envelope).unwrap()).unwrap()
        };
        for (stop, reason) in [
            (json!("on"), Value::Null),
            (json!("on"), json!("no_clutch_keys")),
            (json!("legacy"), json!("no_forward_gen")),
            (json!("unsupported"), Value::Null),
            (Value::Null, json!("malformed")),
            (Value::Null, Value::Null),
            (json!(1), Value::Null),
        ] {
            let release = json!({
                "release_stop": stop, "release_mode_reason": reason, "release_arms": [null, null],
            });
            let mut rnc1 = release.clone();
            rnc1["pending"] = Value::Null;
            rnc1["granted"] = json!("m-1");
            let rnc1 = message(json!({
                "gate_state": "TELEOP", "phase": "FOLLOW", "robot_state": "RUNNING",
                "lease_holder": "studio", "arm_mode": "arm_sdk", "handback": null, "mode": rnc1,
                "robot": {
                    "backend": "arm_sdk", "device_id": "g1-mac:aa", "device_age_ms": 12,
                    "boot_id": "boot-1", "epoch": 7, "freeze": null, "fault": null,
                    "recoverable": false, "recover_prompt": null, "status_age_ms": 100,
                },
            }));
            let isaac = message(json!({
                "gate_state": "TELEOP", "phase": "FOLLOW", "robot_state": "RUNNING",
                "lease_holder": "studio", "mode": release,
            }));
            assert!(rnc1.robot.is_some() && isaac.robot.is_none());
            for language in [Language::English, Language::Chinese] {
                panel.language = language;
                let case = format!("{stop} {reason} {language:?}");
                let mut lines = Vec::new();
                for state in [&rnc1, &isaac] {
                    assert_eq!(
                        release_stop_text(Some(state), language),
                        release_stop_text(Some(&rnc1), language),
                        "{case}"
                    );
                    panel.apply_robot_state(&mut cx, state.clone(), now);
                    panel.render(&mut cx, now);
                    lines.push(release_line(&mut cx, &panel));
                }
                assert_eq!(lines[0], lines[1], "{case}");
                let is_on = stop == "on";
                let on_text = said(language, RELEASE_ON, RELEASE_ON_ZH);
                assert_eq!(lines[1].as_ref().unwrap().0 == on_text, is_on, "{case}");
            }
        }
    }

    /// Like `every_text_fits_beside_estop_in_a_small_window`: the line goes under the safety
    /// line, and whatever it says, E-Stop and the texts above it stay where they are.
    #[test]
    fn release_stop_line_never_moves_e_stop() {
        let alone = {
            let (cx, panel, _) = offline();
            panel.root.button(&cx, ids!(estop)).area().rect(&cx)
        };
        let mut lost = lost_teleop();
        lost.arm_mode = Said::Null;
        // R53. Reasons as long as one gets, wide and narrow: shortened, never out of view.
        let longs = ["位".repeat(300), "x".repeat(300), "word ".repeat(60)];
        for size in [PAGE, SMALL, dvec2(480.0, 320.0)] {
            let mut live = live(HashMap::new());
            live.window.size = size;
            // R51. Connected, before the gate says anything: OFF already, E-Stop where it was.
            live.panel.render(&mut live.cx, Instant::now());
            live.draw();
            assert_eq!(live.rect(ids!(estop)), alone, "{size:?}");
            assert!(live.in_view(ids!(release_stop_line)), "{size:?}");
            let first = text(&live.cx, &live.panel, ids!(release_stop_line));
            assert_eq!(first, RELEASE_OFF, "{size:?}");
            live.panel.teleop_mode_id = Some("m-1".into());
            live.panel.model.estopped = true;
            live.panel.model.arp = ArpState::TeleopEnabled;
            // Nothing above it; the hint; the hint and a line; a line.
            let states = [
                teleop(),
                faulted(Some("prompt-1")),
                latched_in_fault(),
                lost.clone(),
            ];
            for state in states {
                for language in [Language::English, Language::Chinese] {
                    live.panel.language = language;
                    let mut above = None;
                    let pending = longs.iter().map(|long| (Said::Null, named(long)));
                    let others = [
                        (named("on"), Said::Null),
                        (named("legacy"), Said::Null),
                        (Said::Unknown, Said::Unknown),
                    ];
                    for (stop, reason) in pending.chain(others) {
                        let is_pending = stop.is_null();
                        let case = format!("{size:?} {language:?} {stop:?} {reason:?} {state:?}");
                        // Else the alarm of the message before stays.
                        live.panel.memories.clear();
                        live.show(releasing(state.clone(), stop, reason));
                        live.draw();
                        assert_eq!(live.rect(ids!(estop)), alone, "{case}");
                        let path = ids!(release_stop_line);
                        assert!(visible(&live.cx, &live.panel, path), "{case}");
                        assert!(live.in_view(path), "{case}");
                        if is_pending {
                            // Shortened, but it still says OFF and why.
                            let shown = text(&live.cx, &live.panel, path);
                            let (start, end) = match language {
                                Language::English => ("Release stop: OFF (pending: ", "\u{2026})"),
                                Language::Chinese => ("松开即停：关（待定：", "\u{2026}）"),
                            };
                            assert!(shown.starts_with(start), "{case}: {shown}");
                            assert!(shown.ends_with(end), "{case}: {shown}");
                        }
                        // The texts above it stay where they are, whatever it says.
                        let above_it: [&[LiveId]; 2] = [ids!(recover_hint_text), ids!(safety_line)];
                        let texts: Vec<_> = above_it
                            .into_iter()
                            .filter(|path| visible(&live.cx, &live.panel, path))
                            .map(|path| live.rect(path))
                            .collect();
                        assert_eq!(*above.get_or_insert(texts.clone()), texts, "{case}");
                        let line = live.rect(path);
                        for text in &texts {
                            assert!(line.pos.y >= text.pos.y + text.size.y, "{case}");
                        }
                        // Whole, in the bar, and over nothing else.
                        let bar = live.rect(ids!(estop_bar));
                        let rows = rows_of(&live, path);
                        let last = rows.last().unwrap();
                        let end = last.pos + dvec2(last.size.x - 0.1, last.size.y * 0.5);
                        let label = live.panel.root.widget(&live.cx, path);
                        assert_eq!(
                            label.selection_point_to_char_index(&live.cx, end),
                            Some(label.text().len()),
                            "{case}"
                        );
                        for row in rows {
                            assert!(bar.contains(row.pos + row.size), "{case}: {row:?}");
                            assert!(!row.intersects(alone), "{case}: {row:?}");
                        }
                        assert!(
                            live.rect(ids!(cloud_url)).pos.y >= bar.pos.y + bar.size.y,
                            "{case}"
                        );
                    }
                }
            }
        }
    }

    /// What an engineer needs of a kept take can be read in the small window too.
    #[test]
    fn the_kept_takes_command_is_whole_in_a_small_window() {
        let mut live = live(HashMap::new());
        live.window.size = SMALL;
        live.panel.kept_take = Some(KeptTake {
            until: Some("2026-12-22T10:00:00+00:00".into()),
            recover: Some(RECOVER.into()),
        });
        live.show(lost_teleop());
        live.draw();
        for _ in 0..4 {
            live.scroll(ScrollPhase::None, 2000.0);
            live.draw();
        }
        for path in [ids!(kept_take_text), ids!(kept_take_command)] {
            assert!(live.in_view(path), "{:?}", live.rect(path));
        }
        let command = live.rect(ids!(kept_take_command));
        let rows = rows_of(&live, ids!(kept_take_command));
        assert!(rows.len() > 1, "{rows:?}");
        for row in rows {
            assert!(row.pos.x + row.size.x <= command.pos.x + command.size.x);
            assert!(row.pos.y + row.size.y <= command.pos.y + command.size.y);
        }
        assert!(!command.intersects(live.rect(ids!(message))));
    }

    #[test]
    fn thumbnail_cards_keep_fixed_height_and_do_not_jitter_layout_on_rate_changes() {
        let t0 = Instant::now();
        let (mut cx, mut panel) = panel_fixture(t0);
        let mut window = Window::new(&mut cx);
        window.size = dvec2(1280.0, 1500.0);

        // No cameras: container stays hidden so there is no dead gap.
        panel.render(&mut cx, t0);
        window.draw(&mut cx, &panel);
        assert!(!visible(&cx, &panel, ids!(thumbs)));

        // Three cameras (including a long name that used to wrap between 1 and 2 lines).
        let cameras = vec![
            "head_rgb".to_string(),
            "left_wrist_rgb".to_string(),
            "right_wrist_rgb_extended_camera_name".to_string(),
        ];
        panel.live.set_cameras(&cameras);
        panel.render(&mut cx, t0);
        window.draw(&mut cx, &panel);

        assert!(visible(&cx, &panel, ids!(thumbs)));
        assert!(visible(&cx, &panel, ids!(thumb_card0)));
        assert!(visible(&cx, &panel, ids!(thumb_card1)));
        assert!(visible(&cx, &panel, ids!(thumb_card2)));
        assert!(!visible(&cx, &panel, ids!(thumb_card3)));

        assert_eq!(panel.root.label(&cx, ids!(thumb_label0)).text(), "head_rgb");
        assert_eq!(
            panel.root.label(&cx, ids!(thumb_label1)).text(),
            "left_wrist_rgb"
        );
        assert_eq!(
            panel.root.label(&cx, ids!(thumb_label2)).text(),
            "right_wrist_rgb_extended_camera_name"
        );
        assert!(!panel
            .root
            .label(&cx, ids!(thumb_label2))
            .text()
            .contains("Hz"));
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate0)).text(), "0.0 Hz");
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate2)).text(), "0.0 Hz");

        let rect = |cx: &Cx, panel: &OrchestrationPanel, path: &[LiveId]| {
            panel.root.widget(cx, path).area().rect(cx)
        };
        let card0_before = rect(&cx, &panel, ids!(thumb_card0));
        let card1_before = rect(&cx, &panel, ids!(thumb_card1));
        let card2_before = rect(&cx, &panel, ids!(thumb_card2));
        let rate0_before = rect(&cx, &panel, ids!(thumb_rate0));
        let rate2_before = rect(&cx, &panel, ids!(thumb_rate2));
        let live_view_before = rect(&cx, &panel, ids!(live_view));

        assert_eq!(card0_before.size, dvec2(288.0, 244.0));
        assert_eq!(card1_before.size, dvec2(288.0, 244.0));
        assert_eq!(card2_before.size, dvec2(288.0, 244.0));
        assert_eq!(card0_before.pos.y, card1_before.pos.y);
        assert_eq!(card1_before.pos.y, card2_before.pos.y);

        // Drive arrivals with a real decodable 8x8 baseline JPEG across 0.0 -> 9.5 -> 10.0 Hz;
        // cards and below-fold row must not move, and decoded thumbnails must actually show.
        const VALID_JPEG: &[u8] = &[
            0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00,
            0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x10, 0x0b, 0x0c,
            0x0e, 0x0c, 0x0a, 0x10, 0x0e, 0x0d, 0x0e, 0x12, 0x11, 0x10, 0x13, 0x18, 0x28, 0x1a,
            0x18, 0x16, 0x16, 0x18, 0x31, 0x23, 0x25, 0x1d, 0x28, 0x3a, 0x33, 0x3d, 0x3c, 0x39,
            0x33, 0x38, 0x37, 0x40, 0x48, 0x5c, 0x4e, 0x40, 0x44, 0x57, 0x45, 0x37, 0x38, 0x50,
            0x6d, 0x51, 0x57, 0x5f, 0x62, 0x67, 0x68, 0x67, 0x3e, 0x4d, 0x71, 0x79, 0x70, 0x64,
            0x78, 0x5c, 0x65, 0x67, 0x63, 0xff, 0xdb, 0x00, 0x43, 0x01, 0x11, 0x12, 0x12, 0x18,
            0x15, 0x18, 0x2f, 0x1a, 0x1a, 0x2f, 0x63, 0x42, 0x38, 0x42, 0x63, 0x63, 0x63, 0x63,
            0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63,
            0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63,
            0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63,
            0x63, 0x63, 0x63, 0x63, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0x08, 0x00, 0x08, 0x03,
            0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xff, 0xc4, 0x00, 0x1f, 0x00,
            0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
            0xff, 0xc4, 0x00, 0xb5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05,
            0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7d, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05,
            0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81,
            0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62,
            0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29,
            0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
            0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66,
            0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84,
            0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
            0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5,
            0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca,
            0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5,
            0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9,
            0xfa, 0xff, 0xc4, 0x00, 0x1f, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05,
            0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0xff, 0xc4, 0x00, 0xb5, 0x11, 0x00, 0x02, 0x01,
            0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00,
            0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61,
            0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23,
            0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1,
            0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39,
            0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57,
            0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75,
            0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a,
            0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6,
            0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2,
            0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7,
            0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3,
            0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xff, 0xda, 0x00, 0x0c, 0x03, 0x01, 0x00,
            0x02, 0x11, 0x03, 0x11, 0x00, 0x3f, 0x00, 0xe7, 0x2b, 0xa8, 0xe6, 0x3f, 0xff, 0xd9,
        ];
        for i in 0..19 {
            let at = t0 + Duration::from_millis(100 * i);
            for cam in &cameras {
                panel.live.push(cam, VALID_JPEG, at);
            }
        }
        let t_9_5 = t0 + Duration::from_millis(1850);
        panel.render(&mut cx, t_9_5);
        window.draw(&mut cx, &panel);
        assert!(visible(&cx, &panel, ids!(thumb0)));
        assert!(visible(&cx, &panel, ids!(thumb1)));
        assert!(visible(&cx, &panel, ids!(thumb2)));
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate2)).text(), "9.5 Hz");

        // An extra frame within RATE_DISPLAY_INTERVAL should not immediately flicker the text.
        let t_within = t_9_5 + Duration::from_millis(50);
        for cam in &cameras {
            panel.live.push(cam, VALID_JPEG, t_within);
        }
        panel.render(&mut cx, t_within);
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate2)).text(), "9.5 Hz");

        // Continue steady 10 Hz arrivals across RATE_DISPLAY_INTERVAL -> 20 frames in window (10.0 Hz).
        for i in 20..24 {
            let at = t0 + Duration::from_millis(100 * i);
            for cam in &cameras {
                panel.live.push(cam, VALID_JPEG, at);
            }
        }
        let t_10_0 = t_9_5 + Duration::from_millis(500);
        panel.render(&mut cx, t_10_0);
        window.draw(&mut cx, &panel);
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate2)).text(), "10.0 Hz");

        assert_eq!(rect(&cx, &panel, ids!(thumb_card0)), card0_before);
        assert_eq!(rect(&cx, &panel, ids!(thumb_card1)), card1_before);
        assert_eq!(rect(&cx, &panel, ids!(thumb_card2)), card2_before);
        assert_eq!(rect(&cx, &panel, ids!(thumb_rate0)), rate0_before);
        assert_eq!(rect(&cx, &panel, ids!(thumb_rate2)), rate2_before);
        assert_eq!(rect(&cx, &panel, ids!(live_view)), live_view_before);

        // Both camera name and Hz line must render on one unclipped horizontal row inside their card.
        for (card_id, label_id, rate_id) in [
            (
                ids!(thumb_card0) as &[LiveId],
                ids!(thumb_label0) as &[LiveId],
                ids!(thumb_rate0) as &[LiveId],
            ),
            (ids!(thumb_card1), ids!(thumb_label1), ids!(thumb_rate1)),
            (ids!(thumb_card2), ids!(thumb_label2), ids!(thumb_rate2)),
        ] {
            let card_rect = rect(&cx, &panel, card_id);
            let name_rect = rect(&cx, &panel, label_id);
            let rate_rect = rect(&cx, &panel, rate_id);
            assert_eq!(name_rect.pos.y, rate_rect.pos.y);
            assert_eq!(name_rect.size.y, rate_rect.size.y);
            assert!(
                name_rect.pos.x + name_rect.size.x <= rate_rect.pos.x,
                "name {name_rect:?} overlaps rate {rate_rect:?}"
            );
            for path in [label_id, rate_id] {
                let label_rect = rect(&cx, &panel, path);
                let mut node = a11y_tree::Node::default();
                panel
                    .root
                    .widget(&cx, path)
                    .borrow::<Label>()
                    .unwrap()
                    .semantics(&cx, &mut node);
                let lines = node.text.expect("caption text layout").lines;
                assert_eq!(
                    lines.len(),
                    1,
                    "expected 1 line for {path:?}, got {lines:?}"
                );
                let line = &lines[0].rect;
                let left = f64::from(line.x);
                let top = f64::from(line.y);
                let right = left + f64::from(line.w);
                let bottom = top + f64::from(line.h);
                let eps = 0.5;
                assert!(
                    left >= label_rect.pos.x - eps
                        && top >= label_rect.pos.y - eps
                        && right <= label_rect.pos.x + label_rect.size.x + eps
                        && bottom <= label_rect.pos.y + label_rect.size.y + eps,
                    "{path:?} line {line:?} clipped outside label {label_rect:?}"
                );
                assert!(
                    left >= card_rect.pos.x - eps
                        && top >= card_rect.pos.y - eps
                        && right <= card_rect.pos.x + card_rect.size.x + eps
                        && bottom <= card_rect.pos.y + card_rect.size.y + eps,
                    "{path:?} line {line:?} clipped outside card {card_rect:?}"
                );
            }
        }

        // Switching camera list clears stale textures even when slot 0 keeps the same camera name.
        assert!(panel
            .root
            .widget(&cx, ids!(thumb0))
            .borrow::<Image>()
            .unwrap()
            .has_content());
        let t_same_slot0 = t_10_0 + Duration::from_millis(50);
        panel.live.set_cameras(&["head_rgb".to_string()]);
        panel.render(&mut cx, t_same_slot0);
        assert!(visible(&cx, &panel, ids!(thumb_card0)));
        assert!(!visible(&cx, &panel, ids!(thumb_card1)));
        assert!(!visible(&cx, &panel, ids!(thumb_card2)));
        assert!(!visible(&cx, &panel, ids!(thumb0)));
        assert!(!panel
            .root
            .widget(&cx, ids!(thumb0))
            .borrow::<Image>()
            .unwrap()
            .has_content());
        assert_eq!(panel.root.label(&cx, ids!(thumb_label0)).text(), "head_rgb");
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate0)).text(), "0.0 Hz");
        assert_eq!(panel.root.label(&cx, ids!(thumb_label1)).text(), "");
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate1)).text(), "");

        // Switching to a different camera name also updates the label and clears stale frames.
        let t_switch = t_same_slot0 + Duration::from_millis(50);
        panel.live.set_cameras(&["new_cam".to_string()]);
        panel.render(&mut cx, t_switch);
        assert_eq!(panel.root.label(&cx, ids!(thumb_label0)).text(), "new_cam");
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate0)).text(), "0.0 Hz");

        // High-FPS readout (1000.0 Hz) fits strictly inside ThumbRate without ellipsis truncation.
        let t_high = t_switch + Duration::from_millis(50);
        for _ in 0..2000 {
            panel.live.push("new_cam", VALID_JPEG, t_high);
        }
        panel.render(&mut cx, t_high);
        window.draw(&mut cx, &panel);
        assert_eq!(panel.root.label(&cx, ids!(thumb_rate0)).text(), "1000.0 Hz");
        let rate0_rect = rect(&cx, &panel, ids!(thumb_rate0));
        let rate0_widget = panel.root.widget(&cx, ids!(thumb_rate0));
        let mut rate0_node = a11y_tree::Node::default();
        rate0_widget
            .borrow::<Label>()
            .unwrap()
            .semantics(&cx, &mut rate0_node);
        let rate0_lines = rate0_node.text.expect("high-fps rate layout").lines;
        assert_eq!(rate0_lines.len(), 1);
        let rline = &rate0_lines[0].rect;
        assert!(
            f64::from(rline.w) < rate0_rect.size.x - 1.0 && f64::from(rline.x) > rate0_rect.pos.x,
            "1000.0 Hz did not fit cleanly inside {rate0_rect:?}: {rline:?}"
        );

        // A valid frame followed by a corrupt frame drops the stale texture and hides the image.
        let t_valid = t_high + Duration::from_millis(50);
        panel.live.push("new_cam", VALID_JPEG, t_valid);
        panel.render(&mut cx, t_valid);
        assert!(visible(&cx, &panel, ids!(thumb0)));
        assert!(panel
            .root
            .widget(&cx, ids!(thumb0))
            .borrow::<Image>()
            .unwrap()
            .has_content());
        let t_corrupt = t_valid + Duration::from_millis(50);
        panel
            .live
            .push("new_cam", &[0xff, 0xd8, 0xff, 0xd9], t_corrupt);
        panel.render(&mut cx, t_corrupt);
        assert!(!visible(&cx, &panel, ids!(thumb0)));
        assert!(!panel
            .root
            .widget(&cx, ids!(thumb0))
            .borrow::<Image>()
            .unwrap()
            .has_content());

        // Narrow windows with all 4 slots: 2x2 grid at SMALL (696px), 1-per-row stack at 480px.
        let four = vec![
            "cam0".to_string(),
            "cam1".to_string(),
            "cam2".to_string(),
            "cam3".to_string(),
        ];
        let t_four = t_corrupt + Duration::from_millis(50);
        panel.live.set_cameras(&four);
        window.size = SMALL;
        panel.render(&mut cx, t_four);
        window.draw(&mut cx, &panel);
        let c0 = rect(&cx, &panel, ids!(thumb_card0));
        let c1 = rect(&cx, &panel, ids!(thumb_card1));
        let c2 = rect(&cx, &panel, ids!(thumb_card2));
        let c3 = rect(&cx, &panel, ids!(thumb_card3));
        for c in [c0, c1, c2, c3] {
            assert_eq!(c.size, dvec2(288.0, 244.0));
            assert!(
                c.pos.x + c.size.x <= window.size.x,
                "card {c:?} overflowed SMALL width {}",
                window.size.x
            );
        }
        assert_eq!(c0.pos.y, c1.pos.y);
        assert!(
            c2.pos.y > c0.pos.y,
            "expected row wrap at SMALL: {c0:?} vs {c2:?}"
        );
        assert_eq!(c2.pos.y, c3.pos.y);

        window.size = dvec2(480.0, 320.0);
        window.draw(&mut cx, &panel);
        let n0 = rect(&cx, &panel, ids!(thumb_card0));
        let n1 = rect(&cx, &panel, ids!(thumb_card1));
        let n2 = rect(&cx, &panel, ids!(thumb_card2));
        let n3 = rect(&cx, &panel, ids!(thumb_card3));
        for c in [n0, n1, n2, n3] {
            assert_eq!(c.size, dvec2(288.0, 244.0));
            assert!(
                c.pos.x + c.size.x <= window.size.x,
                "card {c:?} overflowed 480px width"
            );
        }
        assert!(n1.pos.y > n0.pos.y && n2.pos.y > n1.pos.y && n3.pos.y > n2.pos.y);
    }

    #[test]
    fn orchestration_switches_cleanly_between_english_and_chinese() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        panel.model.arp = ArpState::Disconnected;
        panel.model.task = None;
        panel.model.session = None;
        panel.model.tracking = None;
        panel.control_status = "Connected · no lease".into();
        panel.cloud_status = "2 Cloud tasks".into();
        panel.message =
            "Enter a device ID using letters, numbers, dots, hyphens or underscores".into();
        panel.language = Language::English;
        panel.render(&mut cx, now);

        assert_eq!(panel.root.label(&cx, ids!(cloud_section)).text(), "Cloud Tasks");
        assert_eq!(panel.root.label(&cx, ids!(control_title)).text(), "Robot Control & XR");
        assert_eq!(panel.root.label(&cx, ids!(guided_section)).text(), "Guided Episode");
        assert_eq!(panel.root.label(&cx, ids!(preview_section)).text(), "Episode Preview");
        assert_eq!(panel.root.button(&cx, ids!(load)).text(), "Load Tasks");
        assert_eq!(panel.root.button(&cx, ids!(claim)).text(), "Claim / Resume Task");
        assert_eq!(panel.root.button(&cx, ids!(link)).text(), "Connect Telemetry");
        assert_eq!(panel.root.button(&cx, ids!(arp_connect)).text(), "Connect Robot");
        assert_eq!(panel.root.button(&cx, ids!(lease)).text(), "Claim Control");
        assert_eq!(panel.root.button(&cx, ids!(enable)).text(), "Enable Teleop");
        assert_eq!(panel.root.button(&cx, ids!(start)).text(), "Start Recording");
        assert_eq!(panel.root.button(&cx, ids!(upload)).text(), "Keep & Upload");
        assert_eq!(panel.root.check_box(&cx, ids!(abnormal)).text(), "Abnormal episode");
        assert_eq!(panel.root.drop_down(&cx, ids!(task_picker)).selected_label(), "Load Cloud tasks");
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_label(), "Simulation");
        assert_eq!(panel.root.drop_down(&cx, ids!(camera)).selected_label(), "All cameras");
        assert_eq!(panel.root.label(&cx, ids!(cloud_status)).text(), "2 Cloud tasks");
        assert_eq!(
            panel.root.label(&cx, ids!(task_summary)).text(),
            "Select and claim a task to begin"
        );
        assert_eq!(panel.root.label(&cx, ids!(control_status)).text(), "Connected · no lease");
        assert_eq!(panel.root.label(&cx, ids!(tracking_text)).text(), "Waiting for XR tracking");
        assert_eq!(panel.root.label(&cx, ids!(step)).text(), "Ready to record");

        // Switch to Chinese: verify key captions, placeholders, dropdowns, and localized status
        // lines update cleanly (raw runtime identifiers and unmapped error strings pass through).
        panel.language = Language::Chinese;
        panel.render(&mut cx, now);

        assert_eq!(panel.root.label(&cx, ids!(cloud_section)).text(), "云端任务");
        assert_eq!(panel.root.label(&cx, ids!(control_title)).text(), "机器人控制与 XR");
        assert_eq!(panel.root.label(&cx, ids!(guided_section)).text(), "引导采集");
        assert_eq!(panel.root.label(&cx, ids!(preview_section)).text(), "片段预览");
        assert_eq!(panel.root.button(&cx, ids!(load)).text(), "加载任务");
        assert_eq!(panel.root.button(&cx, ids!(claim)).text(), "认领 / 继续任务");
        assert_eq!(panel.root.button(&cx, ids!(link)).text(), "连接遥测");
        assert_eq!(panel.root.button(&cx, ids!(arp_connect)).text(), "连接机器人");
        assert_eq!(panel.root.button(&cx, ids!(lease)).text(), "获取控制权");
        assert_eq!(panel.root.button(&cx, ids!(enable)).text(), "启用遥操");
        assert_eq!(panel.root.button(&cx, ids!(start)).text(), "开始录制");
        assert_eq!(panel.root.button(&cx, ids!(upload)).text(), "保留并上传");
        assert_eq!(panel.root.check_box(&cx, ids!(abnormal)).text(), "异常片段");
        assert_eq!(panel.root.drop_down(&cx, ids!(task_picker)).selected_label(), "请先加载云端任务");
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_label(), "仿真模式");
        assert_eq!(panel.root.drop_down(&cx, ids!(camera)).selected_label(), "全部相机");
        assert_eq!(panel.root.label(&cx, ids!(cloud_status)).text(), "共 2 个云端任务");
        assert_eq!(
            panel.root.label(&cx, ids!(task_summary)).text(),
            "请选择并认领一个任务以开始"
        );
        assert_eq!(
            panel.root.label(&cx, ids!(control_status)).text(),
            "已连接 · 未获取控制权"
        );
        assert_eq!(panel.root.label(&cx, ids!(tracking_text)).text(), "等待 XR 追踪接入");
        assert_eq!(panel.root.label(&cx, ids!(step)).text(), "准备就绪");
        assert_eq!(
            panel.root.label(&cx, ids!(message)).text(),
            "请输入设备 ID（仅支持字母、数字、点、短横线或下划线）"
        );
        assert_eq!(
            panel
                .root
                .text_input(&cx, ids!(cloud_url))
                .borrow()
                .unwrap()
                .empty_text(),
            "云端地址（http://localhost:8080）"
        );

        // Connected + Approaching phase in Chinese must not show bilingual "(对位中)" twice.
        panel.model.arp = ArpState::TeleopEnabled;
        panel.model.capabilities = Some(generic_caps());
        panel.model.robot = Some((state(GateState::Teleop, GatePhase::Approach), now));
        panel.control_status = "unitree_g1_23dof_dex1 · Teleop enabled".into();
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.label(&cx, ids!(control_title)).text(),
            "unitree_g1_23dof_dex1 控制与 XR"
        );
        assert_eq!(
            panel.root.label(&cx, ids!(control_status)).text(),
            "unitree_g1_23dof_dex1 · 遥操已启用 · 渐入对位中"
        );

        // Round-trip back to English cleanly restores every label and placeholder.
        panel.language = Language::English;
        panel.render(&mut cx, now);
        assert_eq!(panel.root.label(&cx, ids!(cloud_section)).text(), "Cloud Tasks");
        assert_eq!(panel.root.button(&cx, ids!(start)).text(), "Start Recording");
        assert_eq!(panel.root.check_box(&cx, ids!(abnormal)).text(), "Abnormal episode");
        assert_eq!(
            panel
                .root
                .text_input(&cx, ids!(cloud_url))
                .borrow()
                .unwrap()
                .empty_text(),
            "Cloud URL (http://localhost:8080)"
        );
        assert_eq!(
            panel.root.label(&cx, ids!(control_status)).text(),
            "unitree_g1_23dof_dex1 · Teleop enabled · Approaching (对位中)"
        );
    }

    static THEME_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct LightModeGuard(f64);

    impl LightModeGuard {
        fn new() -> Self {
            Self(light_mode())
        }
    }

    impl Drop for LightModeGuard {
        fn drop(&mut self) {
            dorobot_studio_core::ui::frame::set_light_mode(self.0);
        }
    }

    #[test]
    fn action_buttons_distinguish_disabled_enabled_and_active_in_both_themes() {
        let _lock = THEME_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _guard = LightModeGuard::new();

        let btn_shader = |cx: &mut Cx, panel: &OrchestrationPanel, path: &[LiveId], field: LiveId| {
            let widget = panel.root.widget(cx, path);
            let button = widget.borrow::<Button>().unwrap();
            let mut value = [f32::NAN];
            button.draw_bg.draw_vars.get_instance(cx, field, &mut value);
            value[0]
        };

        for is_light in [false, true] {
            let now = Instant::now();
            let (mut cx, mut panel) = panel_fixture(now);
            dorobot_studio_core::ui::frame::set_light_mode(if is_light { 1.0 } else { 0.0 });
            let light_f = if is_light { 1.0 } else { 0.0 };

            // 1) Disconnected state: `load` is enabled & inactive, `lease` is disabled &
            //    inactive, `enable` is disabled & inactive.
            panel.model.arp = ArpState::Disconnected;
            panel.render(&mut cx, now);
            let gen = cx.reload_generation;
            assert_eq!(
                panel.button_visuals.get(&live_id!(load)),
                Some(&(is_light, true, false, 0, gen)),
                "load should be enabled & inactive (light={is_light})"
            );
            assert_eq!(btn_shader(&mut cx, &panel, ids!(load), live_id!(light)), light_f);
            assert_eq!(btn_shader(&mut cx, &panel, ids!(load), live_id!(is_disabled)), 0.0);
            assert_eq!(btn_shader(&mut cx, &panel, ids!(load), live_id!(active)), 0.0);
            assert_eq!(btn_shader(&mut cx, &panel, ids!(lease), live_id!(is_disabled)), 1.0);
            assert_eq!(btn_shader(&mut cx, &panel, ids!(lease), live_id!(active)), 0.0);
            assert_eq!(lit(&mut cx, &panel, ids!(tracking_text), live_id!(light)), is_light);
            assert_eq!(lit(&mut cx, &panel, ids!(recorder_status), live_id!(light)), is_light);
            assert_eq!(lit(&mut cx, &panel, ids!(thumb_label0), live_id!(light)), is_light);
            assert!(!enabled(&cx, &panel, ids!(estop)));
            assert_eq!(
                panel.button_visuals.get(&live_id!(lease)),
                Some(&(is_light, false, false, 0, gen)),
                "lease should be disabled & inactive (light={is_light})"
            );
            assert_eq!(
                panel.button_visuals.get(&live_id!(enable)),
                Some(&(is_light, false, false, 0, gen)),
                "enable should be disabled & inactive (light={is_light})"
            );

            // 2) Connected to robot: `arp_connect` becomes active (blue), `lease` becomes enabled.
            panel.model.arp = ArpState::Connected;
            panel.render(&mut cx, now);
            assert_eq!(
                panel.button_visuals.get(&live_id!(arp_connect)),
                Some(&(is_light, false, true, 0, gen)),
                "arp_connect should be active once connected (light={is_light})"
            );
            assert_eq!(btn_shader(&mut cx, &panel, ids!(arp_connect), live_id!(active)), 1.0);
            assert_eq!(btn_shader(&mut cx, &panel, ids!(arp_connect), live_id!(accent_kind)), 0.0);
            assert_eq!(
                panel.button_visuals.get(&live_id!(lease)),
                Some(&(is_light, true, false, 0, gen)),
                "lease should be enabled once connected (light={is_light})"
            );

            // 3) Teleop enabled + recording: `lease` & `enable` active (blue, accent=0),
            //    `start` active (green, accent=1).
            panel.model.arp = ArpState::TeleopEnabled;
            let start_cmd = panel
                .model
                .prepare(EpisodeAction::Start(false), now)
                .expect("fixture should allow starting an episode");
            panel.model.commit(start_cmd, now);
            panel.render(&mut cx, now);
            assert_eq!(
                panel.button_visuals.get(&live_id!(lease)),
                Some(&(is_light, false, true, 0, gen)),
                "lease should be active while teleop enabled (light={is_light})"
            );
            assert_eq!(
                panel.button_visuals.get(&live_id!(enable)),
                Some(&(is_light, false, true, 0, gen)),
                "enable should be active while teleop enabled (light={is_light})"
            );
            assert_eq!(
                panel.button_visuals.get(&live_id!(start)),
                Some(&(is_light, false, true, 1, gen)),
                "start should be active with green recording accent while recording (light={is_light})"
            );
            assert_eq!(btn_shader(&mut cx, &panel, ids!(start), live_id!(active)), 1.0);
            assert_eq!(btn_shader(&mut cx, &panel, ids!(start), live_id!(accent_kind)), 1.0);

            // 4) E-stopped robot must not keep `arp_connect` highlighted as healthy-active blue.
            panel.model.arp = ArpState::Estopped;
            panel.render(&mut cx, now);
            assert_eq!(
                panel.button_visuals.get(&live_id!(arp_connect)),
                Some(&(is_light, false, false, 0, gen)),
                "arp_connect must not show active highlight while E-stopped (light={is_light})"
            );
            assert_eq!(btn_shader(&mut cx, &panel, ids!(arp_connect), live_id!(active)), 0.0);

            // 5) Style reload (theme switch) increments reload_generation: Chinese captions and
            //    button visual states must re-apply rather than staying stale from cache.
            panel.model.arp = ArpState::TeleopEnabled;
            panel.language = Language::Chinese;
            panel.render(&mut cx, now);
            assert_eq!(panel.root.button(&cx, ids!(load)).text(), "加载任务");
            cx.reload_generation += 1;
            panel.root.button(&cx, ids!(load)).set_text(&mut cx, "Load Tasks");
            panel.render(&mut cx, now);
            assert_eq!(panel.root.button(&cx, ids!(load)).text(), "加载任务");
            assert_eq!(
                panel.button_visuals.get(&live_id!(start)),
                Some(&(is_light, false, true, 1, cx.reload_generation)),
                "button visuals must re-apply after style reload (light={is_light})"
            );
        }
    }

    #[test]
    fn mode_selection_persists_across_language_and_resets_on_capability_change() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        panel.render(&mut cx, now);

        // Select index 1 (G1 arm SDK) and toggle EN <-> ZH: selection stays, and teleop_mode()
        // resolves by dropdown index rather than the translated label string.
        panel.root.drop_down(&cx, ids!(mode)).set_selected_item(&mut cx, 1);
        panel.language = Language::Chinese;
        panel.render(&mut cx, now);
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_item(), 1);
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_label(), "G1 手臂 SDK");
        let selected = panel.root.drop_down(&cx, ids!(mode)).selected_item();
        assert_eq!(panel.model.teleop_mode(selected), Ok(TeleopMode::ArmSdk));

        // Patching closed dropdown popup_menu on resize / style reload must keep both
        // selected_item and localized labels intact.
        let mut window = Window::new(&mut cx);
        window.draw(&mut cx, &mut panel);
        cx.reload_generation += 1;
        window.send(&mut cx, &mut panel, &Event::Signal);
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_item(), 1);
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_label(), "G1 手臂 SDK");

        // When capabilities replace the mode list, selection must reset safely to index 0.
        let mut caps = generic_caps();
        caps.teleop_modes = vec!["sim".into(), "real_hardware_mode".into()];
        panel.model.capabilities = Some(caps.clone());
        panel.render(&mut cx, now);
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_item(), 0);
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_label(), "sim");

        // Even if the previously chosen hardware mode still exists in a new capability list
        // (e.g., connecting to another robot), capability changes always reset safely to index 0.
        panel.root.drop_down(&cx, ids!(mode)).set_selected_item(&mut cx, 1);
        caps.teleop_modes = vec!["sim".into(), "real_hardware_mode".into(), "extra_mode".into()];
        panel.model.capabilities = Some(caps);
        panel.render(&mut cx, now);
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_item(), 0);
        assert_eq!(panel.root.drop_down(&cx, ids!(mode)).selected_label(), "sim");
    }

    #[test]
    fn empty_cloud_tasks_keep_no_tasks_label_across_language_and_theme_reloads() {
        let now = Instant::now();
        let (mut cx, mut panel) = panel_fixture(now);
        panel.language = Language::Chinese;
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.drop_down(&cx, ids!(task_picker)).selected_label(),
            "请先加载云端任务"
        );

        // Simulate a successful Cloud load that returned 0 tasks.
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(CloudResponse::Tasks(Vec::new()))).unwrap();
        panel.cloud = Some(rx);
        panel.poll_io(&mut cx, now);
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.drop_down(&cx, ids!(task_picker)).selected_label(),
            "暂无云端任务"
        );

        // Style reload and EN <-> ZH toggles must preserve the loaded-empty state instead of
        // reverting to "Load Cloud tasks" / "请先加载云端任务".
        cx.reload_generation += 1;
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.drop_down(&cx, ids!(task_picker)).selected_label(),
            "暂无云端任务"
        );
        panel.language = Language::English;
        panel.render(&mut cx, now);
        assert_eq!(
            panel.root.drop_down(&cx, ids!(task_picker)).selected_label(),
            "No tasks"
        );
    }

    #[test]
    fn preview_scrub_parks_disabled_when_empty_and_restores_latest_frame_on_review() {
        let now = Instant::now();
        let (mut cx, mut panel, _uuid) = panel_in(GuidedState::Idle, now);
        panel.render(&mut cx, now);
        assert_eq!(panel.scrub, 1.0);
        assert_eq!(panel.root.slider(&cx, ids!(scrub)).value(), Some(0.0));
        assert!(panel.root.slider(&cx, ids!(scrub)).disabled(&cx));

        // Record 2 preview frames from "cam0" while Recording, then transition to ReviewReady.
        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Recording, now);
        if let Some(task) = panel.model.task.as_mut() {
            task.camera_names = vec!["cam0".into(), "cam_empty".into()];
        }
        let task = panel.model.task.clone().unwrap();
        panel.show_task_cameras(&mut cx, &task);
        let session = panel.model.session.as_mut().unwrap();
        session.push_preview(dorobot_studio_core::guided_session::PreviewFrame {
            camera: "cam0".into(),
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xD9],
        });
        session.push_preview(dorobot_studio_core::guided_session::PreviewFrame {
            camera: "cam0".into(),
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xD9],
        });
        let stop = panel.model.prepare(EpisodeAction::Stop, now).unwrap();
        panel.model.commit(stop, now);
        review(&mut panel.model, &uuid);
        panel.preview_dirty = true;
        panel.render(&mut cx, now);

        // With frames present, scrub is enabled and synced to self.scrub (1.0 = latest frame).
        assert!(!panel.root.slider(&cx, ids!(scrub)).disabled(&cx));
        assert_eq!(panel.root.slider(&cx, ids!(scrub)).value(), Some(1.0));

        // Filtering to an empty camera disables and parks the slider at 0.0.
        panel.camera = 2; // "cam_empty"
        panel.preview_dirty = true;
        panel.render(&mut cx, now);
        assert!(panel.root.slider(&cx, ids!(scrub)).disabled(&cx));
        assert_eq!(panel.root.slider(&cx, ids!(scrub)).value(), Some(0.0));

        // Switching back to "All cameras" re-enables and restores the slider thumb to self.scrub.
        panel.camera = 0;
        panel.preview_dirty = true;
        panel.render(&mut cx, now);
        assert!(!panel.root.slider(&cx, ids!(scrub)).disabled(&cx));
        assert_eq!(panel.root.slider(&cx, ids!(scrub)).value(), Some(1.0));
    }

    #[test]
    fn chinese_stop_recovery_and_arm_status_messages_never_leak_english_button_names() {
        let now = Instant::now();
        let forbidden = [
            "E-Stop",
            "E-stop",
            "Stand / Reset",
            "Release Control",
            "Enable Teleop",
            "Return arm",
        ];
        let assert_no_english_buttons = |label: &str, rendered: &str| {
            assert!(
                !rendered.is_empty(),
                "{label} rendered empty in Chinese mode"
            );
            for button in forbidden {
                assert!(
                    !rendered.contains(button),
                    "{label} leaked English button name {button:?}: {rendered:?}"
                );
            }
        };

        // 1. Stop send failure over Zenoh (`poll_io` telemetry_stop Err).
        let (mut cx, mut panel) = panel_fixture(now);
        panel.language = Language::Chinese;
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Err("zenoh session closed".into())).unwrap();
        panel.telemetry_stop = Some(rx);
        panel.poll_io(&mut cx, now);
        panel.render(&mut cx, now);
        let status = text(&cx, &panel, ids!(control_status));
        assert!(status.contains("无法发送机器人急停"), "{status:?}");
        assert_no_english_buttons("telemetry_stop failure", &status);

        // 2. Stop sent while robot is in FAULT and has not confirmed yet.
        let (mut cx, mut panel) = panel_fixture(now);
        panel.language = Language::Chinese;
        let mut fault_msg = latched(None);
        fault_msg.robot_state = Some("FAULT".into());
        panel.apply_robot_state(&mut cx, fault_msg, now);
        panel.apply_control_update(
            ControlUpdate {
                action: Some(ControlAction::Estop),
                generation: 0,
                state: ArpState::Estopped,
                stopping: false,
                result: Err(ArpError::StopUnconfirmed.to_string()),
                connected: false,
                capabilities: None,
                pending_enable: None,
                handback: None,
                stop_unconfirmed: true,
                refused: false,
                stop_id: None,
            },
            now,
        );
        panel.render(&mut cx, now);
        let status = text(&cx, &panel, ids!(control_status));
        assert!(status.contains("机器人处于故障状态"), "{status:?}");
        assert_no_english_buttons("fault unconfirmed stop", &status);

        // 3. Arm mode pending, refused, timed out, and timed out + withdrawal failure.
        let (mut cx, mut panel) = panel_fixture(now);
        panel.language = Language::Chinese;
        panel.apply_control_update(
            ControlUpdate {
                action: Some(ControlAction::Enable(TeleopMode::LowcmdSim)),
                generation: 0,
                state: ArpState::LeaseHeld,
                stopping: false,
                result: Ok(()),
                connected: false,
                capabilities: None,
                pending_enable: Some("m-1".into()),
                handback: None,
                stop_unconfirmed: false,
                refused: false,
                stop_id: None,
            },
            now,
        );
        panel.render(&mut cx, now);
        assert_eq!(text(&cx, &panel, ids!(control_status)), "手臂模式等待生效…");

        panel.apply_control_update(
            ControlUpdate {
                action: Some(ControlAction::RefuseEnable {
                    mode_id: "m-1".into(),
                    reason: "robot_not_ready".into(),
                }),
                generation: 0,
                state: ArpState::LeaseHeld,
                stopping: false,
                result: Ok(()),
                connected: false,
                capabilities: None,
                pending_enable: None,
                handback: None,
                stop_unconfirmed: false,
                refused: true,
                stop_id: None,
            },
            now,
        );
        panel.render(&mut cx, now);
        let status = text(&cx, &panel, ids!(control_status));
        assert!(status.contains("手臂模式被拒绝"), "{status:?}");
        assert_no_english_buttons("arm mode refused", &status);

        panel.apply_control_update(
            ControlUpdate {
                action: Some(ControlAction::CancelEnable("m-1".into())),
                generation: 0,
                state: ArpState::LeaseHeld,
                stopping: false,
                result: Ok(()),
                connected: false,
                capabilities: None,
                pending_enable: None,
                handback: None,
                stop_unconfirmed: false,
                refused: false,
                stop_id: None,
            },
            now,
        );
        panel.render(&mut cx, now);
        assert_eq!(text(&cx, &panel, ids!(control_status)), "手臂模式切换超时");

        panel.enable_withdraw = (0, None);
        panel.apply_control_update(
            ControlUpdate {
                action: Some(ControlAction::CancelEnable("m-1".into())),
                generation: 0,
                state: ArpState::LeaseHeld,
                stopping: false,
                result: Err("gateway timeout".into()),
                connected: false,
                capabilities: None,
                pending_enable: Some("m-1".into()),
                handback: None,
                stop_unconfirmed: false,
                refused: false,
                stop_id: None,
            },
            now,
        );
        panel.render(&mut cx, now);
        let status = text(&cx, &panel, ids!(control_status));
        assert!(status.contains("手臂模式切换超时"), "{status:?}");
        assert_no_english_buttons("arm mode timeout error", &status);

        panel.enable_withdraw = (ENABLE_WITHDRAW_TRIES, None);
        panel.apply_control_update(
            ControlUpdate {
                action: Some(ControlAction::CancelEnable("m-1".into())),
                generation: 0,
                state: ArpState::LeaseHeld,
                stopping: false,
                result: Err("gateway timeout".into()),
                connected: false,
                capabilities: None,
                pending_enable: Some("m-1".into()),
                handback: None,
                stop_unconfirmed: false,
                refused: false,
                stop_id: None,
            },
            now,
        );
        panel.render(&mut cx, now);
        let status = text(&cx, &panel, ids!(control_status));
        assert!(
            status.contains("站立 / 复位") && status.contains("释放控制权"),
            "{status:?}"
        );
        assert_no_english_buttons("arm mode timeout withdraw failure", &status);

        // 4. Handback control status (in-progress + already returned) & refusal.
        panel.apply_control_update(
            ControlUpdate {
                action: Some(ControlAction::Handback),
                generation: 0,
                state: ArpState::LeaseHeld,
                stopping: false,
                result: Ok(()),
                connected: false,
                capabilities: None,
                pending_enable: None,
                handback: Some(dorobot_studio_core::arp_backend::HandbackStarted {
                    handback_id: Some("hb-1".into()),
                }),
                stop_unconfirmed: false,
                refused: false,
                stop_id: None,
            },
            now,
        );
        panel.render(&mut cx, now);
        let status = text(&cx, &panel, ids!(control_status));
        assert!(status.contains("正在将机械臂交还给机器人控制器"), "{status:?}");
        assert_no_english_buttons("handback starting", &status);

        panel.handback_id = None;
        panel.apply_control_update(
            ControlUpdate {
                action: Some(ControlAction::Handback),
                generation: 0,
                state: ArpState::LeaseHeld,
                stopping: false,
                result: Ok(()),
                connected: false,
                capabilities: None,
                pending_enable: None,
                handback: Some(dorobot_studio_core::arp_backend::HandbackStarted {
                    handback_id: None,
                }),
                stop_unconfirmed: false,
                refused: false,
                stop_id: None,
            },
            now,
        );
        panel.render(&mut cx, now);
        assert_eq!(
            text(&cx, &panel, ids!(control_status)),
            "机械臂已由机器人控制器接管"
        );

        let err = panel.return_arm(now).unwrap_err();
        panel.message = err;
        panel.render(&mut cx, now);
        let msg = text(&cx, &panel, ids!(message));
        assert!(msg.contains("交还机械臂") && msg.contains("站立 / 复位"), "{msg:?}");
        assert_no_english_buttons("return_arm refusal", &msg);

        // 5. Gate latch with error + E-stop robot_state_refusal + gesture refusal.
        panel.follow_gate_latch(&mut cx);
        panel.render(&mut cx, now);
        let msg = text(&cx, &panel, ids!(message));
        assert!(msg.contains("站立 / 复位"), "{msg:?}");
        assert_no_english_buttons("follow_gate_latch", &msg);

        panel.apply_robot_state(&mut cx, latched(Some("confirmed")), now);
        if let Some(refusal) = panel.model.robot_state_refusal(now) {
            panel.message = refusal.into();
            panel.render(&mut cx, now);
            let msg = text(&cx, &panel, ids!(message));
            assert!(msg.contains("站立 / 复位"), "{msg:?}");
            assert_no_english_buttons("robot_state_refusal estopped", &msg);
        }

        let (mut cx, mut panel, uuid) = panel_in(GuidedState::Uploading, now);
        panel.language = Language::Chinese;
        panel.apply_recorder_status(episode_status(RecorderState::Uploading, &uuid), now);
        let event: XrGestureEvent = serde_json::from_value(serde_json::json!({
            "gesture": "RECORD_TOGGLE",
            "confidence": 1.0,
            "target_type": "recorder",
            "origin": "button",
            "context": {
                "recorder_state": "UPLOADING",
                "episode_uuid": uuid
            },
            "pressed_ns": 1,
            "fired_ns": 2
        }))
        .unwrap();
        let refusal = panel
            .gesture_command(&event, Some(2), now)
            .unwrap_err()
            .expect("expected localized refusal");
        assert!(refusal.contains("当前状态无可执行的动作"), "{refusal:?}");
        assert!(!refusal.contains("nothing to do"), "{refusal:?}");
        panel.message = refusal;
        panel.render(&mut cx, now);
        let msg = text(&cx, &panel, ids!(message));
        assert_no_english_buttons("gesture refusal", &msg);
    }
}
