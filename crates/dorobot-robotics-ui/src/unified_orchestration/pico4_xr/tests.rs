use super::{
    auth::{constant_time_eq, PairingPinState, PAIRING_KEYPAD_HTML},
    compositor::{TripleViewCompositor, AMBER, CANVAS_H, CANVAS_W, GREEN, LAMP_BG, RED, WHITE},
    gesture::{webxr_to_robot_delta, ControllerGestureBridge, GestureAction, HapticFeedbackController},
    tls::ensure_tls_cert,
    webxr_html_bytes, OrchSyncQueue, Pico4ServerConfig, Pico4WebXrServer, PICO4_WEBXR_HTML_RAW,
};
use crate::unified_orchestration::{
    service::WorkerMsg, CaptureStage, StartGateStatus, UnifiedOrchIntent, UnifiedOrchSnapshot,
};
use dorobot_studio_core::{
    api::nexus::NexusPreview,
    arp_backend::ArpState,
    guided_session::{GuidedState, TrackingState},
};
use rustls_pki_types::{pem::PemObject, CertificateDer};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};
use tungstenite::{stream::MaybeTlsStream, Connector, Message};

fn make_preview(w: u16, h: u16, rgb: [u8; 3], sequence: u64) -> Arc<NexusPreview> {
    let mut buf = Vec::with_capacity((usize::from(w) * usize::from(h)) * 3);
    for _ in 0..(usize::from(w) * usize::from(h)) {
        buf.extend_from_slice(&rgb);
    }
    Arc::new(NexusPreview {
        width: w,
        height: h,
        sequence,
        rgb: buf,
    })
}

fn px(canvas: &[u8], y: usize, x: usize) -> [u8; 3] {
    let off = (y * CANVAS_W + x) * 3;
    [canvas[off], canvas[off + 1], canvas[off + 2]]
}

fn make_tls_client_config(cert_pem: &[u8]) -> Arc<rustls::ClientConfig> {
    let mut store = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(cert_pem) {
        store.add(cert.unwrap()).unwrap();
    }
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(store)
    .with_no_client_auth();
    Arc::new(cfg)
}

fn https_raw_request(
    port: u16,
    client_cfg: Arc<rustls::ClientConfig>,
    raw_req: &str,
) -> (u16, String, Vec<u8>) {
    let server_name = rustls_pki_types::ServerName::try_from("127.0.0.1")
        .unwrap()
        .to_owned();
    let conn = rustls::ClientConnection::new(client_cfg, server_name).unwrap();
    let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    tcp.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut tls = rustls::StreamOwned::new(conn, tcp);
    tls.write_all(raw_req.as_bytes()).unwrap();
    tls.flush().unwrap();
    let mut buf = Vec::new();
    let _ = tls.read_to_end(&mut buf);
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let hdr = String::from_utf8_lossy(&buf[..split]).to_string();
    let status = hdr
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    (status, hdr, buf[split + 4..].to_vec())
}

fn srgb_luminance(rgb: [u8; 3]) -> f64 {
    let lin = |c: u8| {
        let s = f64::from(c) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

fn wcag_contrast(fg: [u8; 3], bg: [u8; 3]) -> f64 {
    let l1 = srgb_luminance(fg);
    let l2 = srgb_luminance(bg);
    let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[test]
fn ensure_tls_cert_generates_valid_san_cert_and_reuses_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let cert_dir = tmp.path().join("tls");
    let b1 = ensure_tls_cert(&cert_dir, "192.168.123.45").unwrap();
    assert!(b1.cert_path.is_file());
    assert!(b1.key_path.is_file());
    let b2 = ensure_tls_cert(&cert_dir, "192.168.123.45").unwrap();
    assert_eq!(b1.cert_pem, b2.cert_pem);
    assert_eq!(b1.key_pem, b2.key_pem);

    // Changing SAN regenerates certificate.
    let b3 = ensure_tls_cert(&cert_dir, "demo.example.com").unwrap();
    assert_ne!(b1.cert_pem, b3.cert_pem);
    assert_eq!(b3.san_host, "demo.example.com");

    // Near-expiry metadata forces renewal.
    let expired_meta = json!({
        "san_host": "demo.example.com",
        "not_after_unix": chrono::Utc::now().timestamp() + 3600
    });
    std::fs::write(cert_dir.join("san_meta.json"), expired_meta.to_string()).unwrap();
    let b4 = ensure_tls_cert(&cert_dir, "demo.example.com").unwrap();
    assert_ne!(b3.cert_pem, b4.cert_pem);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&b4.key_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn compose_official_triple_view_geometry_hud_and_stale_marks() {
    let head = make_preview(640, 480, [40, 120, 200], 1);
    let lw = make_preview(640, 480, [120, 200, 40], 1); // 2x2 downsample path
    let rw = make_preview(320, 240, [200, 80, 100], 1); // exact memcpy path
    let mut snap = UnifiedOrchSnapshot::default();
    snap.arp_state = ArpState::TeleopEnabled;
    snap.vr_pose.calibrated = true;
    snap.profile_id = "unitree_g1_23dof".into();
    snap.completed_episodes = 2;

    let mut comp = TripleViewCompositor::new(75);
    let canvas = comp.compose_rgb(
        Some(&head),
        Some(&lw),
        Some(&rw),
        &snap,
        None,
        &["left_wrist"],
        &["right_wrist"],
    );
    assert_eq!(canvas.len(), CANVAS_W * CANVAS_H * 3);
    assert_eq!(px(canvas, 240, 672), [40, 120, 200]); // head center
    assert_eq!(px(canvas, 360, 160), [120, 200, 40]); // left wrist center
    assert_eq!(px(canvas, 242, 10), RED); // STALE red border on left wrist
    assert_eq!(px(canvas, 242, 1030), RED); // NO IMAGE red border on right wrist
    let jpg = comp.encode_jpeg().unwrap();
    assert!(jpg.starts_with(&[0xFF, 0xD8]));
}

#[test]
fn controller_gesture_bridge_clutch_zero_jump_and_axis_mapping() {
    assert_eq!(webxr_to_robot_delta([0.1, 0.2, -0.3]), [0.3, -0.1, 0.2]);
    let mut b = ControllerGestureBridge::new(1.0);
    let (p0, acts0) = b.process_frame(
        &json!({
            "head": {"pos": [0.0, 1.5, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
            "left": {"pos": [-0.2, 1.1, -0.4], "grip": 0.0, "trigger": 0.9},
            "right": {"pos": [0.2, 1.1, -0.4], "grip": 0.8, "trigger": 0.6}
        }),
        1.0,
        "Idle",
        "",
        0,
        Some(CaptureStage::Idle),
        true,
        false,
        false,
    );
    assert!(acts0.is_empty());
    // Trigger without grip must NOT move left gripper.
    assert_eq!(p0.left_gripper, 0.0);
    // Clutch engage must be zero-jump.
    assert_eq!(p0.right_xyz, [0.30, -0.20, 1.00]);
    assert!(p0.right_grip_held);
    assert!((p0.right_gripper - 0.6).abs() < 1e-4);

    // Forward (-Z in WebXR) moves robot +X.
    let (p1, _) = b.process_frame(
        &json!({
            "head": {"pos": [0.0, 1.5, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
            "left": {"pos": [-0.2, 1.1, -0.4], "grip": 0.0, "trigger": 0.0},
            "right": {"pos": [0.2, 1.1, -0.5], "grip": 0.50, "trigger": 0.7}
        }),
        1.05,
        "Idle",
        "",
        0,
        Some(CaptureStage::Idle),
        true,
        false,
        false,
    );
    assert!(p1.right_grip_held); // hysteresis keeps held at 0.50 (>= 0.45)
    assert!((p1.right_xyz[0] - 0.40).abs() < 1e-3);
}

#[test]
fn controller_gesture_bridge_button_timings_and_estop_priority() {
    let mut b = ControllerGestureBridge::new(1.0);
    let base = json!({
        "head": {"pos": [0.0, 1.5, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
        "left": {"pos": [-0.2, 1.1, -0.4], "grip": 0.0, "trigger": 0.0},
        "right": {"pos": [0.2, 1.1, -0.4], "grip": 0.0, "trigger": 0.0}
    });
    let mut press_a = base.clone();
    press_a["right"]["a"] = json!(true);
    b.process_frame(&press_a, 1.0, "Idle", "", 0, None, true, false, false);
    let (_, acts) = b.process_frame(&base, 1.2, "Idle", "", 0, None, true, false, false);
    assert_eq!(acts, vec![GestureAction::RecordToggle]);

    // Too-short press (<50 ms) ignored.
    b.process_frame(&press_a, 2.0, "Idle", "", 0, None, true, false, false);
    let (_, acts) = b.process_frame(&base, 2.02, "Idle", "", 0, None, true, false, false);
    assert!(acts.is_empty());

    // Chord A+B cancels both.
    let mut chord = base.clone();
    chord["right"]["a"] = json!(true);
    chord["right"]["b"] = json!(true);
    b.process_frame(&chord, 3.0, "ReviewReady", "ep1", 0, None, true, false, false);
    let (_, acts) = b.process_frame(&base, 3.2, "ReviewReady", "ep1", 0, None, true, false, false);
    assert!(acts.is_empty());

    // Right B during 2s settle emits pressed_early=true once on rising edge, suppresses hold,
    // and allows valid discard after 2s settle + release + 1s hold.
    let mut press_b = base.clone();
    press_b["right"]["b"] = json!(true);
    b.process_frame(&base, 10.0, "ReviewReady", "ep2", 0, None, true, false, false);
    let (_, acts_early_edge) = b.process_frame(&press_b, 10.5, "ReviewReady", "ep2", 0, None, true, false, false);
    assert!(matches!(
        acts_early_edge.as_slice(),
        [GestureAction::Discard { pressed_early: true, .. }]
    ));
    let (_, acts_early_hold) = b.process_frame(&press_b, 12.5, "ReviewReady", "ep2", 0, None, true, false, false);
    assert!(acts_early_hold.is_empty());
    b.process_frame(&base, 12.6, "ReviewReady", "ep2", 0, None, true, false, false);
    b.process_frame(&press_b, 12.7, "ReviewReady", "ep2", 0, None, true, false, false);
    let (_, acts_ok) = b.process_frame(&press_b, 13.8, "ReviewReady", "ep2", 0, None, true, false, false);
    assert!(matches!(acts_ok.as_slice(), [GestureAction::Discard { pressed_early: false, .. }]));

    // Left X preempts ALL motion immediately with Estop.
    let mut press_x = base.clone();
    press_x["left"]["a"] = json!(true);
    press_x["right"]["grip"] = json!(1.0);
    let (pose, acts_x) = b.process_frame(&press_x, 14.0, "Recording", "ep2", 0, None, true, false, false);
    assert_eq!(acts_x, vec![GestureAction::Estop]);
    assert!(!pose.right_grip_held);
}

#[test]
fn headset_relative_10cm_gate_invariant_to_sidestep_and_yaw() {
    let mut b = ControllerGestureBridge::new(1.0);
    let mut snap = UnifiedOrchSnapshot::default();
    snap.home_seq = 1;
    b.observe_studio_state(&snap);

    let f0 = json!({
        "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
        "left": {"pos": [-0.25, 1.2, -0.35], "grip": 0.0, "trigger": 0.0},
        "right": {"pos": [0.25, 1.2, -0.35], "grip": 0.0, "trigger": 0.0}
    });
    b.process_frame(&f0, 1.0, "Idle", "", 0, Some(CaptureStage::ReadyToStart), false, false, true);
    snap.vr_pose.calibrated = true;
    snap.vr_pose.calibration_seq = 1;
    b.observe_studio_state(&snap);
    b.process_frame(&f0, 1.1, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    assert!(b.latest_start_gate.ready);

    // Rotate head 90 deg yaw (+Y) and sidestep by (+1.0, 0, -0.5); hands move rigidly with head.
    let half = std::f64::consts::FRAC_PI_4;
    let (s, c) = (half.sin(), half.cos());
    let rot = |dx: f64, dy: f64, dz: f64| -> [f64; 3] {
        // Inverse of world_to_head_local with yaw = +90 deg.
        let yaw = std::f64::consts::FRAC_PI_2;
        let (sy, cy) = (yaw.sin(), yaw.cos());
        [1.0 + cy * dx + sy * dz, 1.6 + dy, -0.5 - sy * dx + cy * dz]
    };
    let f_moved = json!({
        "head": {"pos": [1.0, 1.6, -0.5], "quat": [0.0, s, 0.0, c]},
        "left": {"pos": rot(-0.25, -0.4, -0.35), "grip": 0.0, "trigger": 0.0},
        "right": {"pos": rot(0.25, -0.4, -0.35), "grip": 0.0, "trigger": 0.0}
    });
    b.process_frame(&f_moved, 1.2, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    assert!(b.latest_start_gate.ready, "gate={:?}", b.latest_start_gate);
    assert!(b.latest_start_gate.left_err_m.unwrap() < 0.005);
    assert!(b.latest_start_gate.right_err_m.unwrap() < 0.005);
}

#[test]
fn start_gate_fail_closed_blocks_recording_on_offset_grip_trigger_and_unsynced_home() {
    let mut b = ControllerGestureBridge::new(1.0);
    let f_cal = json!({
        "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
        "left": {"pos": [-0.25, 1.2, -0.35], "grip": 0.0, "trigger": 0.0},
        "right": {"pos": [0.25, 1.2, -0.35], "grip": 0.0, "trigger": 0.0}
    });
    b.process_frame(&f_cal, 1.0, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    b.calibrate_reference(Some([-0.25, -0.4, -0.35]), Some([0.25, -0.4, -0.35]));

    // 1. Unsynced home_seq blocks start.
    let mut f_a = f_cal.clone();
    f_a["right"]["a"] = json!(true);
    b.process_frame(&f_a, 1.1, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    let (_, acts) = b.process_frame(&f_cal, 1.25, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    assert_eq!(acts, vec![GestureAction::StartBlocked]);
    assert_eq!(b.latest_start_gate.block_reason.as_deref(), Some("ROBOT_NOT_HOMED"));

    // Sync home_seq -> offset blocks.
    b.sync_home_pose(1);
    let mut f_far = f_cal.clone();
    f_far["right"]["pos"] = json!([0.50, 1.2, -0.35]);
    let mut f_far_a = f_far.clone();
    f_far_a["right"]["a"] = json!(true);
    b.process_frame(&f_far_a, 2.0, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    let (_, acts) = b.process_frame(&f_far, 2.15, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    assert_eq!(acts, vec![GestureAction::StartBlocked]);
    assert_eq!(b.latest_start_gate.block_reason.as_deref(), Some("RIGHT_HAND_OUT_OF_RANGE"));

    // Grip held blocks.
    let mut f_grip = f_cal.clone();
    f_grip["left"]["grip"] = json!(0.8);
    let gate = {
        b.process_frame(&f_grip, 3.0, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
        b.latest_start_gate.clone()
    };
    assert_eq!(gate.block_reason.as_deref(), Some("RELEASE_GRIP"));

    // Trigger held blocks.
    let mut f_trig = f_cal.clone();
    f_trig["right"]["trigger"] = json!(0.5);
    b.process_frame(&f_trig, 3.1, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    assert_eq!(b.latest_start_gate.block_reason.as_deref(), Some("RELEASE_TRIGGER"));
}

#[test]
fn progressive_haptic_curve_lock_in_click_and_15s_desk_idle_mute() {
    let (i_near, dt_near) = HapticFeedbackController::compute_out_of_bounds_pulse(0.10);
    let (i_far, dt_far) = HapticFeedbackController::compute_out_of_bounds_pulse(0.40);
    assert!(i_far > i_near);
    assert!(dt_far < dt_near);

    let mut h = HapticFeedbackController::default();
    let far_gate = StartGateStatus {
        ready: false,
        left_err_m: Some(0.25),
        right_err_m: Some(0.03),
        grip_released: true,
        trigger_released: true,
        robot_homed: true,
        tracking_ok: true,
        ..StartGateStatus::default()
    };
    let msg1 = h
        .evaluate(1.0, "ReadyToStart", &far_gate, Some([0.0, 0.0, 0.0]), Some([0.0, 0.0, 0.0]), true, true, true, true, false)
        .expect("out-of-range pulse");
    assert!(msg1.get("left").is_some());
    assert!(msg1.get("right").is_none());

    // Entering safe zone emits one crisp lock-in click (intensity 0.35, 30ms).
    let ok_gate = StartGateStatus {
        left_err_m: Some(0.04),
        ready: true,
        ..far_gate.clone()
    };
    let lock_in = h
        .evaluate(1.5, "ReadyToStart", &ok_gate, Some([0.05, 0.0, 0.0]), Some([0.0, 0.0, 0.0]), true, true, true, true, false)
        .expect("lock-in pulse");
    assert_eq!(lock_in["left"]["intensity"], 0.35);
    assert_eq!(lock_in["left"]["duration_ms"], 30);

    // Desk-idle >15s mutes sustained vibration.
    let mut h2 = HapticFeedbackController::default();
    assert!(h2.evaluate(0.0, "ReadyToStart", &far_gate, Some([0.0, 0.0, 0.0]), Some([0.0, 0.0, 0.0]), true, true, true, true, false).is_some());
    assert!(h2.evaluate(16.0, "ReadyToStart", &far_gate, Some([0.0, 0.0, 0.0]), Some([0.0, 0.0, 0.0]), true, true, true, true, false).is_none());

    // Reject double-buzz schedules second pulse 140ms later.
    let p1 = h2.trigger_reject_double_buzz(20.0);
    assert_eq!(p1["left"]["intensity"], 0.95);
    assert!(h2.poll_scheduled(20.05, true).is_none());
    let p2 = h2.poll_scheduled(20.2, true).expect("second buzz");
    assert_eq!(p2["right"]["duration_ms"], 80);
}

#[test]
fn left_y_short_press_marks_step_and_recenters_baseline() {
    let mut b = ControllerGestureBridge::new(1.0);
    let base = json!({
        "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
        "left": {"pos": [-0.25, 1.2, -0.35], "grip": 0.0, "trigger": 0.0},
        "right": {"pos": [0.25, 1.2, -0.35], "grip": 0.0, "trigger": 0.0}
    });
    let mut press_y = base.clone();
    press_y["left"]["b"] = json!(true);

    // Recording -> MarkStep.
    b.process_frame(&press_y, 1.0, "Recording", "e1", 0, Some(CaptureStage::Recording), true, false, true);
    let (_, acts) = b.process_frame(&base, 1.2, "Recording", "e1", 0, Some(CaptureStage::Recording), true, false, true);
    assert_eq!(acts, vec![GestureAction::MarkStep]);

    // ReadyToStart with grips released -> Calibrate.
    b.process_frame(&press_y, 2.0, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    let (_, acts) = b.process_frame(&base, 2.2, "Idle", "", 0, Some(CaptureStage::ReadyToStart), true, false, true);
    assert_eq!(acts, vec![GestureAction::Calibrate]);
}

#[test]
fn home_seq_sync_resets_robot_current_preventing_post_home_jump() {
    let mut b = ControllerGestureBridge::new(1.0);
    let f0 = json!({
        "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
        "left": {"pos": [-0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0},
        "right": {"pos": [0.2, 1.2, -0.3], "grip": 0.9, "trigger": 0.5}
    });
    b.process_frame(&f0, 1.0, "Idle", "", 0, None, true, false, false);
    let mut f1 = f0.clone();
    f1["right"]["pos"] = json!([0.2, 1.35, -0.45]);
    let (moved, _) = b.process_frame(&f1, 1.1, "Idle", "", 0, None, true, false, false);
    assert!(moved.right_xyz[0] > 0.40);

    let mut snap = UnifiedOrchSnapshot::default();
    snap.home_seq = 2;
    assert!(b.observe_studio_state(&snap));
    assert_eq!(b.synced_home_seq(), 2);
    // Re-engaging Grip at a brand-new XR pose MUST produce zero jump from neutral.
    let f_new = json!({
        "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
        "left": {"pos": [-0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0},
        "right": {"pos": [2.0, 1.4, -3.0], "grip": 0.9, "trigger": 0.0}
    });
    let (after_home, _) = b.process_frame(&f_new, 1.2, "Idle", "", 0, None, true, false, false);
    assert_eq!(after_home.right_xyz, [0.30, -0.20, 1.00]);
    assert_eq!(after_home.right_gripper, 0.0);
}

#[test]
fn pico4_webxr_ui_html_has_haptics_head_yaw_and_left_y_legend() {
    assert!(PICO4_WEBXR_HTML_RAW.contains("hapticActuators"));
    assert!(PICO4_WEBXR_HTML_RAW.contains("vibrationActuator"));
    assert!(PICO4_WEBXR_HTML_RAW.contains("左 Y"));
    assert!(PICO4_WEBXR_HTML_RAW.contains("quat"));
    let served = String::from_utf8(webxr_html_bytes()).unwrap();
    assert!(!served.contains("__WEBXR_WS_TOKEN__"));
}

#[test]
fn cockpit_hud_renders_minimal_recording_bar_and_ready_to_start_dual_rings() {
    let head = make_preview(640, 480, [40, 120, 200], 1);
    let lw = make_preview(320, 240, [120, 200, 40], 1);
    let rw = make_preview(320, 240, [200, 80, 100], 1);
    let mut comp = TripleViewCompositor::new(75);

    let mut rec_snap = UnifiedOrchSnapshot::default();
    rec_snap.arp_state = ArpState::TeleopEnabled;
    rec_snap.guided_state = GuidedState::Recording;
    rec_snap.capture_stage = CaptureStage::Recording;
    rec_snap.completed_episodes = 1;
    rec_snap.active_step_index = 2;
    rec_snap.vr_pose.calibrated = true;
    let rec_canvas = comp.compose_rgb(Some(&head), Some(&lw), Some(&rw), &rec_snap, None, &[], &[]).to_vec();
    assert_eq!(px(&rec_canvas, 240, 672), [40, 120, 200]); // center unobstructed
    assert_ne!(px(&rec_canvas, 16, 672), [40, 120, 200]); // thin top bar present

    let mut ready_snap = UnifiedOrchSnapshot::default();
    ready_snap.arp_state = ArpState::TeleopEnabled;
    ready_snap.capture_stage = CaptureStage::ReadyToStart;
    ready_snap.vr_pose.calibrated = true;
    let blocked_gate = StartGateStatus {
        ready: false,
        left_err_m: Some(0.04),
        right_err_m: Some(0.18),
        left_delta_local: Some([0.02, 0.03, 0.01]),
        right_delta_local: Some([0.16, 0.05, 0.02]),
        grip_released: true,
        trigger_released: true,
        robot_homed: true,
        tracking_ok: true,
        block_reason: Some("RIGHT_HAND_OUT_OF_RANGE".into()),
    };
    let ready_gate = StartGateStatus {
        ready: true,
        right_err_m: Some(0.03),
        right_delta_local: Some([0.01, -0.02, 0.01]),
        block_reason: None,
        ..blocked_gate.clone()
    };
    let blocked_canvas = comp.compose_rgb(Some(&head), Some(&lw), Some(&rw), &ready_snap, Some(&blocked_gate), &[], &[]).to_vec();
    let ready_canvas = comp.compose_rgb(Some(&head), Some(&lw), Some(&rw), &ready_snap, Some(&ready_gate), &[], &[]).to_vec();
    assert_ne!(px(&blocked_canvas, 418, 672), px(&ready_canvas, 418, 672));
    assert_eq!(px(&ready_canvas, 418, 672), GREEN);

    let no_img_canvas = comp
        .compose_rgb(None, None, None, &ready_snap, Some(&blocked_gate), &[], &["head", "left_wrist", "right_wrist"])
        .to_vec();
    assert_eq!(px(&no_img_canvas, 440, 380), LAMP_BG);
    assert_eq!(px(&no_img_canvas, 8, 356), RED);
}

#[test]
fn tracking_lost_auto_recovers_tracking_ok_without_auto_calibrating() {
    let mut b = ControllerGestureBridge::new(1.0);
    let mut snap = UnifiedOrchSnapshot::default();
    snap.vr_pose.tracking_state = TrackingState::Lost;
    b.observe_studio_state(&snap);

    let frame = json!({
        "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
        "left": {"pos": [-0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0},
        "right": {"pos": [0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0}
    });
    let (_, acts) = b.process_frame(&frame, 1.0, "Idle", "", 0, None, false, false, true);
    assert!(acts.contains(&GestureAction::TrackingOk));
    assert!(!acts.contains(&GestureAction::Calibrate));
}

#[test]
fn studio_sync_queue_coalesces_poses_and_preserves_action_order() {
    let q = OrchSyncQueue::new();
    let mut p1 = crate::unified_orchestration::SimVrPose::default();
    p1.left_xyz = [0.1, 0.2, 0.3];
    let mut p2 = p1.clone();
    p2.left_xyz = [0.4, 0.5, 0.6];
    q.enqueue(Some(p1), vec![GestureAction::MarkStep], None, None);
    q.enqueue(Some(p2.clone()), vec![GestureAction::RecordToggle], None, None);
    let batch = q.drain_wait(Duration::from_millis(20)).unwrap();
    assert_eq!(batch.pose.unwrap().left_xyz, p2.left_xyz);
    assert_eq!(batch.actions, vec![GestureAction::MarkStep, GestureAction::RecordToggle]);

    let gen_before = q.current_gen();
    q.enqueue(Some(p2), vec![GestureAction::MarkStep], None, None);
    q.clear_for_estop();
    assert_ne!(q.current_gen(), gen_before);
    assert!(q.drain_wait(Duration::from_millis(20)).is_none());
}

#[test]
fn pairing_pin_one_time_redeem_lockout_and_expiry() {
    let rotated = Arc::new(Mutex::new(Vec::<String>::new()));
    let rot_cb = Arc::clone(&rotated);
    let state = PairingPinState::new("tok12345".into(), move |info| {
        rot_cb.lock().unwrap().push(info.reason.into());
    });
    assert!(constant_time_eq(b"secret", b"secret"));
    assert!(!constant_time_eq(b"secret", b"short"));

    let pin = state.current_pin();
    let (code, body) = state.verify(&pin);
    assert_eq!(code, 200);
    assert_eq!(body["redirect_url"], "/?token=tok12345");
    // Old PIN rejected after one-time redeem rotation.
    let (code_reuse, _) = state.verify(&pin);
    assert_eq!(code_reuse, 401);

    // 4 more bad guesses (total 5) trigger 429 lockout WITHOUT rotating the PIN.
    let pin_before_lock = state.current_pin();
    for _ in 0..3 {
        assert_eq!(state.verify("000000").0, 401);
    }
    let (lock_code, lock_body) = state.verify("000000");
    assert_eq!(lock_code, 429);
    assert_eq!(lock_body["locked"], true);
    assert_eq!(lock_body["error_code"], "E_PIN_LOCKED");
    assert!(state.is_locked());
    assert_eq!(state.current_pin(), pin_before_lock, "lockout must not auto-rotate PIN");

    // Even the real PIN stays locked (429) while locked, and expiry does not clear the lock.
    let (real_while_locked, real_body) = state.verify(&pin_before_lock);
    assert_eq!(real_while_locked, 429);
    assert_eq!(real_body["locked"], true);
    state.expire_now_for_test();
    assert!(state.rotate_if_expired().is_none(), "expiry must not silently unlock a locked PIN");
    assert_eq!(state.verify(&pin_before_lock).0, 429);

    // Operator manual unlock rotates both PIN and token and clears lockout.
    let unlocked = state.unlock_and_rotate();
    assert!(!state.is_locked());
    assert_ne!(state.session_token(), "tok12345");
    let (ok_after_unlock, _) = state.verify(&unlocked.pin);
    assert_eq!(ok_after_unlock, 200);

    // Expiry on unlocked state returns 401 E_PIN_EXPIRED & rotates.
    state.expire_now_for_test();
    let (exp_code, exp_body) = state.verify(&state.current_pin());
    assert_eq!(exp_code, 401);
    assert_eq!(exp_body["error_code"], "E_PIN_EXPIRED");
    let reasons = rotated.lock().unwrap();
    assert!(reasons.contains(&"redeemed".to_string()));
    assert!(!reasons.contains(&"lockout_rotated".to_string()));
    assert!(reasons.contains(&"manual_unlock".to_string()));
    assert!(reasons.contains(&"expired".to_string()));
}

#[test]
fn relay_mode_binds_loopback_and_rejects_http_url() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
    let estop = Arc::new(AtomicBool::new(false));
    let (tx, _rx) = mpsc::channel();

    let bad = Pico4ServerConfig {
        lan_host: "127.0.0.1".into(),
        bind_host: "0.0.0.0".into(),
        port: 0,
        relay_url: Some("http://insecure.example.com".into()),
        cert_dir: tmp.path().join("tls1"),
        fps: 10.0,
        jpeg_quality: 70,
    };
    assert!(Pico4WebXrServer::start(bad, Arc::clone(&snap), Arc::clone(&estop), tx.clone(), |_| {}).is_err());

    let ok_cfg = Pico4ServerConfig {
        lan_host: "127.0.0.1".into(),
        bind_host: "0.0.0.0".into(),
        port: 0,
        relay_url: Some("https://relay.example.com".into()),
        cert_dir: tmp.path().join("tls2"),
        fps: 10.0,
        jpeg_quality: 70,
    };
    let mut srv = Pico4WebXrServer::start(ok_cfg, snap, estop, tx, |_| {}).unwrap();
    assert_eq!(srv.info.bind_host, "127.0.0.1");
    assert!(srv.info.relay_mode);
    let port = srv.bound_port();
    let old_pin = srv.current_pin_formatted();
    let rotated = srv.rotate_pairing_pin("manual");
    assert!(!rotated.pin_formatted.is_empty());
    assert_eq!(srv.current_pin_formatted(), rotated.pin_formatted);
    let _ = old_pin;
    srv.stop();
    // Port must be free immediately after stop().
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
}

#[test]
fn live_https_wss_server_streams_1344x480_jpeg_and_forwards_xr_controls() {
    let tmp = tempfile::tempdir().unwrap();
    let mut init_snap = UnifiedOrchSnapshot::default();
    init_snap.arp_state = ArpState::TeleopEnabled;
    init_snap.home_seq = 1;
    init_snap.dsim_cameras.insert("head".into(), make_preview(640, 480, [40, 120, 200], 1));
    init_snap.dsim_cameras.insert("left_wrist".into(), make_preview(320, 240, [100, 180, 50], 1));
    init_snap.dsim_cameras.insert("right_wrist".into(), make_preview(320, 240, [200, 90, 90], 1));
    let shared_snap = Arc::new(RwLock::new(init_snap));
    let estop_pending = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerMsg>();

    let cfg = Pico4ServerConfig {
        lan_host: "127.0.0.1".into(),
        bind_host: "127.0.0.1".into(),
        port: 0,
        relay_url: None,
        cert_dir: tmp.path().join("tls"),
        fps: 20.0,
        jpeg_quality: 72,
    };
    let mut srv = Pico4WebXrServer::start(
        cfg,
        Arc::clone(&shared_snap),
        Arc::clone(&estop_pending),
        cmd_tx,
        |_| {},
    )
    .unwrap();
    let port = srv.bound_port();
    let cert_pem = std::fs::read(&srv.info.cert_path).unwrap();
    let client_cfg = make_tls_client_config(&cert_pem);
    let token = srv.session_token().to_string();

    // 1. Unauthenticated / serves keypad (zero token leakage).
    let (st_root, _, body_root) = https_raw_request(
        port,
        Arc::clone(&client_cfg),
        "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(st_root, 200);
    let root_txt = String::from_utf8(body_root).unwrap();
    assert!(root_txt.contains("输入 6 位配对码"));
    assert!(!root_txt.contains(&token));

    // 2. Unauthenticated /health NEVER leaks pin, session_token, or paired URL.
    let (st_h, _, body_h) = https_raw_request(
        port,
        Arc::clone(&client_cfg),
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(st_h, 200);
    let health_txt = String::from_utf8(body_h).unwrap();
    let health: Value = serde_json::from_str(&health_txt).unwrap();
    assert_eq!(health["service"], "pico4_xr_rust");
    assert_eq!(health["auth_required"], true);
    assert!(!health_txt.contains(&token));
    assert!(health.get("pin").is_none());
    assert!(health.get("https_url").is_none());
    assert!(health.get("paired_full_url").is_none());

    // 3. Unauthenticated /api/state, /api/triple_view.jpg, and /ws (with or without Upgrade) fail closed with 401.
    for path in ["/api/state", "/api/triple_view.jpg", "/ws"] {
        let (st, _, _) = https_raw_request(
            port,
            Arc::clone(&client_cfg),
            &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
        );
        assert_eq!(st, 401, "expected 401 for {path}");
    }
    let (st_ws_upg, _, _) = https_raw_request(
        port,
        Arc::clone(&client_cfg),
        "GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
    );
    assert_eq!(st_ws_upg, 401, "expected 401 for unauthenticated WS upgrade");

    // 4. POST /api/pair redeems valid PIN and returns redirect URL.
    let pin = srv.current_pin_formatted();
    let pair_body = json!({ "pin": pin }).to_string();
    let pair_req = format!(
        "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{pair_body}",
        pair_body.len()
    );
    let (st_p, _, body_p) = https_raw_request(port, Arc::clone(&client_cfg), &pair_req);
    assert_eq!(st_p, 200);
    let pair_json: Value = serde_json::from_slice(&body_p).unwrap();
    assert_eq!(pair_json["ok"], true);
    assert_eq!(pair_json["redirect_url"], format!("/?token={token}"));

    // 5. Authenticated GET / returns WebXR UI without baked token.
    let (st_auth, _, body_auth) = https_raw_request(
        port,
        Arc::clone(&client_cfg),
        &format!("GET /?token={token} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(st_auth, 200);
    let ui_txt = String::from_utf8(body_auth).unwrap();
    assert!(ui_txt.contains("DoRobot PICO 4 Ultra WebXR"));
    assert!(!ui_txt.contains(&token));

    // Wait briefly for compositor to emit first JPEG.
    let t0 = Instant::now();
    while srv.frames_composed() == 0 && t0.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(srv.frames_composed() >= 1);

    // 6. Real rustls + tungstenite WSS connection streams JPEG + status JSON.
    let ws_url = format!("wss://127.0.0.1:{port}/ws?token={token}");
    let tcp1 = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp1.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let (mut ws1, _) = tungstenite::client_tls_with_config(
        &ws_url,
        tcp1,
        None,
        Some(Connector::Rustls(Arc::clone(&client_cfg))),
    )
    .unwrap();
    let mut got_jpeg = false;
    let mut got_status = false;
    let ws_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < ws_deadline && !(got_jpeg && got_status) {
        match ws1.read().unwrap() {
            Message::Binary(b) if b.starts_with(&[0xFF, 0xD8]) => got_jpeg = true,
            Message::Text(t) => {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    if v["type"] == "status" {
                        got_status = true;
                    }
                }
            }
            _ => {}
        }
    }
    assert!(got_jpeg, "did not receive JPEG binary frame over WSS");
    assert!(got_status, "did not receive status JSON over WSS");

    // 7. First client sends xr_frame (claims control); second client gets conflict alert.
    ws1.send(Message::Text(
        json!({
            "type": "xr_frame",
            "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
            "left": {"pos": [-0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0},
            "right": {"pos": [0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0}
        })
        .to_string(),
    ))
    .unwrap();
    let tcp2 = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp2.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let (mut ws2, _) = tungstenite::client_tls_with_config(
        &ws_url,
        tcp2,
        None,
        Some(Connector::Rustls(Arc::clone(&client_cfg))),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(80));
    ws2.send(Message::Text(json!({"type": "vr_session_start", "client": "Rogue"}).to_string())).unwrap();
    let mut got_conflict = false;
    let conflict_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < conflict_deadline {
        match ws2.read() {
            Ok(Message::Text(t)) if t.contains("Another headset") => {
                got_conflict = true;
                break;
            }
            Ok(Message::Binary(_)) | Ok(Message::Text(_)) | Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {}
            _ => break,
        }
    }
    assert!(got_conflict, "second headset did not receive conflict alert");

    // 8. Left X E-STOP sets estop_pending and sends TriggerEstop immediately.
    ws1.send(Message::Text(
        json!({
            "type": "xr_frame",
            "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
            "left": {"pos": [-0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0, "a": true},
            "right": {"pos": [0.2, 1.2, -0.3], "grip": 0.9, "trigger": 0.5}
        })
        .to_string(),
    ))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_estop = false;
    while Instant::now() < deadline {
        if let Ok(WorkerMsg::Intent {
            intent: UnifiedOrchIntent::TriggerEstop,
            ..
        }) = cmd_rx.recv_timeout(Duration::from_millis(50))
        {
            saw_estop = true;
            break;
        }
    }
    assert!(saw_estop, "Left X did not forward TriggerEstop");
    assert!(estop_pending.load(Ordering::SeqCst));

    let _ = ws2.close(None);
    let _ = ws1.close(None);
    srv.stop();
}

#[test]
fn idle_wss_client_stays_connected_past_socket_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
    let estop = Arc::new(AtomicBool::new(false));
    let (tx, _rx) = mpsc::channel();
    let cfg = Pico4ServerConfig {
        lan_host: "127.0.0.1".into(),
        bind_host: "127.0.0.1".into(),
        port: 0,
        relay_url: None,
        cert_dir: tmp.path().join("tls"),
        fps: 10.0,
        jpeg_quality: 70,
    };
    let mut srv = Pico4WebXrServer::start(cfg, snap, estop, tx, |_| {}).unwrap();
    let port = srv.bound_port();
    let cert_pem = std::fs::read(&srv.info.cert_path).unwrap();
    let client_cfg = make_tls_client_config(&cert_pem);
    let ws_url = format!("wss://127.0.0.1:{port}/ws?token={}", srv.session_token());
    let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let (mut ws, _) = tungstenite::client_tls_with_config(
        &ws_url,
        tcp,
        None,
        Some(Connector::Rustls(client_cfg)),
    )
    .unwrap();
    // Wait past legacy 1s recv timeout without sending anything.
    std::thread::sleep(Duration::from_millis(1200));
    match ws.get_ref() {
        MaybeTlsStream::Rustls(s) => {
            s.sock.set_nonblocking(false).unwrap();
        }
        _ => {}
    }
    let msg = ws.read().expect("idle WSS client dropped prematurely");
    assert!(matches!(msg, Message::Binary(_) | Message::Text(_) | Message::Ping(_)));
    let _ = ws.close(None);
    srv.stop();
}

#[test]
fn s4_pairing_keypad_and_hud_wcag_contrast() {
    let html = std::str::from_utf8(PAIRING_KEYPAD_HTML).unwrap();
    assert!(html.contains("#eef2f7"));
    assert!(html.contains("#0a0e14"));
    assert!(html.contains("#131a24"));
    assert!(html.contains("#2557a7"));
    assert!(wcag_contrast([0xee, 0xf2, 0xf7], [0x0a, 0x0e, 0x14]) >= 4.5);
    assert!(wcag_contrast([0xee, 0xf2, 0xf7], [0x13, 0x1a, 0x24]) >= 4.5);
    assert!(wcag_contrast([0xee, 0xf2, 0xf7], [0x25, 0x57, 0xa7]) >= 4.5);
    for fg in [WHITE, GREEN, AMBER, RED] {
        let cr = wcag_contrast(fg, LAMP_BG);
        assert!(cr >= 4.5, "HUD color {fg:?} contrast {cr:.2} < 4.5");
    }
}

#[test]
fn p2_ux_2_relay_mode_preserves_real_lan_host_and_lan_restart_restores_url() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
    let estop = Arc::new(AtomicBool::new(false));
    let (tx, _rx) = mpsc::channel();
    let mut relay_srv = Pico4WebXrServer::start(
        Pico4ServerConfig {
            lan_host: "192.168.123.103".into(),
            bind_host: "127.0.0.1".into(),
            port: 0,
            relay_url: Some("https://vr-test.example.com".into()),
            cert_dir: tmp.path().join("tls"),
            fps: 10.0,
            jpeg_quality: 70,
        },
        Arc::clone(&snap),
        Arc::clone(&estop),
        tx.clone(),
        |_| {},
    )
    .unwrap();
    assert_eq!(relay_srv.info.lan_host, "192.168.123.103");
    assert_eq!(relay_srv.info.pairing_url, "https://vr-test.example.com");
    assert!(relay_srv.info.relay_mode);
    let preserved_lan = relay_srv.info.lan_host.clone();
    relay_srv.stop();

    let mut lan_srv = Pico4WebXrServer::start(
        Pico4ServerConfig {
            lan_host: preserved_lan,
            bind_host: "127.0.0.1".into(),
            port: 0,
            relay_url: None,
            cert_dir: tmp.path().join("tls"),
            fps: 10.0,
            jpeg_quality: 70,
        },
        snap,
        estop,
        tx,
        |_| {},
    )
    .unwrap();
    assert_eq!(lan_srv.info.lan_host, "192.168.123.103");
    assert_eq!(
        lan_srv.info.pairing_url,
        format!("https://192.168.123.103:{}", lan_srv.bound_port())
    );
    assert!(!lan_srv.info.relay_mode);
    lan_srv.stop();
}

fn build_masked_ws_frame(fin: bool, rsv: u8, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(((fin as u8) << 7) | ((rsv & 0x07) << 4) | (opcode & 0x0F));
    let len = payload.len();
    if len <= 125 {
        out.push(0x80 | (len as u8));
    } else if len <= u16::MAX as usize {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask = [0x37u8, 0xFA, 0x21, 0x3D];
    out.extend_from_slice(&mask);
    for (i, b) in payload.iter().enumerate() {
        out.push(*b ^ mask[i & 3]);
    }
    out
}

#[test]
fn p1_1_ws_frame_decoder_partial_chunks_interleaved_pong_and_control_invariants() {
    use super::ws::{WsFrameDecoder, WsIncoming, OP_CONT, OP_PING, OP_PONG, OP_TEXT};

    let mut dec = WsFrameDecoder::new();
    let mut stream = Vec::new();
    stream.extend_from_slice(&build_masked_ws_frame(false, 0, OP_TEXT, br#"{"type":"#));
    stream.extend_from_slice(&build_masked_ws_frame(true, 0, OP_PONG, b"hb"));
    stream.extend_from_slice(&build_masked_ws_frame(true, 0, OP_CONT, br#""xr_frame"}"#));

    let mut events = Vec::new();
    for b in stream {
        dec.push_bytes(&[b]).unwrap();
        while let Some(ev) = dec.next_frame().unwrap() {
            events.push(ev);
        }
    }
    assert_eq!(
        events,
        vec![
            WsIncoming::Pong(b"hb".to_vec()),
            WsIncoming::Text(r#"{"type":"xr_frame"}"#.into()),
        ]
    );

    // Fragmented Ping forbidden.
    let mut bad1 = WsFrameDecoder::new();
    bad1.push_bytes(&build_masked_ws_frame(false, 0, OP_PING, b"x")).unwrap();
    assert!(bad1.next_frame().is_err());

    // Oversized Ping (> 125 bytes) forbidden.
    let mut bad2 = WsFrameDecoder::new();
    bad2.push_bytes(&build_masked_ws_frame(true, 0, OP_PING, &vec![b'a'; 126])).unwrap();
    assert!(bad2.next_frame().is_err());

    // New OP_TEXT during fragmented message forbidden.
    let mut bad3 = WsFrameDecoder::new();
    bad3.push_bytes(&build_masked_ws_frame(false, 0, OP_TEXT, b"part1")).unwrap();
    assert!(bad3.next_frame().unwrap().is_none());
    bad3.push_bytes(&build_masked_ws_frame(true, 0, OP_TEXT, b"interrupt")).unwrap();
    assert!(bad3.next_frame().is_err());

    // Non-zero RSV bits forbidden.
    let mut bad4 = WsFrameDecoder::new();
    bad4.push_bytes(&build_masked_ws_frame(true, 1, OP_TEXT, b"hi")).unwrap();
    assert!(bad4.next_frame().is_err());

    // Unmasked client frame forbidden.
    let mut bad5 = WsFrameDecoder::new();
    bad5.push_bytes(&[0x81, 0x02, b'h', b'i']).unwrap();
    assert!(bad5.next_frame().is_err());
}

#[test]
fn p1_2_p2_1_p2_2_pair_security_ipv6_san_and_manual_token_rotation() {
    let tmp = tempfile::tempdir().unwrap();
    let b_v6 = ensure_tls_cert(&tmp.path().join("tls_v6"), "[2001:db8::1]").unwrap();
    assert_eq!(b_v6.san_host, "2001:db8::1");
    assert!(ensure_tls_cert(&tmp.path().join("tls_bad"), "bad host/name:80").is_err());

    let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
    let estop = Arc::new(AtomicBool::new(false));
    let (tx, _rx) = mpsc::channel();
    let mut srv = Pico4WebXrServer::start(
        Pico4ServerConfig {
            lan_host: "127.0.0.1".into(),
            bind_host: "127.0.0.1".into(),
            port: 0,
            relay_url: None,
            cert_dir: tmp.path().join("tls_sec"),
            fps: 10.0,
            jpeg_quality: 70,
        },
        snap,
        estop,
        tx,
        |_| {},
    )
    .unwrap();
    let port = srv.bound_port();
    let cert_pem = std::fs::read(&srv.info.cert_path).unwrap();
    let client_cfg = make_tls_client_config(&cert_pem);
    let old_token = srv.session_token();

    // Cross-origin, cross-site, bad Host, and text/plain POST /api/pair MUST fail BEFORE PIN verify (no lockout).
    let bad_reqs = [
        (415u16, format!("POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: text/plain\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{{\"pin\":\"000000\"}}")),
        (403, format!("POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{{\"pin\":\"000000\"}}")),
        (403, format!("POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: cross-site\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{{\"pin\":\"000000\"}}")),
        (403, "POST /api/pair HTTP/1.1\r\nHost: evil.example\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"pin\":\"000000\"}".to_string()),
        (403, format!("GET /ws?token={old_token} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")),
        (400, format!("GET /health HTTP/1.1\r\nHost : 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")),
        (400, format!("POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n0\r\n\r\n")),
        (400, format!("POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 2\r\nContent-Length: 2\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{{}}")),
    ];
    for (expected, raw) in bad_reqs {
        let (st, _, _) = https_raw_request(port, Arc::clone(&client_cfg), &raw);
        assert_eq!(st, expected, "unexpected status for req: {raw}");
    }

    // Legitimate pairing STILL succeeds (PIN was never locked out by rejected probes).
    let pin = srv.current_pin_formatted();
    let ok_body = json!({ "pin": pin }).to_string();
    let (st_ok, _, _) = https_raw_request(
        port,
        Arc::clone(&client_cfg),
        &format!("POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_body}", ok_body.len()),
    );
    assert_eq!(st_ok, 200);

    // Connect live WSS client with old_token, then rotate manually -> token changes & WSS disconnects.
    let ws_url = format!("wss://127.0.0.1:{port}/ws?token={old_token}");
    let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (mut ws, _) = tungstenite::client_tls_with_config(
        &ws_url,
        tcp,
        None,
        Some(Connector::Rustls(Arc::clone(&client_cfg))),
    )
    .unwrap();
    let _info = srv.rotate_pairing_pin("manual");
    let new_token = srv.session_token();
    assert_ne!(new_token, old_token);
    assert!(srv.paired_full_url().contains(&new_token));

    let (st_old_tok, _, _) = https_raw_request(
        port,
        Arc::clone(&client_cfg),
        &format!("GET /api/state?token={old_token} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(st_old_tok, 401);

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut disconnected = false;
    while Instant::now() < deadline {
        match ws.read() {
            Ok(Message::Close(_)) | Err(_) => {
                disconnected = true;
                break;
            }
            Ok(_) => {}
        }
    }
    assert!(disconnected, "active WSS client was not disconnected after manual token rotation");
    srv.stop();
}

#[test]
fn p0_0_head_yaw_rotated_clutch_delta_maps_forward_to_robot_x() {
    let mut b = ControllerGestureBridge::new(1.0);
    let yaw = std::f64::consts::FRAC_PI_2;
    let qy = (yaw * 0.5).sin();
    let qw = (yaw * 0.5).cos();

    // Engage grip at yaw = +90 deg (head facing -X in WebXR).
    let (p0, _) = b.process_frame(
        &json!({
            "head": {"pos": [0.0, 1.5, 0.0], "quat": [0.0, qy, 0.0, qw]},
            "left": {"pos": [0.0, 1.1, 0.0], "grip": 0.9, "trigger": 0.0},
            "right": {"pos": [0.2, 1.1, -0.4], "grip": 0.0, "trigger": 0.0}
        }),
        1.0,
        "Recording",
        "ep1",
        0,
        Some(CaptureStage::Recording),
        true,
        false,
        false,
    );
    assert_eq!(p0.left_xyz, [0.30, 0.20, 1.00]);

    // Turning head while hand stays stationary at anchor must NOT move robot arm.
    let (p_turn, _) = b.process_frame(
        &json!({
            "head": {"pos": [0.0, 1.5, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
            "left": {"pos": [0.0, 1.1, 0.0], "grip": 0.9, "trigger": 0.0},
            "right": {"pos": [0.2, 1.1, -0.4], "grip": 0.0, "trigger": 0.0}
        }),
        1.05,
        "Recording",
        "ep1",
        0,
        Some(CaptureStage::Recording),
        true,
        false,
        false,
    );
    assert_eq!(p_turn.left_xyz, [0.30, 0.20, 1.00]);

    // Moving hand along operator forward (-X at yaw=+90 deg) by 0.10m must advance robot +X by +0.10m.
    let (p_fwd, _) = b.process_frame(
        &json!({
            "head": {"pos": [0.0, 1.5, 0.0], "quat": [0.0, qy, 0.0, qw]},
            "left": {"pos": [-0.10, 1.1, 0.0], "grip": 0.9, "trigger": 0.0},
            "right": {"pos": [0.2, 1.1, -0.4], "grip": 0.0, "trigger": 0.0}
        }),
        1.10,
        "Recording",
        "ep1",
        0,
        Some(CaptureStage::Recording),
        true,
        false,
        false,
    );
    assert!((p_fwd.left_xyz[0] - 0.40).abs() < 1e-3, "got {:?}", p_fwd.left_xyz);
    assert!((p_fwd.left_xyz[1] - 0.20).abs() < 1e-3, "got {:?}", p_fwd.left_xyz);
}

#[test]
fn red_green_issue145_non_controller_client_can_trigger_estop() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
    let estop_pending = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let mut srv = Pico4WebXrServer::start(
        Pico4ServerConfig {
            lan_host: "127.0.0.1".into(),
            bind_host: "127.0.0.1".into(),
            port: 0,
            relay_url: None,
            cert_dir: tmp.path().join("tls_non_owner_estop"),
            fps: 10.0,
            jpeg_quality: 70,
        },
        snap,
        Arc::clone(&estop_pending),
        cmd_tx,
        |_| {},
    )
    .unwrap();
    let port = srv.bound_port();
    let tok = srv.session_token();
    let cert_pem = std::fs::read(&srv.info.cert_path).unwrap();
    let client_cfg = make_tls_client_config(&cert_pem);
    let ws_url = format!("wss://127.0.0.1:{port}/ws?token={tok}");

    let t1 = TcpStream::connect(("127.0.0.1", port)).unwrap();
    t1.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (mut ws1, _) = tungstenite::client_tls_with_config(
        &ws_url,
        t1,
        None,
        Some(Connector::Rustls(Arc::clone(&client_cfg))),
    )
    .unwrap();
    let t2 = TcpStream::connect(("127.0.0.1", port)).unwrap();
    t2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (mut ws2, _) = tungstenite::client_tls_with_config(
        &ws_url,
        t2,
        None,
        Some(Connector::Rustls(client_cfg)),
    )
    .unwrap();

    // ws1 claims active_controller ownership.
    ws1.send(Message::Text(json!({"type": "vr_session_start", "client": "Owner"}).to_string())).unwrap();
    std::thread::sleep(Duration::from_millis(80));

    // Authenticated non-controller ws2 sends Left-X rising edge inside xr_frame -> MUST trigger E-STOP!
    ws2.send(Message::Text(
        json!({
            "type": "xr_frame",
            "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
            "left": {"pos": [-0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0, "a": true},
            "right": {"pos": [0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0}
        })
        .to_string(),
    ))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_first = false;
    while Instant::now() < deadline {
        if let Ok(WorkerMsg::Intent {
            intent: UnifiedOrchIntent::TriggerEstop,
            ..
        }) = cmd_rx.recv_timeout(Duration::from_millis(50))
        {
            saw_first = true;
            break;
        }
    }
    assert!(saw_first, "non-controller Left X did not trigger E-STOP");
    assert!(estop_pending.load(Ordering::SeqCst));

    // Explicit {"type":"estop"} from non-controller also triggers E-STOP immediately.
    estop_pending.store(false, Ordering::SeqCst);
    ws2.send(Message::Text(json!({"type": "estop"}).to_string())).unwrap();
    let deadline2 = Instant::now() + Duration::from_secs(2);
    let mut saw_second = false;
    while Instant::now() < deadline2 {
        if let Ok(WorkerMsg::Intent {
            intent: UnifiedOrchIntent::TriggerEstop,
            ..
        }) = cmd_rx.recv_timeout(Duration::from_millis(50))
        {
            saw_second = true;
            break;
        }
    }
    assert!(saw_second, "non-controller explicit estop did not trigger E-STOP");
    assert!(estop_pending.load(Ordering::SeqCst));

    let _ = ws2.close(None);
    let _ = ws1.close(None);
    srv.stop();
}

#[test]
fn red_green_issue145_half_open_controller_evicted_on_missed_pong() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
    let estop_pending = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let mut srv = Pico4WebXrServer::start_with_ws_timeouts_for_test(
        Pico4ServerConfig {
            lan_host: "127.0.0.1".into(),
            bind_host: "127.0.0.1".into(),
            port: 0,
            relay_url: None,
            cert_dir: tmp.path().join("tls_half_open"),
            fps: 10.0,
            jpeg_quality: 70,
        },
        snap,
        estop_pending,
        cmd_tx,
        |_| {},
        Duration::from_millis(60),
        Duration::from_millis(120),
    )
    .unwrap();
    let port = srv.bound_port();
    let tok = srv.session_token();
    let cert_pem = std::fs::read(&srv.info.cert_path).unwrap();
    let client_cfg = make_tls_client_config(&cert_pem);
    let ws_url = format!("wss://127.0.0.1:{port}/ws?token={tok}");

    let t1 = TcpStream::connect(("127.0.0.1", port)).unwrap();
    t1.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (mut ws1, _) = tungstenite::client_tls_with_config(
        &ws_url,
        t1,
        None,
        Some(Connector::Rustls(Arc::clone(&client_cfg))),
    )
    .unwrap();
    ws1.send(Message::Text(json!({"type": "vr_session_start", "client": "HalfOpen"}).to_string())).unwrap();
    // Do NOT read/pong on ws1 — simulate a half-open stalled headset!
    std::thread::sleep(Duration::from_millis(320));

    let t2 = TcpStream::connect(("127.0.0.1", port)).unwrap();
    t2.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let (mut ws2, _) = tungstenite::client_tls_with_config(
        &ws_url,
        t2,
        None,
        Some(Connector::Rustls(client_cfg)),
    )
    .unwrap();
    ws2.send(Message::Text(json!({"type": "vr_session_start", "client": "Successor"}).to_string())).unwrap();
    // Positively verify ws2 acquired controller ownership (no conflict, active xr_frame accepted).
    ws2.send(Message::Text(
        json!({
            "type": "xr_frame",
            "head": {"pos": [0.0, 1.6, 0.0], "quat": [0.0, 0.0, 0.0, 1.0]},
            "left": {"pos": [-0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0},
            "right": {"pos": [0.2, 1.2, -0.3], "grip": 0.0, "trigger": 0.0}
        })
        .to_string(),
    ))
    .unwrap();

    let mut got_conflict = false;
    let mut got_status = false;
    let deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < deadline && !got_status {
        match ws2.read() {
            Ok(Message::Text(t)) if t.contains("Another headset") => {
                got_conflict = true;
                break;
            }
            Ok(Message::Text(t)) if t.contains("\"type\":\"status\"") => {
                got_status = true;
                break;
            }
            Ok(Message::Text(_)) | Ok(Message::Binary(_)) | Ok(Message::Ping(_)) | Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => {}
            Ok(Message::Close(_)) | Err(_) => break,
        }
    }
    let mut got_ws2_pose = false;
    let pose_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < pose_deadline {
        match cmd_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(WorkerMsg::Intent {
                intent: UnifiedOrchIntent::SimVrUpdatePose(_),
                ..
            }) => {
                got_ws2_pose = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(!got_conflict, "half-open controller kept active_controller after missed pong");
    assert!(got_status, "successor ws2 must receive active status frame without closing");
    assert!(got_ws2_pose, "successor ws2 must own VR control and deliver xr_frame intent");
    let _ = ws2.close(None);
    drop(ws1);
    srv.stop();
}

#[test]
fn red_green_issue145_expired_pin_rotates_proactively_without_verify() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
    let estop_pending = Arc::new(AtomicBool::new(false));
    let (cmd_tx, _cmd_rx) = mpsc::channel();
    let reasons = Arc::new(Mutex::new(Vec::<String>::new()));
    let reasons_cb = Arc::clone(&reasons);
    let mut srv = Pico4WebXrServer::start(
        Pico4ServerConfig {
            lan_host: "127.0.0.1".into(),
            bind_host: "127.0.0.1".into(),
            port: 0,
            relay_url: None,
            cert_dir: tmp.path().join("tls_pin_exp"),
            fps: 10.0,
            jpeg_quality: 70,
        },
        snap,
        estop_pending,
        cmd_tx,
        move |info| {
            reasons_cb.lock().unwrap().push(info.reason.to_string());
        },
    )
    .unwrap();

    let initial_pin = srv.current_pin_formatted();
    srv.expire_pin_now_for_test();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if reasons.lock().unwrap().iter().any(|r| r == "expired") {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        reasons.lock().unwrap().iter().any(|r| r == "expired"),
        "expired PIN did not proactively rotate without verify()"
    );
    assert_ne!(srv.current_pin_formatted(), initial_pin);
    srv.stop();
}

#[test]
fn red_green_issue145_concurrent_pin_verify_and_relay_url_reject() {
    let state = Arc::new(PairingPinState::new("tok-race".into(), |_| {}));
    let pin = state.current_pin();
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let s = Arc::clone(&state);
        let p = pin.clone();
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            s.verify(&p).0
        }));
    }
    let codes: Vec<u16> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        codes.iter().filter(|&&c| c == 200).count(),
        1,
        "exactly one concurrent verify may redeem the one-time PIN: {codes:?}"
    );

    let tmp = tempfile::tempdir().unwrap();
    for bad_relay in [
        "https://relay.example.com/?token=x",
        "https://relay.example.com/#frag",
        "https://user:pass@relay.example.com",
    ] {
        let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
        let estop = Arc::new(AtomicBool::new(false));
        let (tx, _rx) = mpsc::channel();
        let cfg = Pico4ServerConfig {
            lan_host: "127.0.0.1".into(),
            bind_host: "127.0.0.1".into(),
            port: 0,
            relay_url: Some(bad_relay.into()),
            cert_dir: tmp.path().join("tls_bad_relay"),
            fps: 10.0,
            jpeg_quality: 70,
        };
        assert!(
            Pico4WebXrServer::start(cfg, snap, estop, tx, |_| {}).is_err(),
            "relay_url must reject {bad_relay}"
        );
    }
}

#[test]
fn red_green_issue145_s3_api_pair_error_contract_table() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = Arc::new(RwLock::new(UnifiedOrchSnapshot::default()));
    let estop = Arc::new(AtomicBool::new(false));
    let (tx, _rx) = mpsc::channel();
    let mut srv = Pico4WebXrServer::start(
        Pico4ServerConfig {
            lan_host: "127.0.0.1".into(),
            bind_host: "127.0.0.1".into(),
            port: 0,
            relay_url: None,
            cert_dir: tmp.path().join("tls_pair_s3"),
            fps: 10.0,
            jpeg_quality: 70,
        },
        snap,
        estop,
        tx,
        |_| {},
    )
    .unwrap();
    let port = srv.bound_port();
    let cert_pem = std::fs::read(&srv.info.cert_path).unwrap();
    let client_cfg = make_tls_client_config(&cert_pem);

    let cases: Vec<(&str, String, u16, &str, bool)> = vec![
        (
            "bad_origin",
            "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"pin\":\"000000\"}".into(),
            403,
            "E_FORBIDDEN",
            false,
        ),
        (
            "bad_content_type",
            "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: text/plain\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"pin\":\"000000\"}".into(),
            415,
            "E_UNSUPPORTED_MEDIA_TYPE",
            false,
        ),
        (
            "missing_content_length",
            "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n".into(),
            400,
            "E_INPUT_INVALID",
            false,
        ),
        (
            "invalid_json",
            "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 3\r\nConnection: close\r\n\r\n{x}".into(),
            400,
            "E_INPUT_INVALID",
            false,
        ),
        (
            "wrong_pin",
            "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"pin\":\"000000\"}".into(),
            401,
            "E_UNAUTHORIZED",
            true,
        ),
    ];
    for (name, req, want_st, want_code, want_rec) in cases {
        let (st, _, body) = https_raw_request(port, Arc::clone(&client_cfg), &req);
        let j: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        assert_eq!(st, want_st, "case {name}: {j}");
        assert_eq!(j["error_code"].as_str(), Some(want_code), "case {name}: {j}");
        assert_eq!(j["recoverable"].as_bool(), Some(want_rec), "case {name}: {j}");
    }

    // Trigger lockout -> 429 E_PIN_LOCKED, recoverable=false.
    let mut last = (0u16, Value::Null);
    for _ in 0..super::auth::PAIRING_PIN_MAX_FAILS {
        let (st, _, body) = https_raw_request(
            port,
            Arc::clone(&client_cfg),
            "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"pin\":\"000000\"}",
        );
        last = (st, serde_json::from_slice(&body).unwrap_or(Value::Null));
    }
    assert_eq!(last.0, 429, "{last:?}");
    assert_eq!(last.1["error_code"].as_str(), Some("E_PIN_LOCKED"));
    assert_eq!(last.1["recoverable"].as_bool(), Some(false));

    // Verify 401 E_PIN_EXPIRED (recoverable=true) deterministically without racing the
    // background proactive rotation ticker (tested separately above).
    let exp_state = PairingPinState::new("tok-exp-contract".into(), |_| {});
    exp_state.expire_now_for_test();
    let (st_exp, j_exp) = exp_state.verify("000000");
    assert_eq!(st_exp, 401, "{j_exp}");
    assert_eq!(j_exp["error_code"].as_str(), Some("E_PIN_EXPIRED"));
    assert_eq!(j_exp["recoverable"].as_bool(), Some(true));

    srv.stop();
}
