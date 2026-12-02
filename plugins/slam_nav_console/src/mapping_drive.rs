use dorobot_studio_plugin::{makepad_platform::event::DigitId, *};

use super::backend::{Direction, DriveHold, DriveSource};

const BUTTONS: [(&[LiveId], Direction); 4] = [
    (ids!(drive_forward), Direction::Forward),
    (ids!(drive_reverse), Direction::Reverse),
    (ids!(drive_left), Direction::Left),
    (ids!(drive_right), Direction::Right),
];

#[derive(Script, ScriptHook, Widget)]
pub struct DrivePad {
    #[deref]
    view: View,
    #[rust]
    source: Option<DriveSource>,
    #[rust]
    held: Option<Held>,
    #[rust]
    heartbeat: Timer,
}

struct Held {
    path: &'static [LiveId],
    digit: DigitId,
    drive: DriveHold,
}

impl DrivePad {
    pub fn set_source(&mut self, cx: &mut Cx, source: Option<DriveSource>) {
        let same = self
            .source
            .as_ref()
            .zip(source.as_ref())
            .is_some_and(|(previous, next)| previous.matches(next));
        if !same {
            self.release(cx);
        }
        self.source = source;

        if self.held.is_some()
            && !self
                .source
                .as_ref()
                .is_some_and(|source| source.ready(false))
        {
            self.release(cx);
        }
        let enabled = self
            .source
            .as_ref()
            .is_some_and(|source| source.ready(self.held.is_none()));
        for (path, _) in BUTTONS {
            self.view.button(cx, path).set_enabled(cx, enabled);
        }
        let can_unlock = self.source.as_ref().is_some_and(DriveSource::can_unlock);
        let unlock = self.view.button(cx, ids!(drive_unlock));
        unlock.set_visible(cx, can_unlock);
        unlock.set_enabled(cx, can_unlock);
        let message = if enabled {
            "Hold a direction to drive the simulator. Release to stop."
        } else if can_unlock {
            "The service has locked teleop."
        } else {
            "Requires a running Mapping simulation and initialized SLAM. Other drive controls must be idle."
        };
        let label = self.view.label(cx, ids!(drive_status));
        if label.text() != message {
            label.set_text(cx, message);
        }
    }

    pub fn release(&mut self, cx: &mut Cx) {
        self.held = None;
        if !self.heartbeat.is_empty() {
            cx.stop_timer(self.heartbeat);
            self.heartbeat = Timer::empty();
        }
    }

    fn captured(&self, cx: &Cx) -> bool {
        let Some(held) = &self.held else {
            return false;
        };
        let area = self.view.widget(cx, held.path).area();
        cx.fingers.find_digit_for_captured_area(area) == Some(held.digit)
    }

    fn begin(&mut self, cx: &mut Cx, actions: &Actions) {
        let Some(source) = self.source.as_ref() else {
            return;
        };
        for (path, direction) in BUTTONS {
            if !self.view.button(cx, path).pressed(actions) {
                continue;
            }
            let area = self.view.widget(cx, path).area();
            if area == Area::Empty {
                continue;
            }
            let Some(digit) = cx.fingers.find_digit_for_captured_area(area) else {
                continue;
            };
            if let Some(drive) = source.hold(direction) {
                self.held = Some(Held { path, digit, drive });
                self.heartbeat = cx.start_interval(0.1);
            }
            return;
        }
    }
}

impl Widget for DrivePad {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let left = match event {
            Event::MouseLeave(_)
            | Event::WindowLostFocus(_)
            | Event::WindowClosed(_)
            | Event::Pause
            | Event::Background
            | Event::ClearHover
            | Event::QuitRequested(_)
            | Event::Shutdown => true,
            Event::FingerCancel(cancelled) => self
                .held
                .as_ref()
                .is_some_and(|held| held.digit == cancelled.digit_id),
            Event::MouseMove(moved) => self.held.as_ref().is_some_and(|held| {
                !self
                    .view
                    .widget(cx, held.path)
                    .area()
                    .rect(cx)
                    .contains(moved.abs)
            }),
            _ => false,
        };
        if left {
            self.release(cx);
        }
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        if self.held.as_ref().is_some_and(|held| {
            let button = self.view.button(cx, held.path);
            button.clicked(&actions) || button.released(&actions)
        }) {
            self.release(cx);
        }
        if self.heartbeat.is_event(event).is_some()
            && (!self.captured(cx) || !self.held.as_ref().is_some_and(|held| held.drive.renew()))
        {
            self.release(cx);
        }
        if self.held.is_none() && matches!(event, Event::MouseDown(_) | Event::TouchUpdate(_)) {
            self.begin(cx, &actions);
        }
        cx.extend_actions(actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.view.draw_walk(cx, scope, walk)
    }
}
