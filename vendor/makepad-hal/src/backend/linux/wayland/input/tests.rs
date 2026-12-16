//! Pointer and touch events through the handlers that a compositor's events reach, and what they
//! leave in the HAL's queue. The connection is a socket pair that nobody answers.
use super::*;
use crate::{buffers::read_items, HalEvent, Id, TouchPoint};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU32, Ordering};
use wl_pointer::Event as Pointer;
use wl_touch::Event as Touch;

struct Seat {
    state: State,
    conn: Connection,
    qh: QueueHandle<State>,
    touch: wl_touch::WlTouch,
    pointer: wl_pointer::WlPointer,
    seat: wl_seat::WlSeat,
    /// The session that the windows belong to: every test has its own.
    session: u32,
    _queue: EventQueue<State>,
    _peer: UnixStream,
}

impl Seat {
    /// A seat with a pointer and a touchscreen, and `windows` windows without decorations.
    fn new(windows: u32) -> Self {
        static SESSION: AtomicU32 = AtomicU32::new(7000);
        let (ours, peer) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(ours).unwrap();
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let seat: wl_seat::WlSeat = registry.bind(3, 5, &qh, ());
        let state = State {
            shared: Shared::global(),
            conn: conn.clone(),
            qh: qh.clone(),
            compositor: Some(registry.bind(1, 4, &qh, ())),
            wm: Some(registry.bind(2, 1, &qh, ())),
            subcompositor: None,
            shm: None,
            viewporter: None,
            fractional: None,
            decorations: None,
            decoration_palettes: None,
            cursor_manager: None,
            cursor_shape: None,
            cursor_theme: None,
            cursor_theme_attempted: false,
            gestures: None,
            pinch: None,
            constraints: None,
            relative_manager: None,
            relative: None,
            activation: None,
            icons: None,
            seat: Some(seat.clone()),
            pointer: None,
            keyboard_proxy: None,
            touch_proxy: None,
            text_manager: None,
            text: None,
            windows: HashMap::new(),
            frame_timers: HashMap::new(),
            outputs: HashMap::new(),
            input: Input::new().unwrap(),
            selection: selection::Selection::default(),
        };
        let mut it = Self {
            touch: seat.get_touch(&qh, ()),
            pointer: seat.get_pointer(&qh, ()),
            state,
            conn,
            qh,
            seat,
            session: SESSION.fetch_add(1, Ordering::Relaxed),
            _queue: queue,
            _peer: peer,
        };
        for n in 0..windows {
            let key = it.key(n);
            it.state.create(key, 0, Id::NONE, [0.0, 0.0, 800.0, 600.0]);
            it.state.windows.get_mut(&key).unwrap().csd = false;
        }
        it.queued();
        it
    }

    fn key(&self, window: u32) -> Key {
        (self.session, Id::new(window, 1))
    }

    fn surface(&self, window: u32) -> wl_surface::WlSurface {
        self.state.windows[&self.key(window)].surface.clone()
    }

    fn touch(&mut self, event: Touch) {
        State::event(&mut self.state, &self.touch, event, &(), &self.conn, &self.qh);
    }

    fn down_on(&mut self, window: u32, id: i32, x: f64) {
        let surface = self.surface(window);
        self.touch(Touch::Down { serial: 1, time: 0, surface, id, x, y: 20.0 });
    }

    fn down(&mut self, id: i32, x: f64) {
        self.down_on(0, id, x);
    }

    fn motion(&mut self, id: i32, x: f64) {
        self.touch(Touch::Motion { time: 0, id, x, y: 20.0 });
    }

    fn up(&mut self, id: i32) {
        self.touch(Touch::Up { serial: 2, time: 0, id });
    }

    fn frame(&mut self) {
        self.touch(Touch::Frame);
    }

    fn cancel(&mut self) {
        self.touch(Touch::Cancel);
    }

    fn pointer(&mut self, event: Pointer) {
        State::event(&mut self.state, &self.pointer, event, &(), &self.conn, &self.qh);
    }

    fn enter(&mut self, x: f64) {
        self.enter_on(0, x);
    }

    fn enter_on(&mut self, window: u32, x: f64) {
        let surface = self.surface(window);
        self.pointer(Pointer::Enter { serial: 3, surface, surface_x: x, surface_y: 20.0 });
    }

    fn pointer_motion(&mut self, x: f64) {
        self.pointer(Pointer::Motion { time: 0, surface_x: x, surface_y: 20.0 });
    }

    fn button(&mut self, down: bool) {
        let state = if down { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released };
        self.pointer(Pointer::Button { serial: 4, time: 0, button: 0x110, state: WEnum::Value(state) });
    }

    fn leave(&mut self) {
        let surface = self.surface(0);
        self.pointer(Pointer::Leave { serial: 5, surface });
    }

    /// What the HAL's queue got since the last call. Each touch is its id, phase and x, by id.
    fn queued(&mut self) -> Vec<String> {
        let queue = lock(&self.state.shared.inbox).remove(&self.session);
        let mut out = Vec::new();
        let on = |window: Id| match window.index {
            0 => String::new(),
            index => format!("window {index}: "),
        };
        let touches = |window: Id, count: u32, bytes: &[u8], cancel: bool| {
            let mut touches: Vec<TouchPoint> = read_items(bytes, count).collect();
            touches.sort_by_key(|t| t.id);
            let touches: Vec<_> = touches
                .iter()
                .map(|t| {
                    let phase = match t.phase {
                        _ if cancel => "cancel",
                        raw::touch::START => "start",
                        raw::touch::MOVE => "move",
                        raw::touch::STOP => "stop",
                        raw::touch::STABLE => "stable",
                        _ => "?",
                    };
                    format!("{} {phase} {}", t.id, t.x)
                })
                .collect();
            on(window) + &touches.join(", ")
        };
        queue.unwrap_or_default().drain_with(|mut event, payload| {
            event.data.off = 0; // `payload` holds nothing but this event's own
            out.push(match event.decode(payload).unwrap() {
                HalEvent::Touch { window, count, touches: bytes } => touches(window, count, bytes, false),
                HalEvent::TouchCancel { window, count, touches: bytes } => touches(window, count, bytes, true),
                HalEvent::MouseDown { x, .. } => format!("mouse down {x}"),
                HalEvent::MouseMove { window, x, .. } => on(window) + &format!("mouse move {x}"),
                HalEvent::MouseUp { x, .. } => format!("mouse up {x}"),
                HalEvent::MouseLeave { .. } => "mouse leave".into(),
                HalEvent::DragQuery { x, .. } => format!("query {x}"),
                other => format!("{other:?}"),
            });
        });
        out
    }
}

#[test]
fn a_landing_keeps_its_place_when_the_finger_moves_in_the_same_frame() {
    let mut s = Seat::new(1);
    s.down(1, 10.0);
    s.motion(1, 400.0);
    s.frame();
    assert_eq!(s.queued(), ["1 start 10", "1 move 400"]);
    s.up(1);
    s.frame();
    assert_eq!(s.queued(), ["1 stop 400"]);
}

#[test]
fn a_landing_comes_before_the_lift_in_the_same_frame() {
    let mut s = Seat::new(1);
    s.down(1, 10.0);
    s.up(1);
    s.frame();
    assert_eq!(s.queued(), ["1 start 10", "1 stop 10"]);
    s.down(1, 10.0);
    s.motion(1, 200.0);
    s.motion(1, 400.0);
    s.up(1);
    s.frame();
    assert_eq!(s.queued(), ["1 start 10", "1 stop 400"]);
}

#[test]
fn a_lift_is_not_replaced_by_the_next_landing_of_the_same_id() {
    let mut s = Seat::new(1);
    s.down(1, 10.0);
    s.frame();
    assert_eq!(s.queued(), ["1 start 10"]);
    s.up(1);
    s.down(1, 400.0);
    s.frame();
    assert_eq!(s.queued(), ["1 stop 10", "1 start 400"]);
    // Twice in one frame, the second time with a move.
    s.up(1);
    s.down(1, 20.0);
    s.motion(1, 30.0);
    s.up(1);
    s.down(1, 40.0);
    s.frame();
    assert_eq!(s.queued(), ["1 stop 400", "1 start 20", "1 stop 30", "1 start 40"]);
}

#[test]
fn two_fingers_keep_their_own_order() {
    let mut s = Seat::new(1);
    // Together: one event, as ever.
    s.down(1, 10.0);
    s.down(2, 20.0);
    s.frame();
    assert_eq!(s.queued(), ["1 start 10, 2 start 20"]);
    s.motion(1, 11.0);
    s.up(2);
    s.frame();
    assert_eq!(s.queued(), ["1 move 11, 2 stop 20"]);
    // The second lands and slides off while the first moves.
    s.motion(1, 12.0);
    s.down(2, 20.0);
    s.motion(2, 400.0);
    s.motion(1, 13.0);
    s.frame();
    assert_eq!(s.queued(), ["1 move 12, 2 start 20", "1 move 13, 2 move 400"]);
    // One lifts and lands again while the other rests.
    s.up(1);
    s.down(1, 50.0);
    s.frame();
    assert_eq!(s.queued(), ["1 stop 13, 2 stable 400", "1 start 50, 2 stable 400"]);
}

#[test]
fn a_cancel_is_no_lift() {
    let mut s = Seat::new(2);
    s.down(1, 10.0);
    s.frame();
    s.queued();
    s.cancel();
    assert_eq!(s.queued(), ["1 cancel 10"]);
    // Nothing is left of it, and the id can be used again.
    s.motion(1, 20.0);
    s.up(1);
    s.frame();
    assert_eq!(s.queued(), [""; 0]);
    s.down(1, 10.0);
    s.down(2, 20.0);
    s.frame();
    s.motion(2, 30.0);
    s.queued();
    s.cancel();
    assert_eq!(s.queued(), ["1 cancel 10, 2 cancel 30"]);
    // It ends the touches of every window.
    s.down(1, 10.0);
    s.down_on(1, 2, 20.0);
    s.frame();
    s.queued();
    s.cancel();
    let mut queued = s.queued();
    queued.sort();
    assert_eq!(queued, ["1 cancel 10", "window 1: 2 cancel 20"]);
}

#[test]
fn a_landing_in_the_frame_of_a_cancel_is_reported_before_it() {
    let mut s = Seat::new(1);
    s.down(1, 10.0);
    s.cancel();
    assert_eq!(s.queued(), ["1 start 10", "1 cancel 10"]);
    s.down(1, 10.0);
    s.motion(1, 400.0);
    s.cancel();
    assert_eq!(s.queued(), ["1 start 10", "1 cancel 400"]);
}

/// The system took the gesture: such a lift must not count as one that the user made.
#[test]
fn a_lift_in_the_frame_of_a_cancel_is_cancelled() {
    let mut s = Seat::new(1);
    s.down(1, 10.0);
    s.frame();
    s.queued();
    s.up(1);
    s.cancel();
    assert_eq!(s.queued(), ["1 cancel 10"]);
    s.down(1, 10.0);
    s.up(1);
    s.cancel();
    assert_eq!(s.queued(), ["1 start 10", "1 cancel 10"]);
    s.down(1, 10.0);
    s.down(2, 20.0);
    s.frame();
    s.queued();
    s.up(1);
    s.cancel();
    assert_eq!(s.queued(), ["1 cancel 10, 2 cancel 20"]);
    // Its frame has come: a lift.
    s.down(1, 10.0);
    s.up(1);
    s.frame();
    s.cancel();
    assert_eq!(s.queued(), ["1 start 10", "1 stop 10"]);
}

#[test]
fn a_cancel_ends_a_lifted_finger_when_another_landed_in_the_same_frame() {
    let mut s = Seat::new(1);
    s.down(1, 10.0);
    s.frame();
    s.queued();
    s.up(1);
    s.down(2, 20.0);
    s.motion(2, 30.0);
    s.cancel();
    assert_eq!(s.queued(), ["1 move 10, 2 start 20", "1 cancel 10, 2 cancel 30"]);
    // With the same id.
    s.down(1, 10.0);
    s.frame();
    s.queued();
    s.up(1);
    s.down(1, 400.0);
    s.cancel();
    assert_eq!(s.queued(), ["1 cancel 10", "1 start 400", "1 cancel 400"]);
    // And a third event, the move of a finger that stays down.
    s.down(1, 10.0);
    s.down(2, 20.0);
    s.frame();
    s.queued();
    s.up(1);
    s.motion(2, 30.0);
    s.down(1, 400.0);
    s.cancel();
    let expected =
        ["1 move 10, 2 move 30", "1 cancel 10", "1 start 400, 2 stable 30", "1 cancel 400, 2 cancel 30"];
    assert_eq!(s.queued(), expected);
}

#[test]
fn a_touchscreen_that_goes_away_cancels_its_touches() {
    let mut s = Seat::new(1);
    s.down(1, 10.0);
    s.frame();
    s.queued();
    let capabilities = WEnum::Value(wl_seat::Capability::Pointer);
    State::event(&mut s.state, &s.seat, wl_seat::Event::Capabilities { capabilities }, &(), &s.conn, &s.qh);
    assert_eq!(s.queued(), ["1 cancel 10"]);
}

/// Nothing waits that a later event could replace: as it was before.
#[test]
fn a_drag_over_several_frames_and_its_lift() {
    let mut s = Seat::new(1);
    s.down(1, 10.0);
    s.frame();
    s.motion(1, 20.0);
    s.motion(1, 30.0);
    s.frame();
    s.frame();
    s.motion(1, 40.0);
    s.up(1);
    s.frame();
    s.frame();
    assert_eq!(s.queued(), ["1 start 10", "1 move 30", "1 stable 30", "1 stop 40"]);
}

/// The mouse has no such fault: a press goes out at once, after the motion before it.
#[test]
fn a_mouse_press_keeps_its_place_when_the_pointer_moves_in_the_same_frame() {
    let mut s = Seat::new(1);
    s.enter(5.0);
    s.pointer_motion(10.0);
    s.button(true);
    s.pointer_motion(400.0);
    s.button(false);
    s.pointer_motion(500.0);
    s.pointer(Pointer::Frame);
    let expected = ["mouse move 10", "mouse down 10", "mouse move 400", "mouse up 400", "mouse move 500"];
    assert_eq!(s.queued(), expected);
}

/// With decorations of its own, the app is asked about every press. Later ones wait for the answer.
#[test]
fn a_mouse_button_keeps_its_place_while_the_app_is_asked() {
    let mut s = Seat::new(1);
    let key = s.key(0);
    s.state.windows.get_mut(&key).unwrap().csd = true;
    s.enter(100.0);
    s.button(true);
    s.pointer_motion(200.0);
    s.button(false);
    s.pointer_motion(300.0);
    s.button(true);
    s.pointer_motion(400.0);
    s.button(false);
    s.pointer_motion(500.0);
    s.pointer(Pointer::Frame);
    assert_eq!(s.queued(), ["mouse move 100", "query 100"]);
    s.state.caption_answer(key, raw::drag_query::CLIENT);
    assert_eq!(s.queued(), ["mouse down 100", "mouse up 200", "query 300"]);
    s.state.caption_answer(key, raw::drag_query::CLIENT);
    assert_eq!(s.queued(), ["mouse down 300", "mouse up 400", "mouse move 500"]);
}

#[test]
fn a_mouse_release_is_not_lost_when_the_pointer_leaves_before_the_answer() {
    let mut s = Seat::new(1);
    let key = s.key(0);
    s.state.windows.get_mut(&key).unwrap().csd = true;
    s.enter(100.0);
    s.button(true);
    s.button(false);
    s.pointer_motion(300.0);
    s.leave();
    s.queued();
    s.state.caption_answer(key, raw::drag_query::CLIENT);
    assert_eq!(s.queued(), ["mouse down 100", "mouse up 100"]);
}

#[test]
fn a_mouse_move_that_waits_for_its_frame_outlives_the_answer() {
    let mut s = Seat::new(1);
    let key = s.key(0);
    s.state.windows.get_mut(&key).unwrap().csd = true;
    s.enter(100.0);
    s.button(true);
    s.button(false);
    s.pointer_motion(300.0);
    s.pointer(Pointer::Frame);
    s.queued();
    s.pointer_motion(400.0);
    s.state.caption_answer(key, raw::drag_query::CLIENT);
    s.pointer(Pointer::Frame);
    assert_eq!(s.queued(), ["mouse down 100", "mouse up 100", "mouse move 400"]);
}

#[test]
fn the_pointer_is_reported_on_the_window_it_went_to_before_the_answer() {
    let mut s = Seat::new(2);
    let key = s.key(0);
    s.state.windows.get_mut(&key).unwrap().csd = true;
    s.enter(100.0);
    s.button(true);
    s.button(false);
    s.leave();
    s.enter_on(1, 50.0);
    s.pointer(Pointer::Frame);
    s.queued();
    s.state.caption_answer(key, raw::drag_query::CLIENT);
    assert_eq!(s.queued(), ["mouse down 100", "mouse up 100", "window 1: mouse move 50"]);
}
