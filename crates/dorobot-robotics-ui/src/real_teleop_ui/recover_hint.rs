//! P0-C rendered recovery prompt gate widget.
//!
//! Ported from `plugins/orchestration/src/screen.rs::RecoverHint`: records `drawn`
//! ONLY during a draw pass while visible. A confirming click on E-Stop requires
//! `drawn_prompt()` to equal the exact active recovery prompt id.

use makepad_widgets::*;

#[derive(Script, ScriptHook, Widget)]
pub struct RecoverHint {
    #[deref]
    view: View,
    #[rust]
    prompt: Option<String>,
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
    fn mark_drawn(&mut self) {
        if self.view.visible {
            self.drawn.clone_from(&self.prompt);
        }
    }

    pub fn show(&mut self, cx: &mut Cx, prompt: Option<&str>) {
        if prompt.is_none() {
            self.drawn = None;
        }
        if self.prompt.as_deref() != prompt {
            self.drawn = None;
            self.prompt = prompt.map(str::to_owned);
            self.view.set_visible(cx, prompt.is_some());
            self.view.redraw(cx);
        }
    }

    pub fn drawn_prompt(&self) -> Option<String> {
        self.drawn.clone()
    }

    #[cfg(test)]
    pub fn mark_drawn_for_test(&mut self) {
        self.mark_drawn();
    }
}
