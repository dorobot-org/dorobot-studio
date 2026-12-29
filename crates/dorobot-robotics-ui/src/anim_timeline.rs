//! Animation-editor-style scrubbable playback timeline (`G53`) for `Section::Data`.
//!
//! Features:
//! - Transport bar: JumpStart (`|<`), StepBack (`-1f`), Play/Pause, StepForward (`+1f`),
//!   JumpEnd (`>|`), monospace timecode + frame readout, speed pills (`0.5x / 1x / 2x`),
//!   Mark In (`I`), Mark Out (`O`), Enable toggle (`E`).
//! - Interactive GPU-drawn ruler + track canvas with adaptive frame/time ticks, dimmed
//!   trimmed regions, engineering-blue active range, draggable In/Out grip handles,
//!   and continuous Playhead scrubbing needle synchronized with 3D URDF + curves + 3 RGB cams.

use makepad_widgets::*;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    set_type_default() do #(DrawAnimQuad::script_shader(vm)) {
        ..mod.draw.DrawQuad
        pixel: fn() {
            return self.color
        }
    }

    mod.widgets.AnimTimelineBarBase = #(AnimTimelineBar::register_widget(vm))
    mod.widgets.AnimTimelineBar = set_type_default() do mod.widgets.AnimTimelineBarBase {
        width: Fill
        height: 92
        flow: Down
        show_bg: true
        draw_bg +: {
            light: instance(1.0)
            pixel: fn() {
                let bg = mix(#x181C22, #xF4F6FA, self.light)
                let top_line = mix(#x303846, #xCBD4E1, self.light)
                let p = self.pos * self.rect_size
                return mix(bg, top_line, step(p.y, 1.0))
            }
        }
        draw_text +: {
            text_style: mod.widgets.robotics.Text{font_size: 10.0}
            color: #x4B5563
        }

        anim_transport_row := View {
            width: Fill
            height: 34
            flow: Right
            spacing: 4
            align: Align{y: 0.5}
            padding: Inset{left: 8 right: 8 top: 3 bottom: 3}

            anim_btn_start := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 6 right: 6 top: 0 bottom: 0} text: "|<"}
            anim_btn_prev := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 6 right: 6 top: 0 bottom: 0} text: "-1f"}
            anim_btn_play := mod.widgets.robotics.Primary{width: Fit height: 26 min_height: 26 padding: Inset{left: 10 right: 10 top: 0 bottom: 0} text: "▶ 播放"}
            anim_btn_next := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 6 right: 6 top: 0 bottom: 0} text: "+1f"}
            anim_btn_end := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 6 right: 6 top: 0 bottom: 0} text: ">|"}

            View{width: 12 height: 1}
            anim_timecode_lbl := mod.widgets.robotics.Caption{width: Fit height: Fit max_lines: 1 text: "00:00.00 · F 000/000 · 30fps"}
            View{width: Fill height: 1}

            anim_speed_05x := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "0.5x"}
            anim_speed_1x := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "1x"}
            anim_speed_2x := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "2x"}

            View{width: 12 height: 1}
            anim_btn_in := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "入点 I"}
            anim_btn_out := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "出点 O"}
            anim_btn_enable := mod.widgets.robotics.Action{width: Fit height: 26 min_height: 26 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "启用 E"}
        }

        anim_canvas := View {
            width: Fill
            height: 58
            flow: Down
            cursor: MouseCursor.Hand
            padding: Inset{left: 10 right: 10 top: 0 bottom: 6}

            anim_ruler := View {
                width: Fill
                height: 22
                show_bg: false
            }
            anim_track := View {
                width: Fill
                height: 30
                show_bg: false
            }
        }
    }
}

#[derive(Script, ScriptHook)]
#[repr(C)]
pub struct DrawAnimQuad {
    #[deref]
    draw_super: DrawQuad,
    #[live]
    color: Vec4f,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    Playhead,
    TrimIn,
    TrimOut,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum AnimTimelineAction {
    JumpStart,
    JumpEnd,
    StepFrame(i32),
    TogglePlay,
    SeekFrame(usize),
    ScrubStart,
    ScrubEnd,
    SetSpeed(f64),
    SetTrimInFrame(usize),
    SetTrimOutFrame(usize),
    MarkInHere,
    MarkOutHere,
    ToggleEnable,
    #[default]
    None,
}

/// Pure helper mapping an absolute pointer X coordinate inside a track rect to a clamped frame index.
pub fn x_to_frame(abs_x: f64, rect_x: f64, rect_w: f64, total_frames: usize) -> usize {
    if total_frames <= 1 || rect_w <= 0.0 {
        return 0;
    }
    let ratio = ((abs_x - rect_x) / rect_w).clamp(0.0, 1.0);
    (ratio * (total_frames - 1) as f64).round() as usize
}

/// Pure helper mapping a frame index to normalized track ratio `[0.0, 1.0]`.
pub fn frame_to_ratio(frame: usize, total_frames: usize) -> f64 {
    if total_frames <= 1 {
        return 0.0;
    }
    (frame.min(total_frames - 1) as f64) / ((total_frames - 1) as f64)
}

/// Pure helper formatting `mm:ss:ff (s.ss s) · F cur/total · fps`.
pub fn format_timecode(frame: usize, total_frames: usize, fps: f64) -> String {
    let safe_fps = if fps.is_finite() && fps > 0.5 { fps } else { 30.0 };
    let sec_total = frame as f64 / safe_fps;
    let mins = (sec_total / 60.0).floor() as u32;
    let secs = (sec_total % 60.0).floor() as u32;
    let fps_i = safe_fps.round().max(1.0) as u32;
    let sub_f = (frame as u32) % fps_i;
    format!(
        "{mins:02}:{secs:02}:{sub_f:02} ({sec_total:.2}s) · F {frame:03}/{total_frames:03} · {fps_i}fps"
    )
}

const LABEL_W_PX: f64 = 72.0;

/// Pure helper computing non-overlapping major ruler labels `(frame, local_x, label)`.
pub fn compute_major_ruler_labels(total: usize, fps: f64, track_w: f64) -> Vec<(usize, f64, String)> {
    const MIN_LABEL_GAP_PX: f64 = 74.0;
    if total == 0 || track_w <= 0.0 {
        return Vec::new();
    }
    let max_idx = total.saturating_sub(1).max(1);
    let safe_fps = if fps.is_finite() && fps > 0.5 { fps } else { 30.0 };
    let approx_px_per_frame = track_w / max_idx as f64;
    let major_step = if approx_px_per_frame >= 18.0 {
        5usize
    } else if approx_px_per_frame >= 8.0 {
        10usize
    } else if approx_px_per_frame >= 3.0 {
        (safe_fps.round() as usize).max(15)
    } else {
        ((safe_fps * 2.0).round() as usize).max(30)
    };
    let final_lx = (track_w - LABEL_W_PX).max(0.0);
    let fmt = |f: usize| -> String {
        let secs = f as f64 / safe_fps;
        format!("{secs:.2}s ({f}f)")
    };
    let mut out = Vec::new();
    out.push((0, 0.0, fmt(0)));
    let mut last_lx = 0.0_f64;
    for f in 1..total.saturating_sub(1) {
        if f % major_step == 0 {
            let lx = (frame_to_ratio(f, total) * track_w + 3.0)
                .min(final_lx)
                .max(0.0);
            if lx >= last_lx + MIN_LABEL_GAP_PX && lx + MIN_LABEL_GAP_PX <= final_lx {
                out.push((f, lx, fmt(f)));
                last_lx = lx;
            }
        }
    }
    if total > 1 && final_lx >= MIN_LABEL_GAP_PX {
        let end_f = total - 1;
        out.push((end_f, final_lx, fmt(end_f)));
    }
    out
}

#[derive(Script, Widget)]
pub struct AnimTimelineBar {
    #[deref]
    view: View,
    #[live]
    draw_quad: DrawAnimQuad,
    #[live]
    draw_text: DrawText,
    #[rust]
    current_frame: usize,
    #[rust]
    total_frames: usize,
    #[rust]
    fps: f64,
    #[rust]
    trim_start: usize,
    #[rust]
    trim_end: usize,
    #[rust]
    playing: bool,
    #[rust]
    speed: f64,
    #[rust]
    enabled: bool,
    #[rust]
    light_mode: bool,
    #[rust]
    en_lang: bool,
    #[rust]
    drag: Option<DragMode>,
    #[rust]
    applied_light: Option<bool>,
}

impl ScriptHook for AnimTimelineBar {
    fn on_after_apply(
        &mut self,
        _vm: &mut ScriptVm,
        apply: &Apply,
        _scope: &mut Scope,
        _value: ScriptValue,
    ) {
        if apply.is_reload() {
            self.applied_light = None;
        }
        if self.fps <= 0.0 {
            self.fps = 30.0;
        }
        if self.speed <= 0.0 {
            self.speed = 1.0;
        }
    }
}

impl AnimTimelineBar {
    #[allow(clippy::too_many_arguments)]
    pub fn set_state(
        &mut self,
        cx: &mut Cx,
        current_frame: usize,
        total_frames: usize,
        fps: f64,
        trim_start: usize,
        trim_end: usize,
        playing: bool,
        speed: f64,
        enabled: bool,
        light: bool,
        en: bool,
    ) {
        let safe_fps = if fps.is_finite() && fps > 0.5 { fps } else { 30.0 };
        let clamped_total = total_frames;
        let clamped_end = trim_end.clamp(0, clamped_total);
        let clamped_start = trim_start.min(clamped_end.saturating_sub(1));
        let clamped_cur = if clamped_total == 0 {
            0
        } else {
            current_frame.min(clamped_total - 1)
        };
        let changed = self.current_frame != clamped_cur
            || self.total_frames != clamped_total
            || (self.fps - safe_fps).abs() > 0.01
            || self.trim_start != clamped_start
            || self.trim_end != clamped_end
            || self.playing != playing
            || (self.speed - speed).abs() > 0.01
            || self.enabled != enabled
            || self.light_mode != light
            || self.en_lang != en;

        self.current_frame = clamped_cur;
        self.total_frames = clamped_total;
        self.fps = safe_fps;
        self.trim_start = clamped_start;
        self.trim_end = clamped_end;
        self.playing = playing;
        self.speed = if speed.is_finite() && speed > 0.0 { speed } else { 1.0 };
        self.enabled = enabled;
        self.light_mode = light;
        self.en_lang = en;

        if self.applied_light != Some(light) {
            self.applied_light = Some(light);
            let l = if light { 1.0f64 } else { 0.0f64 };
            script_apply_eval!(cx, self.view, { draw_bg +: { light: #(l) } });
        }

        if changed {
            let play_txt = match (playing, en) {
                (true, true) => "⏸ Pause",
                (true, false) => "⏸ 暂停",
                (false, true) => "▶ Play",
                (false, false) => "▶ 播放",
            };
            self.view.button(cx, ids!(anim_btn_play)).set_text(cx, play_txt);
            self.view
                .label(cx, ids!(anim_timecode_lbl))
                .set_text(cx, &format_timecode(self.current_frame, self.total_frames, self.fps));
            self.view
                .button(cx, ids!(anim_btn_in))
                .set_text(cx, if en { "In (I)" } else { "入点 I" });
            self.view
                .button(cx, ids!(anim_btn_out))
                .set_text(cx, if en { "Out (O)" } else { "出点 O" });
            self.view.button(cx, ids!(anim_btn_enable)).set_text(
                cx,
                match (enabled, en) {
                    (true, true) => "Enabled (E)",
                    (true, false) => "启用 E",
                    (false, true) => "Disabled (E)",
                    (false, false) => "禁用 E",
                },
            );
            for (path, target) in [
                (ids!(anim_speed_05x), 0.5_f64),
                (ids!(anim_speed_1x), 1.0_f64),
                (ids!(anim_speed_2x), 2.0_f64),
            ] {
                let b = self.view.widget(cx, path);
                crate::style::set_toggle_active(cx, &b, (self.speed - target).abs() < 0.05);
            }
            self.view.redraw(cx);
        }
    }

    fn emit_drag_frame(&mut self, cx: &mut Cx, abs_x: f64, rect: Rect) {
        if self.total_frames == 0 || rect.size.x <= 1.0 {
            return;
        }
        let f = x_to_frame(abs_x, rect.pos.x, rect.size.x, self.total_frames);
        match self.drag {
            Some(DragMode::TrimIn) => {
                let max_in = self.trim_end.saturating_sub(2);
                let clamped = f.min(max_in);
                self.trim_start = clamped;
                cx.widget_action(self.widget_uid(), AnimTimelineAction::SetTrimInFrame(clamped));
            }
            Some(DragMode::TrimOut) => {
                let exclusive = (f + 1).min(self.total_frames);
                let min_out = (self.trim_start + 2).min(self.total_frames);
                let clamped = exclusive.max(min_out);
                self.trim_end = clamped;
                cx.widget_action(self.widget_uid(), AnimTimelineAction::SetTrimOutFrame(clamped));
            }
            Some(DragMode::Playhead) | None => {
                self.current_frame = f;
                cx.widget_action(self.widget_uid(), AnimTimelineAction::SeekFrame(f));
            }
        }
        self.view
            .label(cx, ids!(anim_timecode_lbl))
            .set_text(cx, &format_timecode(self.current_frame, self.total_frames, self.fps));
        self.view.redraw(cx);
    }

    fn draw_ruler_and_track(&mut self, cx: &mut Cx2d) {
        let ruler_rect = self.view.view(cx, ids!(anim_ruler)).area().rect(cx);
        let track_rect = self.view.view(cx, ids!(anim_track)).area().rect(cx);
        if track_rect.size.x <= 4.0 || track_rect.size.y <= 4.0 {
            return;
        }
        let light = self.light_mode;
        let track_bg = if light {
            vec4(0.875, 0.898, 0.929, 1.0)
        } else {
            vec4(0.155, 0.178, 0.215, 1.0)
        };
        let dim_bg = if light {
            vec4(0.75, 0.78, 0.82, 0.65)
        } else {
            vec4(0.05, 0.06, 0.08, 0.65)
        };
        let active_bg = if self.enabled {
            vec4(0.145, 0.341, 0.655, 0.85) // #2557A7 engineering blue
        } else {
            vec4(0.45, 0.48, 0.53, 0.65)
        };
        let tick_major = if light {
            vec4(0.35, 0.40, 0.47, 1.0)
        } else {
            vec4(0.62, 0.68, 0.76, 1.0)
        };
        let tick_minor = if light {
            vec4(0.60, 0.65, 0.71, 0.9)
        } else {
            vec4(0.35, 0.40, 0.48, 0.9)
        };
        self.draw_text.color = if light {
            vec4(0.294, 0.333, 0.388, 1.0)
        } else {
            vec4(0.659, 0.702, 0.761, 1.0)
        };
        let handle_col = if light {
            vec4(0.086, 0.243, 0.478, 1.0)
        } else {
            vec4(0.376, 0.647, 0.980, 1.0)
        };
        let playhead_col = if light {
            vec4(0.843, 0.145, 0.188, 1.0) // crisp crimson playhead needle
        } else {
            vec4(1.0, 0.35, 0.32, 1.0)
        };

        // 1. Track base groove
        self.draw_quad.color = track_bg;
        self.draw_quad.draw_abs(cx, track_rect);

        if self.total_frames == 0 {
            return;
        }

        // 2. Adaptive ruler ticks & labels
        let total = self.total_frames;
        let max_idx = total.saturating_sub(1).max(1);
        let safe_fps = self.fps.max(1.0);
        let approx_px_per_frame = track_rect.size.x / max_idx as f64;
        let major_step = if approx_px_per_frame >= 18.0 {
            5usize
        } else if approx_px_per_frame >= 8.0 {
            10usize
        } else if approx_px_per_frame >= 3.0 {
            (safe_fps.round() as usize).max(15)
        } else {
            ((safe_fps * 2.0).round() as usize).max(30)
        };
        let minor_step = (major_step / 2).max(1);

        if ruler_rect.size.y > 4.0 {
            let mut f = 0usize;
            while f < total {
                let x = track_rect.pos.x + frame_to_ratio(f, total) * track_rect.size.x;
                let is_major = f % major_step == 0 || f + 1 == total;
                if is_major {
                    self.draw_quad.color = tick_major;
                    self.draw_quad.draw_abs(
                        cx,
                        Rect {
                            pos: dvec2(x - 0.5, ruler_rect.pos.y + ruler_rect.size.y - 9.0),
                            size: dvec2(1.0, 9.0),
                        },
                    );
                } else if f % minor_step == 0 {
                    self.draw_quad.color = tick_minor;
                    self.draw_quad.draw_abs(
                        cx,
                        Rect {
                            pos: dvec2(x - 0.5, ruler_rect.pos.y + ruler_rect.size.y - 5.0),
                            size: dvec2(1.0, 5.0),
                        },
                    );
                } else if total <= 90 {
                    self.draw_quad.color = tick_minor;
                    self.draw_quad.draw_abs(
                        cx,
                        Rect {
                            pos: dvec2(x - 0.5, ruler_rect.pos.y + ruler_rect.size.y - 2.5),
                            size: dvec2(1.0, 2.5),
                        },
                    );
                }
                f += 1;
            }
            let playhead_x = track_rect.pos.x + frame_to_ratio(self.current_frame, total) * track_rect.size.x;
            for (_, local_x, label) in compute_major_ruler_labels(total, safe_fps, track_rect.size.x) {
                let lx = track_rect.pos.x + local_x;
                let center_x = lx + LABEL_W_PX * 0.5;
                if (center_x - playhead_x).abs() < LABEL_W_PX * 0.52 && local_x > 2.0 {
                    continue;
                }
                self.draw_text.draw_abs(
                    cx,
                    dvec2(lx, ruler_rect.pos.y + 2.0),
                    &label,
                );
            }
        }

        // 3. In/Out active range band & trimmed dimmed sides
        let in_f = self.trim_start.min(total.saturating_sub(1));
        let out_f = self.trim_end.saturating_sub(1).clamp(in_f, total.saturating_sub(1));
        let x_in = track_rect.pos.x + frame_to_ratio(in_f, total) * track_rect.size.x;
        let x_out = track_rect.pos.x + frame_to_ratio(out_f, total) * track_rect.size.x;

        if x_in > track_rect.pos.x {
            self.draw_quad.color = dim_bg;
            self.draw_quad.draw_abs(
                cx,
                Rect {
                    pos: track_rect.pos,
                    size: dvec2(x_in - track_rect.pos.x, track_rect.size.y),
                },
            );
        }
        let right_edge = track_rect.pos.x + track_rect.size.x;
        if x_out < right_edge {
            self.draw_quad.color = dim_bg;
            self.draw_quad.draw_abs(
                cx,
                Rect {
                    pos: dvec2(x_out, track_rect.pos.y),
                    size: dvec2(right_edge - x_out, track_rect.size.y),
                },
            );
        }
        self.draw_quad.color = active_bg;
        self.draw_quad.draw_abs(
            cx,
            Rect {
                pos: dvec2(x_in, track_rect.pos.y + 3.0),
                size: dvec2((x_out - x_in).max(2.0), (track_rect.size.y - 6.0).max(2.0)),
            },
        );

        // 4. Trim In / Out grip handles (8px wide)
        self.draw_quad.color = if self.drag == Some(DragMode::TrimIn) {
            vec4(0.95, 0.65, 0.12, 1.0)
        } else {
            handle_col
        };
        self.draw_quad.draw_abs(
            cx,
            Rect {
                pos: dvec2((x_in - 3.0).max(track_rect.pos.x), track_rect.pos.y),
                size: dvec2(6.0, track_rect.size.y),
            },
        );
        self.draw_quad.color = if self.drag == Some(DragMode::TrimOut) {
            vec4(0.95, 0.65, 0.12, 1.0)
        } else {
            handle_col
        };
        self.draw_quad.draw_abs(
            cx,
            Rect {
                pos: dvec2((x_out - 3.0).min(right_edge - 6.0).max(track_rect.pos.x), track_rect.pos.y),
                size: dvec2(6.0, track_rect.size.y),
            },
        );

        // 5. Full-height Playhead cap + crisp needle spanning ruler & track
        let px = track_rect.pos.x + frame_to_ratio(self.current_frame, total) * track_rect.size.x;
        let top_y = if ruler_rect.size.y > 4.0 {
            ruler_rect.pos.y
        } else {
            track_rect.pos.y
        };
        let full_h = (track_rect.pos.y + track_rect.size.y) - top_y;
        self.draw_quad.color = playhead_col;
        self.draw_quad.draw_abs(
            cx,
            Rect {
                pos: dvec2((px - 5.0).max(track_rect.pos.x), top_y),
                size: dvec2(10.0, 6.0),
            },
        );
        self.draw_quad.draw_abs(
            cx,
            Rect {
                pos: dvec2(px - 1.0, top_y),
                size: dvec2(2.0, full_h.max(track_rect.size.y)),
            },
        );
    }
}

impl Widget for AnimTimelineBar {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let actions = cx.capture_actions(|cx| {
            self.view.handle_event(cx, event, scope);
        });
        let uid = self.widget_uid();
        if self.view.button(cx, ids!(anim_btn_start)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::JumpStart);
        }
        if self.view.button(cx, ids!(anim_btn_prev)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::StepFrame(-1));
        }
        if self.view.button(cx, ids!(anim_btn_play)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::TogglePlay);
        }
        if self.view.button(cx, ids!(anim_btn_next)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::StepFrame(1));
        }
        if self.view.button(cx, ids!(anim_btn_end)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::JumpEnd);
        }
        if self.view.button(cx, ids!(anim_speed_05x)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::SetSpeed(0.5));
        }
        if self.view.button(cx, ids!(anim_speed_1x)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::SetSpeed(1.0));
        }
        if self.view.button(cx, ids!(anim_speed_2x)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::SetSpeed(2.0));
        }
        if self.view.button(cx, ids!(anim_btn_in)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::MarkInHere);
        }
        if self.view.button(cx, ids!(anim_btn_out)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::MarkOutHere);
        }
        if self.view.button(cx, ids!(anim_btn_enable)).clicked(&actions) {
            cx.widget_action(uid, AnimTimelineAction::ToggleEnable);
        }

        let canvas_area = self.view.view(cx, ids!(anim_canvas)).area();
        let track_rect = self.view.view(cx, ids!(anim_track)).area().rect(cx);
        match event.hits_with_capture_overload(cx, canvas_area, self.drag.is_some()) {
            Hit::FingerDown(fe) => {
                if self.total_frames > 0 && track_rect.size.x > 1.0 {
                    let in_f = self.trim_start.min(self.total_frames.saturating_sub(1));
                    let out_f = self
                        .trim_end
                        .saturating_sub(1)
                        .clamp(in_f, self.total_frames.saturating_sub(1));
                    let x_in = track_rect.pos.x + frame_to_ratio(in_f, self.total_frames) * track_rect.size.x;
                    let x_out = track_rect.pos.x + frame_to_ratio(out_f, self.total_frames) * track_rect.size.x;
                    let on_track_band = fe.abs.y >= track_rect.pos.y - 4.0;
                    let mode = if on_track_band && (fe.abs.x - x_in).abs() <= 8.0 {
                        DragMode::TrimIn
                    } else if on_track_band && (fe.abs.x - x_out).abs() <= 8.0 {
                        DragMode::TrimOut
                    } else {
                        DragMode::Playhead
                    };
                    self.drag = Some(mode);
                    cx.set_key_focus(canvas_area);
                    if mode == DragMode::Playhead {
                        cx.widget_action(uid, AnimTimelineAction::ScrubStart);
                    }
                    self.emit_drag_frame(cx, fe.abs.x, track_rect);
                }
            }
            Hit::FingerMove(fe) if self.drag.is_some() => {
                self.emit_drag_frame(cx, fe.abs.x, track_rect);
            }
            Hit::FingerUp(_) => {
                if let Some(mode) = self.drag.take() {
                    if mode == DragMode::Playhead {
                        cx.widget_action(uid, AnimTimelineAction::ScrubEnd);
                    }
                    self.view.redraw(cx);
                }
            }
            _ => {}
        }
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        let _ = self.view.draw_walk(cx, scope, walk);
        self.draw_ruler_and_track(cx);
        DrawStep::done()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anim_timeline_math_and_timecode_formatting() {
        assert_eq!(x_to_frame(0.0, 10.0, 440.0, 45), 0);
        assert_eq!(x_to_frame(230.0, 10.0, 440.0, 45), 22);
        assert_eq!(x_to_frame(450.0, 10.0, 440.0, 45), 44);
        assert_eq!(x_to_frame(999.0, 10.0, 440.0, 45), 44);
        assert_eq!(x_to_frame(50.0, 10.0, 0.0, 45), 0);

        assert!((frame_to_ratio(0, 45) - 0.0).abs() < 1e-9);
        assert!((frame_to_ratio(22, 45) - 0.5).abs() < 1e-9);
        assert!((frame_to_ratio(44, 45) - 1.0).abs() < 1e-9);

        assert_eq!(format_timecode(0, 45, 30.0), "00:00:00 (0.00s) · F 000/045 · 30fps");
        assert_eq!(format_timecode(19, 45, 30.0), "00:00:19 (0.63s) · F 019/045 · 30fps");
        assert_eq!(format_timecode(30, 45, 30.0), "00:01:00 (1.00s) · F 030/045 · 30fps");
        assert_eq!(format_timecode(44, 45, 30.0), "00:01:14 (1.47s) · F 044/045 · 30fps");
    }

    #[test]
    fn red_green_r07_ruler_labels_never_collide_on_45f_84f_124f() {
        for (total, fps) in [(45usize, 30.0), (84, 20.0), (124, 30.0)] {
            for width in [320.0_f64, 560.0, 960.0] {
                let labels = compute_major_ruler_labels(total, fps, width);
                assert_eq!(labels.first().map(|l| l.0), Some(0));
                assert_eq!(labels.last().map(|l| l.0), Some(total - 1));
                for pair in labels.windows(2) {
                    assert!(
                        pair[1].1 - pair[0].1 >= 74.0,
                        "collision for total={total} fps={fps} w={width}: {pair:?}"
                    );
                }
            }
        }
    }
}
