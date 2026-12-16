//! What a touch leaves in the HAL's queue, without a display: only code that makes no Xlib call.
use super::super::{input, lock, pointer_lock, selection, window_state, App, Shared, Window};
use super::*;
use crate::{buffers::read_items, HalEvent, Id};
use std::mem::{zeroed, ManuallyDrop};
use std::ptr::{null, null_mut};
use std::time::Instant;

const NATIVE: x::Window = 5;

unsafe extern "C" fn select(_: *mut x::Display, _: x::Window, _: *mut Mask, _: c_int) -> c_int {
    0
}

/// One window of a session of its own, at twice the density. Dropping it would close the display.
fn app(session: u32) -> ManuallyDrop<App> {
    let key = (session, Id::new(0, 1));
    let window = Window {
        owner: key,
        recipient: key,
        token: 0,
        native: NATIVE,
        parent: None,
        colormap: 0,
        ic: None,
        geom: [0.0, 0.0, 800.0, 600.0],
        state: window_state::RESTORE,
        dpi: 2.0,
        closed: false,
        retired: false,
        mapped: true,
        popup: false,
        kind: 0,
        topmost: false,
        buttons: true,
        chromeless_max: false,
        frame: None,
        last_frame: Instant::now(),
        pos: [0.0; 2],
        lock: pointer_lock::UNLOCK,
        lock_anchor: [0.0; 2],
        cursor: 1,
        ime: false,
        pending_press: None,
        deferred: Vec::new(),
    };
    ManuallyDrop::new(App {
        shared: Shared::global(),
        display: null_mut(),
        root: 1,
        screen: 0,
        xim: null_mut(),
        font: null_mut(),
        windows: HashMap::from([(NATIVE, window)]),
        atoms: HashMap::new(),
        cursors: HashMap::new(),
        keyboard: input::Keyboard::new().unwrap(),
        touch: Some(Touch {
            lib: unsafe { dlopen(null(), 1) },
            opcode: 0,
            select,
            contacts: HashMap::new(),
            next: 0,
        }),
        focus: None,
        selection: selection::Selections::unconnected(),
        dpi: 2.0,
        visual: (null_mut(), 0),
    })
}

/// XI_TouchBegin, XI_TouchUpdate and XI_TouchEnd are 18, 19 and 20.
fn send(app: &mut App, event_type: c_int, finger: c_int, x: f64) {
    let mut event: DeviceEvent = unsafe { zeroed() };
    (event.event_type, event.detail, event.event) = (event_type, finger, NATIVE);
    (event.x, event.y) = (x, 40.0);
    let (native, points) = app.touch.as_mut().unwrap().contact(&event);
    app.touches(native, points, false);
}

/// What the HAL's queue got since the last call: each touch by id, with its phase and x.
fn queued(app: &App) -> Vec<String> {
    let session = app.windows[&NATIVE].recipient.0;
    let mut out = Vec::new();
    let list = |bytes: &[u8], count, name: fn(u32) -> &'static str| {
        let mut touches: Vec<TouchPoint> = read_items(bytes, count).collect();
        touches.sort_by_key(|t| t.id);
        let touches: Vec<_> = touches.iter().map(|t| format!("{} {} {}", t.id, name(t.phase), t.x)).collect();
        touches.join(", ")
    };
    let queue = lock(&app.shared.inbox).remove(&session);
    queue.unwrap_or_default().drain_with(|mut event, payload| {
        event.data.off = 0; // `payload` holds nothing but this event's own
        out.push(match event.decode(payload).unwrap() {
            HalEvent::Touch { count, touches, .. } => list(touches, count, |phase| match phase {
                touch::START => "start",
                touch::MOVE => "move",
                touch::STOP => "stop",
                _ => "stable",
            }),
            HalEvent::TouchCancel { count, touches, .. } => list(touches, count, |_| "cancel"),
            other => format!("{other:?}"),
        });
    });
    out
}

#[test]
fn a_touch_lands_moves_and_lifts() {
    let mut app = app(8001);
    send(&mut app, 18, 70, 20.0);
    send(&mut app, 19, 70, 800.0);
    send(&mut app, 20, 70, 800.0);
    assert_eq!(queued(&app), ["0 start 10", "0 move 400", "0 stop 400"]);
}

#[test]
fn a_window_that_loses_its_touches_reports_them_as_cancelled() {
    let mut app = app(8002);
    send(&mut app, 18, 70, 20.0);
    send(&mut app, 18, 71, 60.0);
    queued(&app);
    app.cancel_touches(NATIVE);
    assert_eq!(queued(&app), ["0 cancel 10, 1 cancel 30"]);
    // They are over: the fingers' own ends say nothing more.
    send(&mut app, 20, 70, 20.0);
    send(&mut app, 20, 71, 60.0);
    assert_eq!(queued(&app), ["", ""]);
    app.cancel_touches(NATIVE);
    assert_eq!(queued(&app), [""; 0]);
}
