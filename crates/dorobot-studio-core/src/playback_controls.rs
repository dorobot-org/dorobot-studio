//! Playback Controls Widget for Footer

use makepad_app_shell::theme::get_global_dark_mode;
use makepad_widgets::*;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    mod.widgets.PlaybackControlsBase = #(PlaybackControls::register_widget(vm))
    mod.widgets.PlaybackControls = set_type_default() do mod.widgets.PlaybackControlsBase{
        width: Fill
        height: Fill
        flow: Down
        padding: 8
        spacing: 6

        show_bg: true
        draw_bg +: {
            dark_mode: instance(0.0)
            pixel: fn() {
                let light_bg = vec4(1.000, 1.000, 1.000, 1.0)
                let dark_bg = vec4(0.110, 0.110, 0.118, 1.0)
                return mix(light_bg, dark_bg, self.dark_mode)
            }
        }

        // Playback buttons row
        buttons_row := View{
            width: Fill
            height: Fit
            flow: Right
            spacing: 6
            align: Align{x: 0.5 y: 0.5}

            step_back_btn := Button{
                width: 44
                height: 44
                text: "‹"
                draw_bg +: {
                    dark_mode: instance(0.0)
                    pixel: fn() {
                        let light_bg = vec4(0.898, 0.898, 0.918, 1.0)
                        let dark_bg = vec4(0.220, 0.220, 0.227, 1.0)
                        let base = mix(light_bg, dark_bg, self.dark_mode)
                        let hover_mix = mix(vec4(0.820, 0.820, 0.839, 1.0), vec4(0.220, 0.220, 0.227, 1.0), self.dark_mode)
                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, mod.widgets.nx.BUTTON_RADIUS)
                        sdf.fill(mix(base, hover_mix, self.hover))
                        return sdf.result
                    }
                }
                draw_text +: {
                    text_style: mod.widgets.flex.TEXT_SMALL{}
                    dark_mode: instance(0.0)
                    get_color: fn() {
                        let light_text = vec4(0.110, 0.110, 0.118, 1.0)
                        let dark_text = vec4(0.898, 0.898, 0.918, 1.0)
                        return mix(light_text, dark_text, self.dark_mode)
                    }
                }
            }

            play_btn := Button{
                width: 64
                height: 44
                text: "Play"
                draw_bg +: {
                    color: #x0060CC
                    pixel: fn() {
                        let base = self.color
                        let hover_color = vec4(0.000, 0.329, 0.702, 1.0)
                        let pressed_color = vec4(0.000, 0.278, 0.600, 1.0)
                        let color = mix(base, hover_color, self.hover)
                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, mod.widgets.nx.BUTTON_RADIUS)
                        sdf.fill(mix(color, pressed_color, self.down))
                        return sdf.result
                    }
                }
                draw_text +: {
                    text_style: mod.widgets.flex.TEXT_SMALL{}
                    color: #xFFFFFF
                    get_color: fn() {
                        return vec4(1.000, 1.000, 1.000, 1.0)
                    }
                }
            }

            step_fwd_btn := Button{
                width: 44
                height: 44
                text: "›"
                draw_bg +: {
                    dark_mode: instance(0.0)
                    pixel: fn() {
                        let light_bg = vec4(0.898, 0.898, 0.918, 1.0)
                        let dark_bg = vec4(0.220, 0.220, 0.227, 1.0)
                        let base = mix(light_bg, dark_bg, self.dark_mode)
                        let hover_mix = mix(vec4(0.820, 0.820, 0.839, 1.0), vec4(0.220, 0.220, 0.227, 1.0), self.dark_mode)
                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, mod.widgets.nx.BUTTON_RADIUS)
                        sdf.fill(mix(base, hover_mix, self.hover))
                        return sdf.result
                    }
                }
                draw_text +: {
                    text_style: mod.widgets.flex.TEXT_SMALL{}
                    dark_mode: instance(0.0)
                    get_color: fn() {
                        let light_text = vec4(0.110, 0.110, 0.118, 1.0)
                        let dark_text = vec4(0.898, 0.898, 0.918, 1.0)
                        return mix(light_text, dark_text, self.dark_mode)
                    }
                }
            }
        }

        // Time display row
        time_row := View{
            width: Fill
            height: Fit
            flow: Right
            spacing: 4
            align: Align{x: 0.5}

            current_time := Label{
                draw_text +: {
                    text_style: mod.widgets.flex.TEXT_MONO{}
                    dark_mode: instance(0.0)
                    get_color: fn() {
                        let light_text = vec4(0.110, 0.110, 0.118, 1.0)
                        let dark_text = vec4(0.898, 0.898, 0.918, 1.0)
                        return mix(light_text, dark_text, self.dark_mode)
                    }
                }
                text: "0:00.00"
            }

            slash_label := Label{
                draw_text +: {
                    text_style: mod.widgets.flex.TEXT_SMALL{}
                    dark_mode: instance(0.0)
                    get_color: fn() {
                        let light_text = vec4(0.557, 0.557, 0.576, 1.0)
                        let dark_text = vec4(0.557, 0.557, 0.576, 1.0)
                        return mix(light_text, dark_text, self.dark_mode)
                    }
                }
                text: "/"
            }

            total_time := Label{
                draw_text +: {
                    text_style: mod.widgets.flex.TEXT_MONO{}
                    dark_mode: instance(0.0)
                    get_color: fn() {
                        let light_text = vec4(0.388, 0.388, 0.400, 1.0)
                        let dark_text = vec4(0.557, 0.557, 0.576, 1.0)
                        return mix(light_text, dark_text, self.dark_mode)
                    }
                }
                text: "0:00.00"
            }
        }

        // Speed display row
        speed_row := View{
            width: Fill
            height: Fit
            flow: Right
            spacing: 4
            align: Align{x: 0.5}

            speed_text := Label{
                draw_text +: {
                    text_style: mod.widgets.flex.TEXT_SMALL{}
                    dark_mode: instance(0.0)
                    get_color: fn() {
                        let light_text = vec4(0.557, 0.557, 0.576, 1.0)
                        let dark_text = vec4(0.557, 0.557, 0.576, 1.0)
                        return mix(light_text, dark_text, self.dark_mode)
                    }
                }
                text: "Speed:"
            }

            speed_label := Label{
                draw_text +: {
                    text_style: mod.widgets.flex.TEXT_SMALL{}
                    dark_mode: instance(0.0)
                    get_color: fn() {
                        let light_text = vec4(0.110, 0.110, 0.118, 1.0)
                        let dark_text = vec4(0.898, 0.898, 0.918, 1.0)
                        return mix(light_text, dark_text, self.dark_mode)
                    }
                }
                text: "1.0x"
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum PlaybackAction {
    Play,
    Pause,
    StepForward,
    StepBackward,
    #[default]
    None,
}

#[derive(Script, Widget)]
pub struct PlaybackControls {
    #[deref]
    view: View,

    #[rust]
    is_playing: bool,
    #[rust]
    themed_dark_mode: Option<u64>,
}

impl ScriptHook for PlaybackControls {
    fn on_after_apply(
        &mut self,
        _vm: &mut ScriptVm,
        apply: &Apply,
        _scope: &mut Scope,
        _value: ScriptValue,
    ) {
        if apply.is_reload() {
            self.themed_dark_mode = None;
        }
    }
}

impl Widget for PlaybackControls {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        // Capture actions from child widgets (buttons emit ButtonAction internally)
        let actions = cx.capture_actions(|cx| {
            self.view.handle_event(cx, event, scope);
        });

        // Check button clicks using the clicked() method on captured actions
        if self
            .view
            .button(cx, ids!(buttons_row.play_btn))
            .clicked(&actions)
        {
            self.is_playing = !self.is_playing;
            let action = if self.is_playing {
                PlaybackAction::Play
            } else {
                PlaybackAction::Pause
            };
            cx.widget_action(self.widget_uid(), action);
            let text = if self.is_playing { "Pause" } else { "Play" };
            self.view
                .button(cx, ids!(buttons_row.play_btn))
                .set_text(cx, text);
        }

        if self
            .view
            .button(cx, ids!(buttons_row.step_back_btn))
            .clicked(&actions)
        {
            cx.widget_action(self.widget_uid(), PlaybackAction::StepBackward);
        }

        if self
            .view
            .button(cx, ids!(buttons_row.step_fwd_btn))
            .clicked(&actions)
        {
            cx.widget_action(self.widget_uid(), PlaybackAction::StepForward);
        }
    }

    /// Draws the controls and nothing else.
    ///
    /// There used to be a second path here that pulled the transport state out
    /// of the old viewer's `AppData` during draw. That viewer is gone, and the
    /// screens that remain hold their playback state themselves and push it in
    /// through [`PlaybackControlsRef::set_playing`] — which existed already,
    /// precisely because an owner without `AppData` in scope got a button
    /// labelled "Play" while the episode was playing.
    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        let dm = get_global_dark_mode();
        if self.themed_dark_mode != Some(dm.to_bits()) {
            self.themed_dark_mode = Some(dm.to_bits());
            self.apply_theme(cx, dm);
        }
        self.view.draw_walk(cx, scope, walk)
    }
}

impl PlaybackControls {
    fn apply_theme(&mut self, cx: &mut Cx, dm: f64) {
        script_apply_eval!(cx, self.view, {
            draw_bg +: { dark_mode: #(dm) }
        });

        // Buttons - apply dark_mode to both background and text
        for path in [
            ids!(buttons_row.step_back_btn),
            ids!(buttons_row.step_fwd_btn),
        ] {
            let mut btn = self.view.button(cx, path);
            script_apply_eval!(cx, btn, {
                draw_bg +: { dark_mode: #(dm) }
                draw_text +: { dark_mode: #(dm) }
            });
        }

        // Labels
        for path in [
            ids!(time_row.current_time),
            ids!(time_row.slash_label),
            ids!(time_row.total_time),
            ids!(speed_row.speed_text),
            ids!(speed_row.speed_label),
        ] {
            let mut label = self.view.label(cx, path);
            script_apply_eval!(cx, label, {
                draw_text +: { dark_mode: #(dm) }
            });
        }
    }
}

impl PlaybackControlsRef {
    /// Drive the play/pause label from an owner that has no [`AppData`] in
    /// scope. Without this the widget only learns the transport state during
    /// `draw_walk`, so a screen holding its playback state elsewhere shows a
    /// button labelled "Play" while the episode is playing.
    pub fn set_playing(&self, cx: &mut Cx, playing: bool) {
        let Some(mut inner) = self.borrow_mut() else {
            return;
        };
        if inner.is_playing == playing {
            return;
        }
        inner.is_playing = playing;
        let text = if playing { "Pause" } else { "Play" };
        inner
            .view
            .button(cx, ids!(buttons_row.play_btn))
            .set_text(cx, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_cache_clears_on_reload_but_not_on_eval() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();

        let (controls, source) = cx.with_vm(|vm| {
            crate::register_ui(vm);
            let value = script_eval!(vm, {
                use mod.prelude.widgets.*
                use mod.widgets.*
                PlaybackControls{}
            });
            let widget = WidgetRef::script_from_value(vm, value);
            (widget, value)
        });

        {
            let mut inner = controls.borrow_mut::<PlaybackControls>().unwrap();
            inner.themed_dark_mode = Some(1.0_f64.to_bits());
        }

        // Apply::Eval (used by script_apply_eval!) must keep the cache warm.
        cx.with_vm(|vm| {
            let mut inner = controls.borrow_mut::<PlaybackControls>().unwrap();
            inner.on_after_apply(vm, &Apply::Eval, &mut Scope::empty(), source);
        });
        assert_eq!(
            controls
                .borrow::<PlaybackControls>()
                .unwrap()
                .themed_dark_mode,
            Some(1.0_f64.to_bits())
        );

        // Apply::ScriptReapply (theme reload) must invalidate the cache.
        cx.with_vm(|vm| {
            let mut inner = controls.borrow_mut::<PlaybackControls>().unwrap();
            inner.on_after_apply(vm, &Apply::ScriptReapply, &mut Scope::empty(), source);
        });
        assert_eq!(
            controls
                .borrow::<PlaybackControls>()
                .unwrap()
                .themed_dark_mode,
            None
        );
    }
}
