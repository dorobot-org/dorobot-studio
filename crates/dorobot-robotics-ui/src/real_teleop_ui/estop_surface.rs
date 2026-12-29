//! Raw mouse / multi-touch E-Stop pointer preemption tracker.
//!
//! Ported from `plugins/orchestration/src/screen.rs::OrchestrationPage::follow`:
//! any primary mouse down or touch start landing inside an E-Stop rect stops the
//! robot in that very event (even while a modal, drop-down sweep lock, or scroll
//! gesture is active), while spoiling recovery prompt confirmation if covered.

use makepad_widgets::{
    event::{DigitId, TouchPoint, TouchState},
    *,
};

struct Pointer {
    digit: DigitId,
    on_estop: bool,
    confirms: Option<String>,
}

#[derive(Default)]
pub struct EstopPreemptTracker {
    pointers: Vec<Pointer>,
}

impl EstopPreemptTracker {
    pub fn drop_lifted_unseen(&mut self, event: &Event) {
        let mouse: DigitId = live_id!(mouse).into();
        match event {
            Event::MouseDown(down) if down.button.is_primary() => {
                self.pointers.retain(|pointer| pointer.digit != mouse);
            }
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

    pub fn follow(
        &mut self,
        cx: &Cx,
        event: &Event,
        estop_rects: &[Rect],
        drawn_prompt: Option<String>,
    ) -> (bool, Option<String>) {
        let over = |at: Vec2d| estop_rects.iter().any(|rect| rect.contains(at));
        let mouse: DigitId = live_id!(mouse).into();
        let mut landed: Vec<(DigitId, Vec2d, bool)> = Vec::new();
        let mut lifted: Vec<(DigitId, Option<Vec2d>)> = Vec::new();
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
                        TouchState::Stable if !known => self.pointers.push(Pointer {
                            digit,
                            on_estop: false,
                            confirms: None,
                        }),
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
                drawn_prompt.clone()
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

    pub fn spoil(&mut self, which: impl Fn(DigitId) -> bool) {
        for pointer in self.pointers.iter_mut().filter(|it| which(it.digit)) {
            pointer.confirms = None;
        }
    }

    pub fn forget(&mut self, which: impl Fn(DigitId) -> bool) {
        self.spoil(&which);
        for pointer in self.pointers.iter_mut().filter(|it| which(it.digit)) {
            pointer.on_estop = false;
        }
    }

    pub fn holds_estop(&self) -> bool {
        self.pointers.iter().any(|pointer| pointer.on_estop)
    }
}
