//! S2/S3 contract tests and full zero-hardware E2E Sim-VR -> LeRobot v3 -> ClosedLoop -> Mock 5090 tests.

use super::{dsim_ext::{decode_wire_joint_command, TAG_VR_POSE}, *};
use crate::closed_loop::{
    ClosedLoopIntent, ClosedLoopService, ComputeTier, EnvironmentMode, QaMetrics,
    RobotProfileId, TierWeightPin, TrainingJobPhase, TrainingTargetConfig, TrainingTransport,
};
use dorobot_studio_core::{
    arp_backend::ArpState,
    data::LeRobotDataset,
    guided_session::{GuidedState, RecorderState, SafetyState, TrackingState},
};
use dorobot_sim_protocol::{
    read_frame, write_frame, DsimFrame, TAG_IMAGE, TAG_JOINT_COMMAND, TAG_JOINT_STATE,
};
use serde_json::{json, Value};
use std::sync::mpsc;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

fn wait_for<F: Fn(&UnifiedOrchSnapshot) -> bool>(
    svc: &mut UnifiedOrchService,
    timeout: Duration,
    desc: &str,
    pred: F,
) -> UnifiedOrchSnapshot {
    let deadline = Instant::now() + timeout;
    loop {
        svc.poll();
        let snap = svc.state().clone();
        if pred(&snap) {
            return snap;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {desc}; last snap: arp={:?} guided={:?} rec={:?} err={:?} status={}",
            snap.arp_state,
            snap.guided_state,
            snap.recorder_status,
            snap.last_error,
            snap.status,
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn s3_unified_orch_error_contract_table() {
    let cases: &[(UnifiedOrchError, (u16, &str, bool))] = &[
        (
            UnifiedOrchError::InvalidConfig("bad".into()),
            (400, "E_INPUT_INVALID", false),
        ),
        (
            UnifiedOrchError::HandlessProfileBlocked("agibot_a3".into()),
            (400, "E_CAPABILITY_UNSUPPORTED", false),
        ),
        (
            UnifiedOrchError::NotConnected,
            (409, "E_NOT_CONNECTED", true),
        ),
        (
            UnifiedOrchError::LeaseNotHeld,
            (409, "E_LEASE_REQUIRED", true),
        ),
        (
            UnifiedOrchError::InvalidState("uncalibrated".into()),
            (409, "E_INVALID_STATE", false),
        ),
        (
            UnifiedOrchError::EstopLatched,
            (423, "E_ESTOP_LATCHED", false),
        ),
        (
            UnifiedOrchError::StopUnconfirmed("unconfirmed".into()),
            (503, "E_STOP_UNCONFIRMED", true),
        ),
        (UnifiedOrchError::Cancelled, (499, "E_CANCELLED", true)),
        (
            UnifiedOrchError::TransportUnreachable("down".into()),
            (503, "E_ORCH_UNREACHABLE", true),
        ),
        (
            UnifiedOrchError::Timeout("slow".into()),
            (504, "E_ORCH_TIMEOUT", true),
        ),
        (
            UnifiedOrchError::Internal("boom".into()),
            (500, "E_INTERNAL", false),
        ),
    ];
    for (err, expected) in cases {
        assert_eq!(err.contract(), *expected, "mismatch for {err:?}");
    }
}

#[test]
fn s2_sim_vr_pose_matches_real_robot_profile_json_schemas() {
    use sha2::{Digest, Sha256};

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let snapshot_path = manifest_dir.join("../../tools/g1_workbench/dorobot_profiles_snapshot.json");
    assert!(
        snapshot_path.is_file(),
        "Vendored robot profiles snapshot not found: {}",
        snapshot_path.display()
    );
    let snapshot: Value = serde_json::from_slice(&fs::read(&snapshot_path).unwrap()).unwrap();
    let files_sha = snapshot["files_sha256"].as_object().unwrap();
    let profiles = snapshot["profiles"].as_object().unwrap();
    assert_eq!(profiles.len(), 13, "Expected all 13 dorobot robot profiles in snapshot");

    // When sibling dorobot checkout is present locally, verify zero drift against canonical LF bytes and JSON schema.
    if let Some(profiles_dir) = manifest_dir
        .ancestors()
        .map(|a| a.join("dorobot/configs/robot_profiles"))
        .find(|p| p.is_dir())
    {
        for (stem, expected_sha) in files_sha {
            let live_path = profiles_dir.join(format!("{stem}.json"));
            let raw = fs::read(&live_path)
                .unwrap_or_else(|e| panic!("missing live profile {}: {e}", live_path.display()));
            let canonical_lf: Vec<u8> = raw
                .iter()
                .copied()
                .enumerate()
                .filter_map(|(i, b)| {
                    if b == b'\r' && raw.get(i + 1) == Some(&b'\n') {
                        None
                    } else {
                        Some(b)
                    }
                })
                .collect();
            let actual_sha = format!("{:x}", Sha256::digest(&canonical_lf));
            assert_eq!(
                actual_sha,
                expected_sha.as_str().unwrap(),
                "vendored profile snapshot drifted (canonical LF SHA-256) for {stem}.json"
            );
            let live_json: Value = serde_json::from_slice(&canonical_lf)
                .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", live_path.display()));
            assert_eq!(
                &live_json,
                &profiles[stem],
                "vendored profile JSON content drifted for {stem}.json"
            );
        }
    }

    let expected_profiles = [
        "unitree_g1_23dof_dex1",
        "unitree_g1_23dof_dex1_real",
        "unitree_g1_23dof_dex1_real_r0",
        "unitree_g1_23dof_dex1_real_bringup",
        "unitree_g1_23dof_dex1_isaac_controllers",
        "g1_23dof_u1",
        "g1_29dof",
        "rebot_b601_rs",
        "dora_max",
    ];
    let mut pose_hi = SimVrPose::default();
    pose_hi.left_xyz = [1.5, 1.0, 1.8];
    pose_hi.right_xyz = [1.5, 1.0, 1.8];
    pose_hi.left_gripper = 1.0;
    pose_hi.right_gripper = 1.0;
    pose_hi.head_yaw_deg = 90.0;
    pose_hi.left_grip_held = true;
    pose_hi.right_grip_held = true;
    pose_hi.calibrated = true;

    let mut pose_lo = SimVrPose::default();
    pose_lo.left_xyz = [-1.0, -1.0, 0.2];
    pose_lo.right_xyz = [-1.0, -1.0, 0.2];
    pose_lo.left_gripper = 0.0;
    pose_lo.right_gripper = 0.0;
    pose_lo.head_yaw_deg = -90.0;
    pose_lo.left_grip_held = true;
    pose_lo.right_grip_held = true;
    pose_lo.calibrated = true;

    let mut checked = 0usize;
    for stem in expected_profiles {
        let doc = &profiles[stem];
        let real_names: Vec<String> = doc["joint_names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let real_lo: Vec<f64> = doc["action_lower"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let real_hi: Vec<f64> = doc["action_upper"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let real_md: Vec<f64> = doc["max_delta_per_step"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let real_units: Vec<String> = doc["units"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();

        for extreme in [&pose_lo, &pose_hi] {
            let (names, positions) = extreme.to_joint_command(stem).unwrap();
            assert_eq!(names, real_names, "joint_names mismatch for {stem}");
            assert_eq!(positions.len(), real_names.len());
            for i in 0..positions.len() {
                let v = positions[i];
                assert!(v.is_finite(), "{stem}[{}] non-finite", names[i]);
                assert!(
                    v >= real_lo[i] - 1e-9 && v <= real_hi[i] + 1e-9,
                    "{stem}[{}] value {v} outside real limits [{}, {}]",
                    names[i], real_lo[i], real_hi[i]
                );
                if real_units[i] == "m" {
                    assert!(v <= 0.0801, "{stem}[{}] metric gripper {v} > 0.0801m", names[i]);
                }
            }
        }

        // Verify per-step delta clamping from neutral state.
        let (_, neutral) = SimVrPose::neutral_joint_state(stem).unwrap();
        let (_, clamped) = pose_hi.to_joint_command_clamped(stem, Some(&neutral)).unwrap();
        for i in 0..clamped.len() {
            let step = (clamped[i] - neutral[i]).abs();
            assert!(
                step <= real_md[i] + 1e-9,
                "{stem}[{}] step {step} exceeded max_delta_per_step {}",
                real_names[i], real_md[i]
            );
        }
        checked += 1;
    }
    assert!(checked >= 8, "S2 test must check >= 8 real profiles, got {checked}");

    // Verify first-frame max_delta clamping AND rebot_b601_rs inverted gripper (0.0 -> open=1.0, 1.0 -> closed=0.0).
    let (_, b_frame0) = pose_lo.to_joint_command_clamped("rebot_b601_rs", None).unwrap();
    assert!((b_frame0[6] - 0.04).abs() < 1e-9, "rebot frame-0 gripper must clamp to max_delta 0.04, got {}", b_frame0[6]);
    let (_, b_open) = pose_lo
        .to_joint_command_clamped("rebot_b601_rs", Some(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.98]))
        .unwrap();
    let (_, b_closed) = pose_hi
        .to_joint_command_clamped("rebot_b601_rs", Some(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.02]))
        .unwrap();
    assert!((b_open[6] - 1.0).abs() < 1e-9, "rebot open gripper must be 1.0, got {}", b_open[6]);
    assert!(b_closed[6].abs() < 1e-9, "rebot closed gripper must be 0.0, got {}", b_closed[6]);

    // Verify per-hand deadman: left grip alone MUST NOT move right-handed rebot_b601_rs or right G1 arm.
    let mut left_only = pose_hi.clone();
    left_only.right_grip_held = false;
    let (_, b_hold) = left_only
        .to_joint_command_clamped("rebot_b601_rs", Some(&[0.1; 7]))
        .unwrap();
    assert_eq!(b_hold, vec![0.1; 7], "left grip alone must not move right-handed B601");
    let (g1_names, g1_base) = SimVrPose::neutral_joint_state("unitree_g1_23dof_dex1").unwrap();
    let (_, g1_left_only) = left_only
        .to_joint_command_clamped("unitree_g1_23dof_dex1", Some(&g1_base))
        .unwrap();
    for (i, name) in g1_names.iter().enumerate() {
        if name.starts_with("right_") {
            assert!((g1_left_only[i] - g1_base[i]).abs() < 1e-9, "left grip alone moved {name}");
        }
    }

    // Handless profiles (A3, dog, Q1) must be rejected for gripper VR teleop.
    for handless in ["agibot_a3", "agibot_a3_vlm_nav", "deeprobotics_dog", "q1"] {
        let err = pose_hi.to_joint_command(handless).unwrap_err();
        assert!(
            matches!(err, UnifiedOrchError::HandlessProfileBlocked(_)),
            "expected HandlessProfileBlocked for {handless}, got {err:?}"
        );
        assert_eq!(err.contract(), (400, "E_CAPABILITY_UNSUPPORTED", false));
    }

    // Unknown profiles must be rejected as InvalidConfig.
    for rejected in ["unknown_robot_99"] {
        let err = pose_hi.to_joint_command(rejected).unwrap_err();
        assert_eq!(err.contract(), (400, "E_INPUT_INVALID", false), "unexpected contract for {rejected}");
    }
}

struct MockTrainServer {
    url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockTrainServer {
    fn start(expected_sha: &'static str, expected_ds_sha: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let polls = Arc::new(Mutex::new(0u32));
        let polls_bg = Arc::clone(&polls);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if first_line.starts_with("POST /v1/training/jobs") {
                    json!({
                        "job_id": "sim-e2e-job"
                    })
                } else if first_line.starts_with("GET /v1/training/jobs/") {
                    let mut p = polls_bg.lock().unwrap();
                    *p += 1;
                    if *p >= 2 {
                        json!({
                            "Succeeded": {
                                "checkpoint_sha256": expected_sha,
                                "dataset_release_sha256": expected_ds_sha,
                                "provenance": "sim",
                                "eval_summary": "sim ok"
                            }
                        })
                    } else {
                        json!({
                            "Running": {
                                "epoch": 1,
                                "total_epochs": 2,
                                "loss": 0.42
                            }
                        })
                    }
                } else {
                    json!({"ok": true})
                };
                let body_s = body.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_s.len(),
                    body_s
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockTrainServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn e2e_sim_vr_loopback_to_lerobot_v3_release_and_mock_remote_training() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();

    // 1. Start zero-hardware loopback (real ARP WS + real Zenoh peer/client + sim recorder).
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "pick-cube".into(),
        steps: vec!["reach".into(), "grasp".into(), "place".into()],
        target_episodes: 1,
    });
    let snap = wait_for(&mut svc, Duration::from_secs(10), "ARP TeleopEnabled", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled && s.heartbeat_ok
    });
    assert_eq!(snap.profile_id, "unitree_g1_23dof_dex1");

    // 2. Tracking loss freezes motion.
    svc.dispatch(UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Lost));
    wait_for(&mut svc, Duration::from_secs(3), "Tracking LOST", |s| {
        s.tracking_status
            .as_ref()
            .is_some_and(|t| t.tracking_state == TrackingState::Lost && t.safety_state == SafetyState::FrozenLost)
    });

    // 3. Restore tracking + calibrate XR.
    svc.dispatch(UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Ok));
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    wait_for(&mut svc, Duration::from_secs(3), "XR calibrated", |s| {
        s.vr_pose.calibrated && s.vr_pose.tracking_state == TrackingState::Ok
    });

    // 4. Start recording, send motion with Grip held, verify deadman hold on Grip release.
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StartEpisode));
    wait_for(&mut svc, Duration::from_secs(5), "Recorder Recording", |s| {
        s.guided_state == GuidedState::Recording
            && s.recorder_status
                .as_ref()
                .is_some_and(|r| r.state == RecorderState::Recording)
    });

    let mut held = SimVrPose::default();
    held.left_grip_held = true;
    held.left_xyz = [0.42, 0.22, 1.05];
    held.left_gripper = 0.7;
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(held.clone()));
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::Pinch));
    wait_for(&mut svc, Duration::from_secs(5), "Recorded frame echoed", |s| {
        s.recorder_status
            .as_ref()
            .is_some_and(|r| r.frame_count >= 1)
    });

    // Releasing Grip holds last safe pose.
    let mut released = held.clone();
    released.left_grip_held = false;
    released.left_xyz = [0.60, 0.30, 1.15];
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(released));
    wait_for(&mut svc, Duration::from_secs(3), "Grip enable hold trace", |s| {
        s.step_trace.iter().any(|l| l.contains("grip enable released"))
    });

    // 5. Mark step -> Stop -> Save as LeRobot v3.
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::MarkStep));
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StopEpisode));
    wait_for(&mut svc, Duration::from_secs(5), "Recorder ReviewReady", |s| {
        s.recorder_status
            .as_ref()
            .is_some_and(|r| r.state == RecorderState::ReviewReady)
    });
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::KeepAndSave));
    let saved = wait_for(&mut svc, Duration::from_secs(8), "LeRobot v3 saved", |s| {
        s.completed_episodes == 1 && s.last_saved_dataset_root.is_some()
    });
    let ds_root = saved.last_saved_dataset_root.clone().unwrap();

    // 6. Verify LeRobotDataset::open + load_episode(0).
    let ds = LeRobotDataset::open(&ds_root).unwrap();
    assert_eq!(ds.info.codebase_version, "v3.0");
    assert_eq!(ds.info.total_episodes, 1);
    let ep = ds.load_episode(0).unwrap();
    assert!(ep.frames.len() >= 2);
    assert_eq!(ep.frames[0].state.len(), 25);

    // 7. ClosedLoop QA release -> verify -> submit to mock HTTP 5090 server -> RegisterTierPin.
    let mut cl = ClosedLoopService::default();
    cl.dispatch(ClosedLoopIntent::BuildRelease {
        dataset_root: ds_root.clone(),
        release_id: "sim-vr-e2e-01".into(),
        robot: RobotProfileId::UnitreeG1Dex1,
        profile_id: "unitree_g1_23dof_dex1".into(),
        provenance: EnvironmentMode::Sim,
        qa: QaMetrics {
            total_frames: ep.frames.len() as u64,
            dropped_frames: 0,
            missing_camera_frames: 0,
            actual_hz: 20.0,
            target_hz: 20.0,
        },
    });
    assert!(cl.state().last_error.is_none(), "{:?}", cl.state().last_error);
    let manifest = cl.state().releases.last().unwrap().clone();
    cl.dispatch(ClosedLoopIntent::VerifyRelease {
        expected_root: ds_root.clone(),
        manifest: manifest.clone(),
    });
    assert!(cl.state().last_error.is_none());

    let ckpt_sha = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
    let train_srv = MockTrainServer::start(ckpt_sha, manifest.bundle_sha256.clone());
    let release_sha = manifest.bundle_sha256.clone();
    cl.dispatch(ClosedLoopIntent::SubmitVerifiedReleaseTraining {
        config: TrainingTargetConfig {
            host_url: train_srv.url.clone(),
            transport: TrainingTransport::Http,
            bearer_token: None,
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        },
        job_id: "sim-e2e-job".into(),
        expected_root: ds_root,
        manifest,
        dataset_uri: "file:///sim-vr".into(),
        policy_arch: "act".into(),
        epochs: 2,
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cl.poll();
        if matches!(
            cl.state().remote_training.phase,
            TrainingJobPhase::Succeeded { .. }
        ) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "training did not succeed: {:?}",
            cl.state()
        );
        thread::sleep(Duration::from_millis(25));
    }
    match &cl.state().remote_training.phase {
        TrainingJobPhase::Succeeded {
            checkpoint_sha256, ..
        } => assert_eq!(checkpoint_sha256, ckpt_sha),
        other => panic!("expected Succeeded, got {other:?}"),
    }
    cl.dispatch(ClosedLoopIntent::RegisterTierPin {
        pin: TierWeightPin {
            tier: ComputeTier::Edge5090,
            target_soc: ComputeTier::Edge5090.target_soc().into(),
            profile_id: "unitree_g1_23dof_dex1".into(),
            release_sha256: release_sha,
            weights_sha256: ckpt_sha.into(),
            artifact_kind: "checkpoint_sim_only".into(),
            artifact_sha256: String::new(),
            provenance: EnvironmentMode::Sim,
            sim_to_real_signed_off: false,
        },
    });
    assert!(cl.state().last_error.is_none());

    // 8. E-STOP latches and blocks motion/recording until RearmAndReset.
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(5), "E-STOP latched", |s| {
        s.arp_state == ArpState::Estopped && s.last_stop_id.is_some()
    });
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(held));
    wait_for(&mut svc, Duration::from_secs(3), "E-STOP blocks motion", |s| {
        s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(5), "Rearmed TeleopEnabled", |s| {
        s.arp_state == ArpState::TeleopEnabled && !s.vr_pose.calibrated
    });

    svc.shutdown();
}

fn fb_patch_u32(buf: &mut [u8], pos: usize, val: u32) {
    buf[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
}

fn fb_align(buf: &mut Vec<u8>, align: usize) {
    while buf.len() % align != 0 {
        buf.push(0);
    }
}

fn fb_header(buf: &mut Vec<u8>, ts_ns: i64) -> usize {
    // Minimal Header table: vslot 8 = ts_ns (i64)
    fb_align(buf, 4);
    let vtable = buf.len();
    buf.extend_from_slice(&10u16.to_le_bytes()); // vtable len
    buf.extend_from_slice(&12u16.to_le_bytes()); // table len
    buf.extend_from_slice(&0u16.to_le_bytes()); // slot 4
    buf.extend_from_slice(&0u16.to_le_bytes()); // slot 6
    buf.extend_from_slice(&4u16.to_le_bytes()); // slot 8 -> offset 4
    fb_align(buf, 4);
    let tbl = buf.len();
    let soff = (tbl - vtable) as i32;
    buf.extend_from_slice(&soff.to_le_bytes());
    buf.extend_from_slice(&ts_ns.to_le_bytes());
    tbl
}

fn fb_f32_tensor(buf: &mut Vec<u8>, values: &[f32]) -> usize {
    fb_align(buf, 4);
    let vtable = buf.len();
    buf.extend_from_slice(&12u16.to_le_bytes()); // vtable len
    buf.extend_from_slice(&20u16.to_le_bytes()); // table len
    buf.extend_from_slice(&4u16.to_le_bytes()); // slot 4: data vector offset
    buf.extend_from_slice(&8u16.to_le_bytes()); // slot 6: shape vector offset
    buf.extend_from_slice(&12u16.to_le_bytes()); // slot 8: DLDataType (code=2,bits=32,lanes=1)
    buf.extend_from_slice(&16u16.to_le_bytes()); // slot 10: DLDevice (type=1 CPU)
    fb_align(buf, 4);
    let tbl = buf.len();
    let soff = (tbl - vtable) as i32;
    buf.extend_from_slice(&soff.to_le_bytes());
    let data_ref_pos = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let shape_ref_pos = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&[2u8, 32u8]); // float32
    buf.extend_from_slice(&1u16.to_le_bytes()); // lanes=1
    buf.extend_from_slice(&1i32.to_le_bytes()); // kDLCPU=1

    fb_align(buf, 4);
    let data_vec = buf.len();
    buf.extend_from_slice(&((values.len() * 4) as u32).to_le_bytes());
    for v in values {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    fb_align(buf, 4);
    let shape_vec = buf.len();
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&(values.len() as i64).to_le_bytes());

    fb_patch_u32(buf, data_ref_pos, (data_vec - data_ref_pos) as u32);
    fb_patch_u32(buf, shape_ref_pos, (shape_vec - shape_ref_pos) as u32);
    tbl
}

fn fb_joint_state_meta(pos: &[f32], vel: &[f32]) -> Vec<u8> {
    let mut buf = vec![0u8; 4]; // root offset placeholder
    let vtable = buf.len();
    buf.extend_from_slice(&12u16.to_le_bytes()); // vtable len
    buf.extend_from_slice(&16u16.to_le_bytes()); // table len
    buf.extend_from_slice(&4u16.to_le_bytes()); // slot 4: header
    buf.extend_from_slice(&0u16.to_le_bytes()); // slot 6: names (optional)
    buf.extend_from_slice(&8u16.to_le_bytes()); // slot 8: position
    buf.extend_from_slice(&12u16.to_le_bytes()); // slot 10: velocity
    fb_align(&mut buf, 4);
    let root = buf.len();
    let soff = (root - vtable) as i32;
    buf.extend_from_slice(&soff.to_le_bytes());
    let h_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let p_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let v_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());

    let hdr = fb_header(&mut buf, 1_000);
    let p_tbl = fb_f32_tensor(&mut buf, pos);
    let v_tbl = fb_f32_tensor(&mut buf, vel);

    fb_patch_u32(&mut buf, h_ref, (hdr - h_ref) as u32);
    fb_patch_u32(&mut buf, p_ref, (p_tbl - p_ref) as u32);
    fb_patch_u32(&mut buf, v_ref, (v_tbl - v_ref) as u32);
    fb_patch_u32(&mut buf, 0, root as u32);
    buf
}

fn fb_image_meta(width: i32, height: i32, encoding_id: u8) -> Vec<u8> {
    let mut buf = vec![0u8; 4]; // root offset placeholder
    let vtable = buf.len();
    buf.extend_from_slice(&12u16.to_le_bytes()); // vtable len
    buf.extend_from_slice(&20u16.to_le_bytes()); // table len
    buf.extend_from_slice(&4u16.to_le_bytes()); // slot 4: header
    buf.extend_from_slice(&8u16.to_le_bytes()); // slot 6: height
    buf.extend_from_slice(&12u16.to_le_bytes()); // slot 8: width
    buf.extend_from_slice(&16u16.to_le_bytes()); // slot 10: encoding
    fb_align(&mut buf, 4);
    let root = buf.len();
    let soff = (root - vtable) as i32;
    buf.extend_from_slice(&soff.to_le_bytes());
    let h_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&height.to_le_bytes());
    buf.extend_from_slice(&width.to_le_bytes());
    buf.extend_from_slice(&[encoding_id, 0, 0, 0]);

    let hdr = fb_header(&mut buf, 2_000);
    fb_patch_u32(&mut buf, h_ref, (hdr - h_ref) as u32);
    fb_patch_u32(&mut buf, 0, root as u32);
    buf
}

#[test]
fn dsim_simcontrol_v1_preview_and_step_roundtrip() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);
    let stop_d = Arc::clone(&stop);
    let tick = Arc::new(Mutex::new(0u64));
    let tick_c = Arc::clone(&tick);
    let ack = Arc::new(Mutex::new(0u64));
    let ack_c = Arc::clone(&ack);

    ctrl_listener.set_nonblocking(true).unwrap();
    let ctrl_thread = thread::spawn(move || {
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            let body = if first.starts_with("GET /capabilities") {
                json!({
                    "protocol_version": 1,
                    "backend_id": "mock-dsim",
                    "robot_id": "g1-dsim",
                    "joint_names": ["j1", "j2", "j3", "j4", "j5", "j6"],
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {
                        "reset": true,
                        "pause_step": true,
                        "record_episode": false,
                        "export_lerobot_v3": false,
                        "remote_host": true,
                        "estop": true
                    },
                    "data_port": data_port
                })
            } else if first.starts_with("POST ") {
                let mut t = tick_c.lock().unwrap();
                *t += 1;
                let mut a = ack_c.lock().unwrap();
                *a += 1;
                json!({
                    "ok": true,
                    "code": "OK",
                    "snapshot": {
                        "version": 1,
                        "phase": "paused",
                        "message": "ok",
                        "ack": *a,
                        "control_epoch": 1,
                        "reset_id": 0,
                        "sim_tick": *t,
                        "paused": true,
                        "estop_latched": false,
                        "recorded_frames": 0,
                        "saved_episodes": 0,
                        "task_success": null
                    }
                })
            } else {
                let t = *tick_c.lock().unwrap();
                let a = *ack_c.lock().unwrap();
                json!({
                    "version": 1,
                    "phase": "ready",
                    "message": "ready",
                    "ack": a,
                    "control_epoch": 1,
                    "reset_id": 0,
                    "sim_tick": t,
                    "paused": false,
                    "estop_latched": false,
                    "recorded_frames": 0,
                    "saved_episodes": 0,
                    "task_success": null
                })
            };
            let s = body.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                s.len(),
                s
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    data_listener.set_nonblocking(true).unwrap();
    let data_thread = thread::spawn(move || {
        while !stop_d.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = data_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let js_frame = DsimFrame::new(
                TAG_JOINT_STATE,
                fb_joint_state_meta(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6], &[0.0; 6]),
                Vec::new(),
            );
            let _ = write_frame(&mut stream, &js_frame);
            let img_frame = DsimFrame::new(
                TAG_IMAGE,
                fb_image_meta(2, 2, 1),
                vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120],
            );
            let _ = write_frame(&mut stream, &img_frame);
            let _ = stream.flush();
            while !stop_d.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(20));
            }
        }
    });

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: "g1-dsim".into(),
    });
    let snap = wait_for(&mut svc, Duration::from_secs(5), "DSIM preview + joints", |s| {
        s.dsim_connected && s.dsim_preview.is_some() && s.latest_joint_positions.len() == 6
    });
    assert_eq!(snap.dsim_preview.as_ref().unwrap().width, 2);
    assert_eq!(snap.dsim_preview.as_ref().unwrap().rgb.len(), 12);

    svc.dispatch(UnifiedOrchIntent::SendDsimControl("step".into()));
    wait_for(&mut svc, Duration::from_secs(3), "DSIM step tick", |s| {
        s.dsim_sim_tick >= 1
    });

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ctrl_thread.join();
    let _ = data_thread.join();
}

fn fetch_webvr_token(url: &str) -> String {
    let addr = url.strip_prefix("http://").expect("loopback http url");
    let mut stream = std::net::TcpStream::connect(addr).expect("connect web vr server");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let req = format!("GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let _ = stream.flush();
    let mut raw = String::new();
    let _ = stream.read_to_string(&mut raw);
    let marker = r#"<meta name="webvr-token" content=""#;
    let start = raw.find(marker).expect("webvr-token meta tag") + marker.len();
    let end = raw[start..].find('"').expect("closing quote") + start;
    raw[start..end].to_string()
}

fn http_req(url: &str, method: &str, path: &str, body: Option<&str>) -> (u16, String, Vec<u8>) {
    let token_hdr = if method == "POST" {
        format!("X-WebVR-Token: {}\r\n", fetch_webvr_token(url))
    } else {
        String::new()
    };
    let addr = url.strip_prefix("http://").expect("loopback http url");
    let mut stream = std::net::TcpStream::connect(addr).expect("connect web vr server");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let body_bytes = body.unwrap_or("").as_bytes();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{token_hdr}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).unwrap();
    }
    stream.flush().unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http header separator");
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("http status code");
    let payload = raw[split + 4..].to_vec();
    (status, head, payload)
}

fn http_json(url: &str, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let (status, _, payload) = http_req(url, method, path, body);
    let val: Value = serde_json::from_slice(&payload).unwrap_or_else(|e| {
        panic!("invalid JSON from {method} {path} (status={status}): {e}: {}", String::from_utf8_lossy(&payload))
    });
    (status, val)
}

#[test]
fn e2e_web_vr_bidirectional_studio_sync_and_controllers() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "web-vr-e2e".into(),
        steps: vec!["reach".into(), "grasp".into(), "place".into()],
        target_episodes: 2,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "Web VR ready", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled && s.web_vr_url.is_some()
    });
    let url = ready.web_vr_url.clone().unwrap();
    assert!(url.starts_with("http://127.0.0.1:"));

    // 1. HTML contains all 6 operations and PICO 4 / Quest 3 controller controls.
    let (status, head, html_bytes) = http_req(&url, "GET", "/", None);
    assert_eq!(status, 200);
    assert!(head.to_ascii_lowercase().contains("text/html"));
    let html = String::from_utf8(html_bytes).unwrap();
    for needle in [
        "开始", "回 Home", "采纳", "放弃", "下一条", "停止",
        "Grip", "Trigger", "HOLD B", "R3", "A ·", "X ·", "Y ·",
    ] {
        assert!(html.contains(needle), "missing {needle:?} in web_vr_ui.html");
    }

    // 2. GET /api/state and /api/preview.bmp (204 without DSIM, 200 BM BMP with preview).
    let (st_status, st_json) = http_json(&url, "GET", "/api/state", None);
    assert_eq!(st_status, 200);
    assert_eq!(st_json["profile_id"], "unitree_g1_23dof_dex1");
    assert_eq!(st_json["arp_state"], "TeleopEnabled");

    let (bmp_empty_status, _, _) = http_req(&url, "GET", "/api/preview.bmp", None);
    assert_eq!(bmp_empty_status, 204);
    {
        let shared = svc.shared_snapshot();
        let mut guard = shared.write().unwrap();
        guard.dsim_preview = Some(Arc::new(dorobot_studio_core::api::nexus::NexusPreview {
            sequence: 1,
            width: 2,
            height: 2,
            rgb: vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0],
        }));
    }
    let (bmp_status, bmp_head, bmp_bytes) = http_req(&url, "GET", "/api/preview.bmp", None);
    assert_eq!(bmp_status, 200);
    assert!(bmp_head.to_ascii_lowercase().contains("image/bmp"));
    assert_eq!(&bmp_bytes[..2], b"BM");
    assert_eq!(bmp_bytes.len(), 54 + 8 * 2); // 2x2 padded 24-bit rows

    // 3. Unknown action returns 400 E_INPUT_INVALID.
    let (bad_status, bad_json) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"sim_ui","action":"nonexistent"}"#),
    );
    assert_eq!(bad_status, 400);
    assert_eq!(bad_json["error_code"], "E_INPUT_INVALID");

    // 4. Calibrate via VR HUD -> Start via Right A (record_toggle) -> Grasp cube via pose.
    let (s, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_hud","action":"calibrate"}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["vr_pose"]["calibrated"], true);
    assert_eq!(j["state"]["last_action_source"], "vr_hud");

    let (s, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"record_toggle"}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["guided_state"], "Recording");
    assert_eq!(j["state"]["last_action_source"], "vr_controller");
    wait_for(&mut svc, Duration::from_secs(5), "Studio sees Recording from Right A", |s| {
        s.guided_state == GuidedState::Recording
            && s.recorder_status
                .as_ref()
                .is_some_and(|r| r.state == RecorderState::Recording)
    });

    let (s, j) = http_json(
        &url,
        "POST",
        "/api/pose",
        Some(r#"{"left_xyz":[0.42,0.08,0.89],"left_grip_held":true,"left_gripper":0.9}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["sim_workspace"]["grasped_by"], "left");

    // 5. Stop from Studio UI -> verify ReviewReady -> early Right B discard refused (409) -> HUD discard OK.
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StopEpisode));
    wait_for(&mut svc, Duration::from_secs(5), "ReviewReady after Studio stop", |s| {
        s.guided_state == GuidedState::ReviewReady
    });
    let (s, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"discard"}"#),
    );
    assert_eq!(s, 409);
    assert_eq!(j["error_code"], "E_INVALID_STATE");
    assert!(
        j["error"].as_str().unwrap_or("").contains("DISCARD REFUSED: PRESSED TOO EARLY"),
        "unexpected error: {j}"
    );

    let (s, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_hud","action":"discard"}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["guided_state"], "Idle");

    // 6. Home via Left Y resets hand pose, grip, and cube workspace.
    let (s, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"home"}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["vr_pose"]["left_grip_held"], false);
    assert_eq!(j["state"]["sim_workspace"]["grasped_by"], Value::Null);
    let lxyz = j["state"]["vr_pose"]["left_xyz"].as_array().unwrap();
    assert!((lxyz[0].as_f64().unwrap() - 0.30).abs() < 1e-3);
    assert!((lxyz[1].as_f64().unwrap() - 0.20).abs() < 1e-3);

    // 7. Start from Studio UI -> pick & place cube onto target (task_success=true) -> Stop via Right A -> Next via VR HUD.
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StartEpisode));
    wait_for(&mut svc, Duration::from_secs(5), "ep 0 Recording", |s| {
        s.guided_state == GuidedState::Recording
            && s.recorder_status
                .as_ref()
                .is_some_and(|r| r.state == RecorderState::Recording)
    });

    let (s, j) = http_json(
        &url,
        "POST",
        "/api/pose",
        Some(r#"{"left_xyz":[0.42,0.08,0.88],"left_grip_held":true,"left_gripper":0.95}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["sim_workspace"]["grasped_by"], "left");

    let (s, j) = http_json(
        &url,
        "POST",
        "/api/pose",
        Some(r#"{"left_xyz":[0.42,-0.14,0.90],"left_grip_held":true,"left_gripper":0.95}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["sim_workspace"]["grasped_by"], "left");

    let (s, j) = http_json(
        &url,
        "POST",
        "/api/pose",
        Some(r#"{"left_xyz":[0.42,-0.14,0.90],"left_grip_held":true,"left_gripper":0.1}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["sim_workspace"]["grasped_by"], Value::Null);
    assert_eq!(j["state"]["sim_workspace"]["task_success"], true);

    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"record_toggle"}"#),
    );
    assert_eq!(s, 200);
    wait_for(&mut svc, Duration::from_secs(5), "ep 0 ReviewReady", |s| {
        s.guided_state == GuidedState::ReviewReady
    });

    // NextEpisode saves ep 0, homes robot, and auto-starts ep 1.
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_hud","action":"next"}"#),
    );
    assert_eq!(s, 200);
    wait_for(&mut svc, Duration::from_secs(8), "ep 0 saved and ep 1 auto-started", |s| {
        s.completed_episodes == 1
            && !s.pending_next_episode
            && s.guided_state == GuidedState::Recording
            && s.recorder_status
                .as_ref()
                .is_some_and(|r| r.state == RecorderState::Recording)
    });

    // Record at least one real frame in ep 1 before stopping (no dummy frames fabricated).
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/pose",
        Some(r#"{"left_xyz":[0.35,0.18,0.95],"left_grip_held":true,"left_gripper":0.2}"#),
    );
    assert_eq!(s, 200);
    wait_for(&mut svc, Duration::from_secs(3), "ep 1 frame recorded", |s| {
        s.recorder_status.as_ref().is_some_and(|r| r.frame_count >= 1)
    });

    // Stop and accept ep 1 via Right A x2.
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"record_toggle"}"#),
    );
    assert_eq!(s, 200);
    wait_for(&mut svc, Duration::from_secs(5), "ep 1 ReviewReady", |s| {
        s.guided_state == GuidedState::ReviewReady
    });
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"record_toggle"}"#),
    );
    assert_eq!(s, 200);
    let done = wait_for(&mut svc, Duration::from_secs(8), "2 episodes saved", |s| {
        s.completed_episodes == 2 && s.last_saved_dataset_root.is_some()
    });
    let ds = LeRobotDataset::open(done.last_saved_dataset_root.as_ref().unwrap()).unwrap();
    assert_eq!(ds.info.total_episodes, 2);

    // 8. Left X E-STOP returns 423 E_ESTOP_LATCHED across Web VR & Studio until rearm.
    let (s, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"estop"}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["arp_state"], "Estopped");

    let (s, j) = http_json(
        &url,
        "POST",
        "/api/pose",
        Some(r#"{"left_xyz":[0.45,0.10,1.00],"left_grip_held":true}"#),
    );
    assert_eq!(s, 423);
    assert_eq!(j["error_code"], "E_ESTOP_LATCHED");

    let (s, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"sim_ui","action":"rearm"}"#),
    );
    assert_eq!(s, 200);
    assert_eq!(j["state"]["arp_state"], "TeleopEnabled");

    svc.shutdown();
}

#[test]
fn e2e_unified_skill_sequence_safety_gates_and_web_vr_api() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "seq-e2e".into(),
        steps: vec!["reach".into(), "grasp".into(), "place".into()],
        target_episodes: 1,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "loopback ready", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled && s.web_vr_url.is_some()
    });
    let url = ready.web_vr_url.clone().unwrap();

    // 1. Before XR calibration, demo sequence starts and fails closed at step 0 (`home`).
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"sim_ui","action":"run_demo_sequence"}"#),
    );
    assert_eq!(s, 200);
    let failed = wait_for(&mut svc, Duration::from_secs(5), "uncalibrated sequence fails", |s| {
        s.sequence_run.phase == SequenceRunPhase::Failed
    });
    assert_eq!(failed.sequence_run.completed_steps, 1); // home requires calibration
    assert_eq!(failed.sequence_run.receipts[0].observed_success, Some(false));

    // 2. Calibrate XR, then run 4-step demo + logical navigation_stub via POST /api/sequence.
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_hud","action":"calibrate"}"#),
    );
    assert_eq!(s, 200);
    let seq_body = json!({
        "source": "sim_ui",
        "name": "pick-place-with-stub",
        "timeout_sim_s": 30.0,
        "steps": [
            {"skill_id": "sim.home", "label": "Home", "action_kind": "home", "simulation_stub": false, "arguments": {}},
            {"skill_id": "nav.stub", "label": "Nav Stub", "action_kind": "navigation_stub", "simulation_stub": true, "arguments": {}},
            {"skill_id": "sim.reach_cube", "label": "Reach", "action_kind": "reach_cube", "simulation_stub": false, "arguments": {}},
            {"skill_id": "sim.grasp_cube", "label": "Grasp", "action_kind": "grasp_cube", "simulation_stub": false, "arguments": {}},
            {"skill_id": "sim.place_target", "label": "Place", "action_kind": "place_target", "simulation_stub": false, "arguments": {}}
        ]
    })
    .to_string();
    let (s, _) = http_json(&url, "POST", "/api/sequence", Some(&seq_body));
    assert_eq!(s, 200);
    let done = wait_for(&mut svc, Duration::from_secs(6), "sequence completed", |s| {
        s.sequence_run.phase == SequenceRunPhase::Completed
    });
    assert!(done.sim_workspace.task_success);
    assert_eq!(done.sequence_run.receipts.len(), 5);
    assert!(done.sequence_run.receipts[1].simulation_stub);
    assert_eq!(done.sequence_run.receipts[1].observed_success, None);
    for idx in [0, 2, 3, 4] {
        assert_eq!(done.sequence_run.receipts[idx].observed_success, Some(true));
    }

    // 3. Cancel active sequence cleanly.
    let cancel_body = json!({
        "source": "sim_ui",
        "name": "cancel-me",
        "steps": [
            {"skill_id": "s1", "label": "S1", "action_kind": "navigation_stub", "simulation_stub": true, "arguments": {}},
            {"skill_id": "s2", "label": "S2", "action_kind": "navigation_stub", "simulation_stub": true, "arguments": {}},
            {"skill_id": "s3", "label": "S3", "action_kind": "navigation_stub", "simulation_stub": true, "arguments": {}},
            {"skill_id": "s4", "label": "S4", "action_kind": "navigation_stub", "simulation_stub": true, "arguments": {}},
            {"skill_id": "s5", "label": "S5", "action_kind": "navigation_stub", "simulation_stub": true, "arguments": {}}
        ]
    })
    .to_string();
    let (s, _) = http_json(&url, "POST", "/api/sequence", Some(&cancel_body));
    assert_eq!(s, 200);
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"sim_ui","action":"cancel_sequence"}"#),
    );
    assert_eq!(s, 200);
    wait_for(&mut svc, Duration::from_secs(3), "sequence cancelled", |s| {
        s.sequence_run.phase == SequenceRunPhase::Cancelled
    });

    // 4. E-STOP halts in-flight sequence and blocks new sequences with 423 E_ESTOP_LATCHED.
    let (s, _) = http_json(&url, "POST", "/api/sequence", Some(&cancel_body));
    assert_eq!(s, 200);
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"estop"}"#),
    );
    assert_eq!(s, 200);
    wait_for(&mut svc, Duration::from_secs(3), "estop cancelled seq", |s| {
        s.arp_state == ArpState::Estopped && s.sequence_run.phase == SequenceRunPhase::Cancelled
    });
    let (s, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"sim_ui","action":"run_demo_sequence"}"#),
    );
    assert_eq!(s, 423);
    assert_eq!(j["error_code"], "E_ESTOP_LATCHED");

    // 5. Rearm, verify profile switching is blocked while connected, then disconnect -> switch to handless A3 -> 400 E_CAPABILITY_UNSUPPORTED.
    let (s, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"sim_ui","action":"rearm"}"#),
    );
    assert_eq!(s, 200);
    svc.dispatch(UnifiedOrchIntent::SelectProfile {
        profile_id: "agibot_a3_vlm_nav".into(),
        device_id: "a3-sim-01".into(),
    });
    wait_for(&mut svc, Duration::from_secs(3), "profile switch blocked while active", |s| {
        s.last_error_code.as_deref() == Some("E_INVALID_STATE")
    });
    svc.dispatch(UnifiedOrchIntent::Disconnect);
    wait_for(&mut svc, Duration::from_secs(3), "disconnected", |s| {
        !s.sim_loopback_active && s.arp_state == ArpState::Disconnected
    });
    svc.dispatch(UnifiedOrchIntent::SelectProfile {
        profile_id: "agibot_a3_vlm_nav".into(),
        device_id: "a3-sim-01".into(),
    });
    wait_for(&mut svc, Duration::from_secs(3), "A3 profile selected", |s| {
        s.profile_id == "agibot_a3_vlm_nav"
    });
    svc.dispatch(UnifiedOrchIntent::RunSkillSequence {
        name: "a3-blocked".into(),
        steps: default_demo_sequence(),
        timeout_sim_s: 10.0,
    });
    wait_for(&mut svc, Duration::from_secs(3), "A3 blocked", |s| {
        s.last_error_code.as_deref() == Some("E_CAPABILITY_UNSUPPORTED")
    });

    svc.shutdown();
}

#[test]
fn hybrid_loopback_plus_dsim_forwards_joint_commands_and_serves_preview_bmp() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);
    let stop_d = Arc::clone(&stop);
    let got_joint_cmd = Arc::new(Mutex::new(None::<usize>));
    let got_joint_cmd_d = Arc::clone(&got_joint_cmd);
    let got_vr_pose = Arc::new(Mutex::new(None::<Value>));
    let got_vr_pose_d = Arc::clone(&got_vr_pose);
    let ack = Arc::new(Mutex::new(0u64));
    let ack_c = Arc::clone(&ack);

    ctrl_listener.set_nonblocking(true).unwrap();
    let ctrl_thread = thread::spawn(move || {
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            let body = if first.starts_with("GET /capabilities") {
                json!({
                    "protocol_version": 1,
                    "backend_id": "mock-hybrid-dsim",
                    "robot_id": "unitree_g1_23dof_dex1",
                    "joint_names": ["j1", "j2", "j3", "j4", "j5", "j6"],
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {
                        "reset": true,
                        "pause_step": true,
                        "record_episode": false,
                        "export_lerobot_v3": false,
                        "remote_host": true,
                        "estop": true
                    },
                    "data_port": data_port
                })
            } else if first.starts_with("POST ") {
                let mut a = ack_c.lock().unwrap();
                *a += 1;
                json!({
                    "ok": true,
                    "code": "OK",
                    "snapshot": {
                        "version": 1,
                        "phase": "ready",
                        "message": "ok",
                        "ack": *a,
                        "control_epoch": 1,
                        "reset_id": 0,
                        "sim_tick": 2,
                        "paused": false,
                        "estop_latched": false,
                        "recorded_frames": 0,
                        "saved_episodes": 0,
                        "task_success": true
                    }
                })
            } else {
                let a = *ack_c.lock().unwrap();
                json!({
                    "version": 1,
                    "phase": "ready",
                    "message": "ready",
                    "ack": a,
                    "control_epoch": 1,
                    "reset_id": 0,
                    "sim_tick": 2,
                    "paused": false,
                    "estop_latched": false,
                    "recorded_frames": 0,
                    "saved_episodes": 0,
                    "task_success": true
                })
            };
            let s = body.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                s.len(),
                s
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    data_listener.set_nonblocking(true).unwrap();
    let data_thread = thread::spawn(move || {
        while !stop_d.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = data_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let img_frame = DsimFrame::new(
                TAG_IMAGE,
                fb_image_meta(4, 3, 1),
                vec![64u8; 4 * 3 * 3],
            );
            let _ = write_frame(&mut stream, &img_frame);
            let _ = stream.flush();
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            while !stop_d.load(Ordering::Acquire) {
                match read_frame(&mut stream) {
                    Ok(frame) if frame.tag == TAG_JOINT_COMMAND => {
                        let cmd = decode_wire_joint_command(&frame.meta)
                            .expect("TAG_JOINT_COMMAND must be canonical FlatBuffers IJCM");
                        *got_joint_cmd_d.lock().unwrap() = Some(cmd.names.len());
                    }
                    Ok(frame) if frame.tag == TAG_VR_POSE => {
                        if let Ok(val) = serde_json::from_slice::<Value>(&frame.meta) {
                            *got_vr_pose_d.lock().unwrap() = Some(val);
                        }
                    }
                    Ok(_) => {}
                    Err(dorobot_sim_protocol::DsimError::Io(e))
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }
            }
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "hybrid-dsim".into(),
        steps: vec!["reach".into(), "grasp".into()],
        target_episodes: 1,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "loopback ready", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled && s.web_vr_url.is_some()
    });
    let url = ready.web_vr_url.clone().unwrap();

    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: ready.device_id.clone(),
    });
    let hybrid = wait_for(&mut svc, Duration::from_secs(5), "hybrid dsim connected", |s| {
        s.dsim_connected && s.dsim_preview.is_some() && s.sim_workspace.task_success
    });
    // Hybrid mode must preserve ArpZenohSim so Web VR + sequence + recorder stay live.
    assert_eq!(hybrid.engine, ExecutionEngineKind::ArpZenohSim);

    // /api/preview.bmp serves a real BMP matching 4x3 RGB8.
    let (status, _, bmp) = http_req(&url, "GET", "/api/preview.bmp", None);
    assert_eq!(status, 200);
    assert_eq!(&bmp[0..2], b"BM");
    assert!(bmp.len() >= 54 + 4 * 3 * 3);

    // Calibrate + send VR pose; verify studio DSIM backend receives TAG_VR_POSE only (no conflicting IJCM).
    let (status, _) = http_json(&url, "POST", "/api/action", Some(r#"{"source":"vr_hud","action":"calibrate"}"#));
    assert_eq!(status, 200);
    let pose_body = json!({
        "head_yaw_deg": 0.0,
        "head_pitch_deg": 0.0,
        "left_xyz": [0.42, 0.08, 0.90],
        "left_gripper": 0.9,
        "left_grip_held": true,
        "right_xyz": [0.30, -0.20, 1.00],
        "right_gripper": 0.0,
        "right_grip_held": false
    })
    .to_string();
    let (status, _) = http_json(&url, "POST", "/api/pose", Some(&pose_body));
    assert_eq!(status, 200);

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if got_vr_pose.lock().unwrap().is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "DSIM server did not receive TAG_VR_POSE");
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(120));
    assert!(
        got_joint_cmd.lock().unwrap().is_none(),
        "Studio DSIM VR teleop must suppress conflicting open-loop TAG_JOINT_COMMAND"
    );
    let received_vr = got_vr_pose.lock().unwrap().clone().unwrap();
    assert_eq!(received_vr["vr_pose"]["left_grip_held"], true);

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ctrl_thread.join();
    let _ = data_thread.join();
}

fn fb_write_string(buf: &mut Vec<u8>, text: &str) -> usize {
    fb_align(buf, 4);
    let pos = buf.len();
    let raw = text.as_bytes();
    buf.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    buf.extend_from_slice(raw);
    buf.push(0);
    pos
}

fn fb_image_meta_with_frame(width: i32, height: i32, encoding_id: u8, frame_id: &str) -> Vec<u8> {
    let mut buf = vec![0u8; 4];
    let vtable = buf.len();
    buf.extend_from_slice(&12u16.to_le_bytes());
    buf.extend_from_slice(&20u16.to_le_bytes());
    buf.extend_from_slice(&4u16.to_le_bytes()); // header
    buf.extend_from_slice(&8u16.to_le_bytes()); // height
    buf.extend_from_slice(&12u16.to_le_bytes()); // width
    buf.extend_from_slice(&16u16.to_le_bytes()); // encoding
    fb_align(&mut buf, 4);
    let root = buf.len();
    buf.extend_from_slice(&((root - vtable) as i32).to_le_bytes());
    let h_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&height.to_le_bytes());
    buf.extend_from_slice(&width.to_le_bytes());
    buf.extend_from_slice(&[encoding_id, 0, 0, 0]);

    fb_align(&mut buf, 4);
    let h_vt = buf.len();
    buf.extend_from_slice(&10u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // slot 4 unused
    buf.extend_from_slice(&4u16.to_le_bytes()); // slot 6: frame_id
    buf.extend_from_slice(&8u16.to_le_bytes()); // slot 8: ts_ns
    fb_align(&mut buf, 4);
    let h_tbl = buf.len();
    buf.extend_from_slice(&((h_tbl - h_vt) as i32).to_le_bytes());
    let frame_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&2_000i64.to_le_bytes());
    let frame_pos = fb_write_string(&mut buf, frame_id);
    fb_patch_u32(&mut buf, frame_ref, (frame_pos - frame_ref) as u32);
    fb_patch_u32(&mut buf, h_ref, (h_tbl - h_ref) as u32);
    fb_patch_u32(&mut buf, 0, root as u32);
    buf
}

#[test]
fn dsim_multi_camera_routing_serves_all_four_camera_bmps() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));

    let stop_c = Arc::clone(&stop);
    let ctrl_thread = thread::spawn(move || {
        ctrl_listener.set_nonblocking(true).unwrap();
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut req = [0u8; 4096];
            let Ok(n) = stream.read(&mut req) else { continue };
            let text = String::from_utf8_lossy(&req[..n]);
            let first = text.lines().next().unwrap_or("");
            let body = if first.contains("/capabilities") {
                json!({
                    "protocol_version": 1,
                    "backend_id": "mock-4cam",
                    "robot_id": "unitree_g1_23dof_dex1",
                    "joint_names": ["j0"],
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": true, "estop": true},
                    "data_port": data_port
                })
                .to_string()
            } else {
                json!({
                    "version": 1, "phase": "ready", "message": "ok", "ack": 0,
                    "control_epoch": 1, "reset_id": 0, "sim_tick": 1,
                    "paused": false, "estop_latched": false, "recorded_frames": 0,
                    "saved_episodes": 0, "task_success": false
                })
                .to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let stop_d = Arc::clone(&stop);
    let data_thread = thread::spawn(move || {
        data_listener.set_nonblocking(true).unwrap();
        while !stop_d.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = data_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            for (cam, val) in [
                ("head", 10u8),
                ("left_wrist", 60u8),
                ("right_wrist", 120u8),
                ("overview", 200u8),
            ] {
                let frame = DsimFrame::new(
                    TAG_IMAGE,
                    fb_image_meta_with_frame(4, 3, 1, cam),
                    vec![val; 4 * 3 * 3],
                );
                let _ = write_frame(&mut stream, &frame);
            }
            let _ = stream.flush();
            while !stop_d.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(20));
            }
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "multi-cam".into(),
        steps: vec!["grasp".into()],
        target_episodes: 1,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "loopback ready", |s| {
        s.sim_loopback_active && s.web_vr_url.is_some()
    });
    let url = ready.web_vr_url.clone().unwrap();

    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: ready.device_id.clone(),
    });
    let snap = wait_for(&mut svc, Duration::from_secs(5), "4 cameras ready", |s| {
        s.dsim_connected && s.dsim_cameras.len() == 4
    });
    assert_eq!(snap.dsim_backend_id, "mock-4cam");

    for (cam, expected_b) in [
        ("head", 10u8),
        ("left_wrist", 60u8),
        ("right_wrist", 120u8),
        ("overview", 200u8),
    ] {
        let (st, _, bmp) = http_req(&url, "GET", &format!("/api/camera/{cam}.bmp"), None);
        assert_eq!(st, 200, "camera {cam} should return 200");
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(bmp[54], expected_b, "camera {cam} pixel mismatch");
    }
    let (bad_st, _, _) = http_req(&url, "GET", "/api/camera/..bad.bmp", None);
    assert_eq!(bad_st, 400);

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ctrl_thread.join();
    let _ = data_thread.join();
}

#[test]
fn next_step_guidance_and_pico4_cheat_sheet_cover_all_lifecycle_states() {
    let mut s = UnifiedOrchSnapshot::default();
    assert_eq!(s.next_step_guidance(false).phase_badge, "DISCONNECTED");
    assert_eq!(s.next_step_guidance(true).phase_badge, "DISCONNECTED");

    s.sim_loopback_active = true;
    s.arp_state = ArpState::TeleopEnabled;
    s.vr_pose.calibrated = false;
    assert_eq!(s.next_step_guidance(false).phase_badge, "WAIT_CAL");
    assert_eq!(s.next_step_guidance(true).severity, "warn");

    s.vr_pose.tracking_state = TrackingState::Lost;
    assert_eq!(s.next_step_guidance(false).phase_badge, "XR_LOST");
    assert_eq!(s.next_step_guidance(true).severity, "alarm");

    s.vr_pose.tracking_state = TrackingState::Ok;
    s.vr_pose.calibrated = true;
    assert_eq!(s.next_step_guidance(false).phase_badge, "READY");

    s.guided_state = GuidedState::Recording;
    assert_eq!(s.next_step_guidance(true).phase_badge, "RECORDING");

    s.guided_state = GuidedState::ReviewReady;
    s.review_settle_remaining_ms = 1200;
    assert_eq!(s.next_step_guidance(false).phase_badge, "REVIEW_SETTLE");
    s.review_settle_remaining_ms = 0;
    assert_eq!(s.next_step_guidance(true).phase_badge, "REVIEW_READY");

    s.guided_state = GuidedState::Uploaded;
    s.completed_episodes = 2;
    assert_eq!(s.next_step_guidance(false).phase_badge, "UPLOADED");

    s.arp_state = ArpState::Estopped;
    assert_eq!(s.next_step_guidance(false).phase_badge, "ESTOPPED");
    assert_eq!(s.next_step_guidance(true).severity, "alarm");

    assert!(pico4_controller_cheat_sheet(false).contains("Grip"));
    assert!(pico4_controller_cheat_sheet(true).contains("Right B"));
}

#[test]
fn webxr_status_endpoint_validates_url_and_updates_snapshot() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::SetWebVrPort(0));
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "webxr-status".into(),
        steps: vec!["grasp".into()],
        target_episodes: 1,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "Web VR ready", |s| {
        s.sim_loopback_active && s.web_vr_url.is_some()
    });
    let url = ready.web_vr_url.clone().unwrap();

    for bad in [
        r#"{"url":"javascript:alert(1)","headset_connected":true}"#,
        r#"{"url":"http://evil.example/","headset_connected":false}"#,
        r#"{"url":"https://192.168.46.221:8012/\nbad","headset_connected":false}"#,
    ] {
        let (st, j) = http_json(&url, "POST", "/api/webxr_status", Some(bad));
        assert_eq!(st, 400, "expected 400 for {bad}, got {st} {j}");
        assert_eq!(j["error_code"], "E_INPUT_INVALID");
        assert_eq!(j["recoverable"], false);
    }

    let ok_url = "https://192.168.46.221:8012/?ws=wss://192.168.46.221:8012";
    let body = json!({
        "url": ok_url,
        "headset_connected": true,
        "client_label": "PICO 4 Ultra"
    })
    .to_string();
    let (st, j) = http_json(&url, "POST", "/api/webxr_status", Some(&body));
    assert_eq!(st, 200, "expected 200, got {st} {j}");
    assert_eq!(j["state"]["pico4_webxr_url"], ok_url);
    assert_eq!(j["state"]["xr_headset_connected"], true);
    assert_eq!(j["state"]["xr_headset_client"], "PICO 4 Ultra");
    assert_eq!(j["state"]["vr_source"], "live_televuer");

    svc.shutdown();
}

#[test]
fn gate_d_batch1_safety_invariants_and_web_vr_csrf() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    // 1. release_stop_enabled defaults to false until confirmed by robot_state.
    let def_snap = UnifiedOrchSnapshot::default();
    assert!(!def_snap.release_stop_enabled);

    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::SetWebVrPort(0));
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "safety-batch1".into(),
        steps: vec!["reach".into()],
        target_episodes: 1,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "loopback ready", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled && s.web_vr_url.is_some()
    });
    let url = ready.web_vr_url.clone().unwrap();

    // 2. Web VR CSRF / Host / Origin / Content-Type enforcement.
    let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
    let raw_post = |headers: &str, body: &str| -> (u16, String) {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let req = format!(
            "POST /api/action HTTP/1.1\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        let code = out
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (code, out)
    };
    let (st_origin, body_origin) = raw_post(
        &format!("Host: 127.0.0.1:{port}\r\nOrigin: http://evil.example\r\nContent-Type: application/json\r\n"),
        r#"{"action":"home"}"#,
    );
    assert_eq!(st_origin, 403, "cross-origin POST must return 403: {body_origin}");
    let (st_tok, body_tok) = raw_post(
        &format!("Host: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n"),
        r#"{"action":"home"}"#,
    );
    assert_eq!(st_tok, 403, "missing X-WebVR-Token with Origin must return 403: {body_tok}");
    let (st_no_tok_no_origin, body_no_tok_no_origin) = raw_post(
        &format!("Host: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n"),
        r#"{"action":"home"}"#,
    );
    assert_eq!(
        st_no_tok_no_origin, 403,
        "POST without Origin and without X-WebVR-Token must return 403: {body_no_tok_no_origin}"
    );
    let tok = fetch_webvr_token(&url);
    let (st_ct, body_ct) = raw_post(
        &format!("Host: 127.0.0.1:{port}\r\nX-WebVR-Token: {tok}\r\nContent-Type: text/plain\r\n"),
        r#"{"action":"home"}"#,
    );
    assert_eq!(st_ct, 415, "non-JSON Content-Type must return 415: {body_ct}");

    // 3. HomeRobot blocked during Recording; early Right B discard rejected.
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    wait_for(&mut svc, Duration::from_secs(3), "calibrated", |s| s.vr_pose.calibrated);
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StartEpisode));
    wait_for(&mut svc, Duration::from_secs(5), "recording", |s| {
        s.guided_state == GuidedState::Recording
    });
    svc.dispatch(UnifiedOrchIntent::HomeRobot);
    wait_for(&mut svc, Duration::from_secs(3), "home blocked during recording", |s| {
        s.last_error.as_deref().is_some_and(|e| e.to_ascii_lowercase().contains("record"))
    });
    // Record 1 real frame before stopping (0-frame episodes are refused, no dummy frames).
    let mut held = SimVrPose::default();
    held.left_grip_held = true;
    held.left_xyz = [0.36, 0.18, 0.96];
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(held));
    wait_for(&mut svc, Duration::from_secs(3), "frame recorded", |s| {
        s.recorder_status.as_ref().is_some_and(|r| r.frame_count >= 1)
    });
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StopEpisode));
    wait_for(&mut svc, Duration::from_secs(5), "review ready", |s| {
        s.recorder_status.as_ref().is_some_and(|r| r.state == RecorderState::ReviewReady)
    });
    svc.dispatch(UnifiedOrchIntent::ControllerDiscard { pressed_early: true });
    wait_for(&mut svc, Duration::from_secs(3), "early discard rejected", |s| {
        s.last_error.as_deref().is_some_and(|e| e.to_ascii_lowercase().contains("early") || e.to_ascii_lowercase().contains("settle"))
    });

    // 4. RearmAndReset keeps TrackingState::Lost and clears calibrated.
    svc.dispatch(UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Lost));
    wait_for(&mut svc, Duration::from_secs(3), "tracking lost", |s| {
        s.vr_pose.tracking_state == TrackingState::Lost && !s.vr_pose.calibrated
    });
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(3), "estopped", |s| {
        s.arp_state == ArpState::Estopped
    });
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let rearmed = wait_for(&mut svc, Duration::from_secs(5), "rearmed", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });
    assert_eq!(rearmed.vr_pose.tracking_state, TrackingState::Lost);
    assert!(!rearmed.vr_pose.calibrated);

    svc.shutdown();
}

#[test]
fn gate_d_batch2_official_lerobot_v3_with_png_cameras_and_qa_release() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));

    let stop_c = Arc::clone(&stop);
    let ctrl_thread = thread::spawn(move || {
        ctrl_listener.set_nonblocking(true).unwrap();
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut req = [0u8; 4096];
            let Ok(n) = stream.read(&mut req) else { continue };
            let text = String::from_utf8_lossy(&req[..n]);
            let first = text.lines().next().unwrap_or("");
            let body = if first.contains("/capabilities") {
                json!({
                    "protocol_version": 1,
                    "backend_id": "mock-hybrid-dsim",
                    "robot_id": "unitree_g1_23dof_dex1",
                    "joint_names": ["j0"],
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": true, "estop": true},
                    "data_port": data_port
                })
                .to_string()
            } else {
                json!({
                    "version": 1, "phase": "ready", "message": "ok", "ack": 0,
                    "control_epoch": 1, "reset_id": 0, "sim_tick": 5,
                    "paused": false, "estop_latched": false, "recorded_frames": 0,
                    "saved_episodes": 0, "task_success": false
                })
                .to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let stop_d = Arc::clone(&stop);
    let data_thread = thread::spawn(move || {
        data_listener.set_nonblocking(true).unwrap();
        while !stop_d.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = data_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let measured = vec![0.11f32; 25];
            let vel = vec![0.0f32; 25];
            while !stop_d.load(Ordering::Acquire) {
                if write_frame(
                    &mut stream,
                    &DsimFrame::new(TAG_JOINT_STATE, fb_joint_state_meta(&measured, &vel), vec![]),
                )
                .is_err()
                {
                    break;
                }
                let mut err = false;
                for (cam, val) in [("head", 15u8), ("left_wrist", 85u8), ("right_wrist", 170u8)] {
                    let frame = DsimFrame::new(
                        TAG_IMAGE,
                        fb_image_meta_with_frame(4, 3, 1, cam),
                        vec![val; 4 * 3 * 3],
                    );
                    if write_frame(&mut stream, &frame).is_err() {
                        err = true;
                        break;
                    }
                }
                if err {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "v3-official-cam".into(),
        steps: vec!["grasp".into()],
        target_episodes: 1,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "loopback ready", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled
    });
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: ready.device_id.clone(),
    });
    wait_for(&mut svc, Duration::from_secs(5), "3 cameras fed", |s| {
        s.dsim_connected && s.dsim_cameras.len() == 3
    });

    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    wait_for(&mut svc, Duration::from_secs(3), "calibrated", |s| s.vr_pose.calibrated);
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StartEpisode));
    wait_for(&mut svc, Duration::from_secs(5), "recording", |s| {
        s.guided_state == GuidedState::Recording
            && s.recorder_status.as_ref().is_some_and(|r| r.state == RecorderState::Recording)
    });

    let mut held = SimVrPose::default();
    held.left_grip_held = true;
    for dx in [0.34f32, 0.36, 0.38] {
        held.left_xyz = [dx, 0.20, 1.00];
        // First engage Grip at neutral pose: zero-delta rising edge must not lunge.
        let mut grip_only = held.clone();
        grip_only.left_xyz = [0.30, 0.20, 1.00];
        grip_only.left_gripper = 0.0;
        svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(grip_only));
        thread::sleep(Duration::from_millis(80));
        svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(held.clone()));
        thread::sleep(Duration::from_millis(40));
    }
    wait_for(&mut svc, Duration::from_secs(5), "frames recorded", |s| {
        s.recorder_status.as_ref().is_some_and(|r| r.frame_count >= 2)
    });
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StopEpisode));
    wait_for(&mut svc, Duration::from_secs(5), "review ready", |s| {
        s.recorder_status.as_ref().is_some_and(|r| r.state == RecorderState::ReviewReady)
    });
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::KeepAndSave));
    let saved = wait_for(&mut svc, Duration::from_secs(8), "official v3 saved", |s| {
        s.completed_episodes == 1 && s.last_saved_dataset_root.is_some()
    });
    let ds_root = saved.last_saved_dataset_root.clone().unwrap();

    // Assert official v3.0 layout (NO legacy .jsonl files).
    assert!(ds_root.join("meta/info.json").is_file());
    assert!(ds_root.join("meta/tasks.parquet").is_file());
    assert!(ds_root.join("meta/episodes/chunk-000/file-000.parquet").is_file());
    assert!(ds_root.join("meta/stats.json").is_file());
    assert!(ds_root.join("data/chunk-000/file-000.parquet").is_file());
    assert!(!ds_root.join("meta/episodes.jsonl").exists());
    assert!(!ds_root.join("meta/tasks.jsonl").exists());
    let pq_file = std::fs::File::open(ds_root.join("data/chunk-000/file-000.parquet")).unwrap();
    let builder = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(pq_file)
        .unwrap();
    let kv_has_hf = builder
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .is_some_and(|kvs| kvs.iter().any(|kv| kv.key == "huggingface" && kv.value.is_some()));
    let schema_has_hf = builder.schema().metadata().contains_key("huggingface");
    let reader = builder.build().unwrap();
    assert!(
        kv_has_hf || schema_has_hf,
        "missing huggingface Image metadata; kv_has_hf={kv_has_hf} schema_meta={:?}",
        arrow_array::RecordBatchReader::schema(&reader).metadata()
    );
    let batches: Vec<_> = reader.map(|b| b.unwrap()).collect();
    for cam in ["head_rgb", "left_wrist_rgb", "right_wrist_rgb"] {
        let key = format!("observation.images.{cam}");
        let col = batches[0]
            .column_by_name(&key)
            .unwrap_or_else(|| panic!("missing Parquet image column {key}"))
            .as_any()
            .downcast_ref::<arrow_array::StructArray>()
            .unwrap();
        let bytes_col = col
            .column_by_name("bytes")
            .unwrap()
            .as_any()
            .downcast_ref::<arrow_array::BinaryArray>()
            .unwrap();
        assert!(!arrow_array::Array::is_null(bytes_col, 0));
        assert_eq!(&bytes_col.value(0)[..8], b"\x89PNG\r\n\x1a\n");
    }

    let ds = LeRobotDataset::open(&ds_root).unwrap();
    let ep = ds.load_episode(0).unwrap();
    assert!(ep.frames.len() >= 2);
    // Recorded state came from DSIM measured joint state (0.11), NOT zeros/prev cmd.
    assert!((ep.frames[0].state[0] - 0.11).abs() < 1e-4, "expected measured state 0.11, got {}", ep.frames[0].state[0]);

    let qa = crate::closed_loop::RecordingReleaseAdapter::compute_dataset_qa(&ds_root, "unitree_g1_23dof_dex1").unwrap();
    assert_eq!(qa.missing_camera_frames, 0);
    assert_eq!(qa.total_frames, ep.frames.len() as u64);

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ctrl_thread.join();
    let _ = data_thread.join();
}

#[test]
fn resolve_effective_episode_fps_aligns_dsim_cadence_and_preserves_existing_info() {
    use super::sim_loopback::{resolve_effective_episode_fps, RecordedFrame};
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let mk_frames = |step_s: f64, count: usize| -> Vec<RecordedFrame> {
        (0..count)
            .map(|i| RecordedFrame {
                timestamp_s: i as f64 * step_s,
                frame_index: i as i64,
                state: vec![0.0],
                action: vec![0.0],
                cameras: BTreeMap::new(),
            })
            .collect()
    };

    // 20 Hz DSIM sim clock with unitree_g1_23dof_dex1 default 30 Hz -> resolves to 20.0 Hz.
    let f20 = mk_frames(0.05, 40);
    assert_eq!(
        resolve_effective_episode_fps(tmp.path(), &f20, 30.0, true, None),
        20.0
    );

    // Advertised DSIM publish_hz takes precedence over noisy median dt.
    assert_eq!(
        resolve_effective_episode_fps(tmp.path(), &f20, 30.0, true, Some(24.0)),
        24.0
    );

    // Sparse <10 Hz median dt must NOT poison info.json fps; falls back to default_fps.
    let f_sparse = mk_frames(0.5, 40);
    assert_eq!(
        resolve_effective_episode_fps(tmp.path(), &f_sparse, 30.0, true, None),
        30.0
    );

    // 13 substeps * 0.0025s = 0.0325s (~30.77 Hz) within 5% of 30 Hz -> snaps cleanly to 30.0 Hz.
    let f30 = mk_frames(0.0325, 40);
    assert_eq!(
        resolve_effective_episode_fps(tmp.path(), &f30, 30.0, true, None),
        30.0
    );

    // Wall-clock loopback without sim clock keeps default profile fps.
    assert_eq!(
        resolve_effective_episode_fps(tmp.path(), &f20, 30.0, false, None),
        30.0
    );

    // Existing meta/info.json fps is preserved on subsequent episodes.
    fs::create_dir_all(tmp.path().join("meta")).unwrap();
    fs::write(
        tmp.path().join("meta/info.json"),
        serde_json::to_vec(&json!({"fps": 25.0})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        resolve_effective_episode_fps(tmp.path(), &f20, 30.0, true, Some(20.0)),
        25.0
    );
}

#[test]
fn set_dsim_orbit_reads_default_posts_orbit_and_reset_and_works_under_estop() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let posted_cameras: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

    let stop_c = Arc::clone(&stop);
    let posted_c = Arc::clone(&posted_cameras);
    let ctrl_thread = thread::spawn(move || {
        ctrl_listener.set_nonblocking(true).unwrap();
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdr = String::from_utf8_lossy(&raw[..pos]);
                            let cl = hdr
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim().eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            if raw.len() >= pos + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&raw);
            let first = text.lines().next().unwrap_or("");
            let body_slice = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
            let resp_body = if first.starts_with("GET /capabilities ") {
                json!({
                    "protocol_version": 1,
                    "backend_id": "mujoco-g1-studio",
                    "robot_id": "unitree_g1_23dof_dex1",
                    "joint_names": ["j0"],
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": true, "estop": true},
                    "data_port": data_port
                })
                .to_string()
            } else if first.starts_with("GET /camera ") {
                json!({
                    "ok": true,
                    "camera": "studio_workstation",
                    "mode": "preset",
                    "default_orbit": {
                        "azimuth": 41.0,
                        "elevation": -29.0,
                        "distance": 1.92,
                        "lookat": [-3.2, 2.54, 0.92]
                    }
                })
                .to_string()
            } else if first.starts_with("POST /camera ") {
                if let Ok(val) = serde_json::from_str::<Value>(body_slice) {
                    posted_c.lock().unwrap().push(val);
                }
                json!({"ok": true, "mode": "free"}).to_string()
            } else if first.starts_with("POST /control ") {
                json!({
                    "ok": true, "code": "ok",
                    "snapshot": {
                        "version": 1, "phase": "estopped", "message": "ok", "ack": 1,
                        "control_epoch": 2, "reset_id": 0, "sim_tick": 5,
                        "paused": false, "estop_latched": true, "recorded_frames": 0,
                        "saved_episodes": 0, "task_success": false
                    }
                })
                .to_string()
            } else {
                json!({
                    "version": 1, "phase": "ready", "message": "ok", "ack": 0,
                    "control_epoch": 1, "reset_id": 0, "sim_tick": 5,
                    "paused": false, "estop_latched": false, "recorded_frames": 0,
                    "saved_episodes": 0, "task_success": false
                })
                .to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let stop_d = Arc::clone(&stop);
    let data_thread = thread::spawn(move || {
        data_listener.set_nonblocking(true).unwrap();
        while !stop_d.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = data_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            while !stop_d.load(Ordering::Acquire) {
                let frame = DsimFrame::new(TAG_IMAGE, fb_image_meta_with_frame(2, 2, 1, "studio_workstation"), vec![99u8; 12]);
                if write_frame(&mut stream, &frame).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    });

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: "g1-sim-01".into(),
    });
    let conn = wait_for(&mut svc, Duration::from_secs(5), "dsim orbit connected", |s| {
        s.dsim_connected && s.dsim_default_orbit.is_some()
    });
    let def = conn.dsim_default_orbit.unwrap();
    assert!((def.azimuth - 41.0).abs() < 1e-6);
    assert!((def.distance - 1.92).abs() < 1e-6);

    // Invalid non-finite orbit rejected with InvalidConfig (400).
    svc.dispatch(UnifiedOrchIntent::SetDsimOrbit {
        azimuth: f64::NAN,
        elevation: -20.0,
        distance: 2.0,
        lookat: [0.0, 0.0, 0.85],
        reset: false,
    });
    let bad = wait_for(&mut svc, Duration::from_secs(3), "nan rejected", |s| {
        s.last_error_status == Some(400)
    });
    assert_eq!(bad.last_error_recoverable, Some(false));

    // Latch E-STOP, then verify read-only camera orbit + reset are still allowed.
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(3), "estopped", |s| {
        s.arp_state == ArpState::Estopped
    });
    svc.dispatch(UnifiedOrchIntent::SetDsimOrbit {
        azimuth: 75.0,
        elevation: -15.0,
        distance: 2.5,
        lookat: [-3.2, 2.5, 0.9],
        reset: false,
    });
    let d1 = Instant::now() + Duration::from_secs(3);
    loop {
        svc.poll();
        if posted_cameras.lock().unwrap().len() == 1 {
            break;
        }
        assert!(Instant::now() < d1, "expected first POST /camera request");
        thread::sleep(Duration::from_millis(15));
    }
    svc.dispatch(UnifiedOrchIntent::SetDsimOrbit {
        azimuth: 0.0,
        elevation: 0.0,
        distance: 2.0,
        lookat: [0.0, 0.0, 0.0],
        reset: true,
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        svc.poll();
        if posted_cameras.lock().unwrap().len() == 2 {
            break;
        }
        assert!(Instant::now() < deadline, "expected 2 POST /camera requests");
        thread::sleep(Duration::from_millis(15));
    }
    let posts = posted_cameras.lock().unwrap().clone();
    assert!((posts[0]["orbit"]["azimuth"].as_f64().unwrap() - 75.0).abs() < 1e-6);
    assert!((posts[0]["orbit"]["distance"].as_f64().unwrap() - 2.5).abs() < 1e-6);
    assert_eq!(posts[1], json!({"reset_orbit": true}));

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ctrl_thread.join();
    let _ = data_thread.join();
}

#[test]
fn orbit_errors_map_s3_and_never_clobber_estop_banner_and_coalesce_ahead_of_estop() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let next_cam_status = Arc::new(Mutex::new((501u16, r#"{"ok":false,"code":"not_supported"}"#.to_string())));

    let stop_c = Arc::clone(&stop);
    let cam_st = Arc::clone(&next_cam_status);
    let ctrl_thread = thread::spawn(move || {
        ctrl_listener.set_nonblocking(true).unwrap();
        let mut ack = 0u64;
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdr = String::from_utf8_lossy(&raw[..pos]);
                            let cl = hdr
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim().eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            if raw.len() >= pos + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&raw);
            let first = text.lines().next().unwrap_or("");
            let (status_line, body) = if first.starts_with("GET /capabilities ") {
                (
                    "200 OK",
                    json!({
                        "protocol_version": 1,
                        "data_port": data_port,
                        "backend_id": "test-dsim",
                        "robot_id": "unitree_g1_23dof_dex1",
                        "joint_names": ["j0"],
                        "cameras": [],
                        "transports": ["tcp-framed"],
                        "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": false, "estop": true}
                    })
                    .to_string(),
                )
            } else if first.starts_with("GET /status ") {
                (
                    "200 OK",
                    json!({"version":1,"phase":"ready","message":"ok","ack":ack,"control_epoch":1,"reset_id":0,"sim_tick":1,"paused":false,"estop_latched":false,"recorded_frames":0,"saved_episodes":0,"task_success":null})
                        .to_string(),
                )
            } else if first.starts_with("GET /health ") {
                ("200 OK", json!({"ok":true,"publish_hz":20.0}).to_string())
            } else if first.starts_with("GET /camera ") {
                (
                    "200 OK",
                    json!({"ok":true,"publish_hz":20.0,"default_orbit":{"azimuth":40.0,"elevation":-20.0,"distance":2.0,"lookat":[0.0,0.0,0.9]}})
                        .to_string(),
                )
            } else if first.starts_with("POST /camera ") {
                let (code, b) = cam_st.lock().unwrap().clone();
                let sl = match code {
                    400 => "400 Bad Request",
                    501 => "501 Not Implemented",
                    _ => "200 OK",
                };
                (sl, b)
            } else if first.starts_with("POST /control ") {
                ack += 1;
                (
                    "200 OK",
                    json!({"ok":true,"code":"ok","snapshot":{"version":1,"phase":"estopped","message":"estop","ack":ack,"control_epoch":2,"reset_id":0,"sim_tick":1,"paused":false,"estop_latched":true,"recorded_frames":0,"saved_episodes":0,"task_success":null}})
                        .to_string(),
                )
            } else {
                ("404 Not Found", r#"{"ok":false}"#.to_string())
            };
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let stop_d = Arc::clone(&stop);
    let data_thread = thread::spawn(move || {
        data_listener.set_nonblocking(true).unwrap();
        let mut _held = Vec::new();
        while !stop_d.load(Ordering::Acquire) {
            if let Ok((s, _)) = data_listener.accept() {
                _held.push(s);
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: "g1-sim-01".into(),
    });
    wait_for(&mut svc, Duration::from_secs(5), "connected", |s| {
        s.dsim_connected && s.dsim_orbit_supported
    });

    // POST /camera 400 maps to InvalidConfig (400, false) without disabling orbit support.
    *next_cam_status.lock().unwrap() = (400, r#"{"ok":false,"code":"bad_orbit"}"#.into());
    svc.dispatch(UnifiedOrchIntent::SetDsimOrbit {
        azimuth: 55.0,
        elevation: -15.0,
        distance: 2.0,
        lookat: [0.0, 0.0, 0.9],
        reset: false,
    });
    let e400 = wait_for(&mut svc, Duration::from_secs(3), "400 mapped", |s| {
        s.last_error.as_deref().is_some_and(|m| m.contains("400") || m.contains("bad_orbit"))
    });
    assert_eq!(e400.last_error_status, Some(400));
    assert_eq!(e400.last_error_recoverable, Some(false));
    assert!(e400.dsim_orbit_supported);

    // POST /camera 501 maps to CapabilityUnsupported (400, E_CAPABILITY_UNSUPPORTED, false) and disables orbit support.
    *next_cam_status.lock().unwrap() = (501, r#"{"ok":false,"code":"not_supported"}"#.into());
    svc.dispatch(UnifiedOrchIntent::SetDsimOrbit {
        azimuth: 50.0,
        elevation: -15.0,
        distance: 2.0,
        lookat: [0.0, 0.0, 0.9],
        reset: false,
    });
    let e501 = wait_for(&mut svc, Duration::from_secs(3), "501 mapped", |s| {
        !s.dsim_orbit_supported
    });
    assert_eq!(e501.last_error_status, Some(400));
    assert_eq!(e501.last_error_code.as_deref(), Some("E_CAPABILITY_UNSUPPORTED"));
    assert_eq!(e501.last_error_recoverable, Some(false));

    // Re-connect so orbit support is re-probed as enabled before testing E-STOP preemption & banner preservation.
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: "g1-sim-01".into(),
    });
    wait_for(&mut svc, Duration::from_secs(5), "reconnected", |s| {
        s.dsim_connected && s.dsim_orbit_supported
    });

    // Trigger E-STOP via BothPalmsStop burst after 5 orbit updates -> E-STOP wins and error banner stays intact after valid orbit.
    *next_cam_status.lock().unwrap() = (200, r#"{"ok":true,"mode":"free"}"#.into());
    for i in 0..5 {
        svc.dispatch(UnifiedOrchIntent::SetDsimOrbit {
            azimuth: 60.0 + i as f64,
            elevation: -15.0,
            distance: 2.0,
            lookat: [0.0, 0.0, 0.9],
            reset: false,
        });
    }
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::BothPalmsStop));
    let estop = wait_for(&mut svc, Duration::from_secs(3), "BothPalmsStop estopped", |s| {
        s.arp_state == ArpState::Estopped
    });
    assert_eq!(estop.arp_state, ArpState::Estopped);

    // Record a safety/policy error, then confirm valid orbit does not clear it.
    svc.dispatch(UnifiedOrchIntent::HomeRobot);
    let safety_err = wait_for(&mut svc, Duration::from_secs(3), "home blocked by estop", |s| {
        s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });
    let prev_err = safety_err.last_error.clone();
    svc.dispatch(UnifiedOrchIntent::SetDsimOrbit {
        azimuth: 82.0,
        elevation: -10.0,
        distance: 2.2,
        lookat: [0.0, 0.0, 0.9],
        reset: false,
    });
    thread::sleep(Duration::from_millis(120));
    svc.poll();
    assert_eq!(svc.state().last_error, prev_err);
    assert_eq!(svc.state().last_error_code.as_deref(), Some("E_ESTOP_LATCHED"));

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ctrl_thread.join();
    let _ = data_thread.join();
}

#[test]
fn ready_to_start_home_seq_and_start_alignment_gate_fail_closed() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "pico4-gate".into(),
        steps: vec!["reach".into(), "grasp".into()],
        target_episodes: 2,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "loopback ready", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled && s.web_vr_url.is_some()
    });
    let url = ready.web_vr_url.clone().unwrap();
    assert_eq!(ready.home_seq, 1);

    // 1. Live headset connects -> start gate active (Fail-Closed).
    let conn_body = json!({
        "url": "https://192.168.1.10:8012/?token=test",
        "headset_connected": true,
        "client_label": "PICO 4 Ultra"
    })
    .to_string();
    let (st, j) = http_json(&url, "POST", "/api/webxr_status", Some(&conn_body));
    assert_eq!(st, 200, "{j}");
    assert_eq!(j["state"]["xr_headset_connected"], true);

    // 2. Calibrate XR -> lands in ReadyToStart.
    let (st, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"calibrate"}"#),
    );
    assert_eq!(st, 200, "{j}");
    assert_eq!(j["state"]["capture_stage"], "ReadyToStart");

    // 3. Out-of-range hands -> StartEpisode & record_toggle fail closed with 409 START_GATE_BLOCKED.
    let blocked_body = json!({
        "headset_connected": true,
        "synced_home_seq": 1,
        "start_gate": {
            "ready": false,
            "left_err_m": 0.04,
            "right_err_m": 0.18,
            "left_delta_local": [0.02, 0.02, 0.02],
            "right_delta_local": [0.18, 0.0, 0.0],
            "grip_released": true,
            "trigger_released": true,
            "robot_homed": true,
            "tracking_ok": true,
            "block_reason": "RIGHT_HAND_OUT_OF_RANGE"
        }
    })
    .to_string();
    let (st, j) = http_json(&url, "POST", "/api/webxr_status", Some(&blocked_body));
    assert_eq!(st, 200, "{j}");
    assert_eq!(j["state"]["start_gate"]["ready"], false);
    assert_eq!(j["state"]["next_step_zh"]["phase_badge"], "ALIGN_HANDS");

    let (st, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"record_toggle"}"#),
    );
    assert_eq!(st, 409, "{j}");
    assert_eq!(j["error_code"], "E_INVALID_STATE");
    assert_eq!(j["recoverable"], false);
    assert_eq!(j["block_reason"], "RIGHT_HAND_OUT_OF_RANGE");
    assert_eq!(j["start_gate"]["left_err_m"], 0.04);

    // 4. Spoofed ready=true with stale synced_home_seq=0 (< home_seq=1) -> Studio rejects ROBOT_NOT_HOMED!
    let spoof_body = json!({
        "headset_connected": true,
        "synced_home_seq": 0,
        "start_gate": {
            "ready": true,
            "left_err_m": 0.02,
            "right_err_m": 0.03,
            "grip_released": true,
            "trigger_released": true,
            "robot_homed": true,
            "tracking_ok": true,
            "block_reason": null
        }
    })
    .to_string();
    let (st, j) = http_json(&url, "POST", "/api/webxr_status", Some(&spoof_body));
    assert_eq!(st, 200, "{j}");
    assert_eq!(j["state"]["start_gate"]["robot_homed"], false);
    assert_eq!(j["state"]["start_gate"]["ready"], false);
    assert_eq!(j["state"]["start_gate"]["block_reason"], "ROBOT_NOT_HOMED");

    let (st, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"start"}"#),
    );
    assert_eq!(st, 409, "{j}");
    assert_eq!(j["block_reason"], "ROBOT_NOT_HOMED");

    // 5. Aligned + synced_home_seq=1 -> READY_TO_START and StartEpisode succeeds.
    let ok_body = json!({
        "headset_connected": true,
        "synced_home_seq": 1,
        "start_gate": {
            "ready": true,
            "left_err_m": 0.04,
            "right_err_m": 0.05,
            "grip_released": true,
            "trigger_released": true,
            "robot_homed": true,
            "tracking_ok": true,
            "block_reason": null
        }
    })
    .to_string();
    let (st, j) = http_json(&url, "POST", "/api/webxr_status", Some(&ok_body));
    assert_eq!(st, 200, "{j}");
    assert_eq!(j["state"]["start_gate"]["ready"], true);
    assert_eq!(j["state"]["next_step_en"]["phase_badge"], "READY_TO_START");

    let (st, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"start"}"#),
    );
    assert_eq!(st, 200, "{j}");
    assert_eq!(j["state"]["guided_state"], "Recording");
    assert_eq!(j["state"]["capture_stage"], "Recording");

    // Record 1 real frame, stop -> ReviewReady, accept -> auto-home (home_seq 1->2) & stop in ReadyToStart.
    let (st, _) = http_json(
        &url,
        "POST",
        "/api/pose",
        Some(r#"{"left_xyz":[0.38,0.18,0.96],"left_grip_held":true,"left_gripper":0.2}"#),
    );
    assert_eq!(st, 200);
    wait_for(&mut svc, Duration::from_secs(4), "frame recorded", |s| {
        s.recorder_status.as_ref().is_some_and(|r| r.frame_count >= 1)
    });
    let (st, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"stop"}"#),
    );
    assert_eq!(st, 200);
    wait_for(&mut svc, Duration::from_secs(5), "ReviewReady", |s| {
        s.guided_state == GuidedState::ReviewReady
    });
    let (st, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"accept"}"#),
    );
    assert_eq!(st, 200);
    let after_save = wait_for(&mut svc, Duration::from_secs(8), "saved & homed to ReadyToStart", |s| {
        s.completed_episodes == 1
            && s.home_seq == 2
            && s.capture_stage == CaptureStage::ReadyToStart
    });
    assert_ne!(after_save.guided_state, GuidedState::Recording);
    assert!(!after_save.start_gate.robot_homed);
    assert_eq!(after_save.start_gate.block_reason.as_deref(), Some("ROBOT_NOT_HOMED"));

    // 6. Sync home_seq=2, start ep 2, stop, discard -> auto-home (home_seq 2->3) & ReadyToStart.
    let ok2_body = json!({
        "headset_connected": true,
        "synced_home_seq": 2,
        "start_gate": {
            "ready": true,
            "left_err_m": 0.03,
            "right_err_m": 0.04,
            "grip_released": true,
            "trigger_released": true,
            "robot_homed": true,
            "tracking_ok": true,
            "block_reason": null
        }
    })
    .to_string();
    let (st, _) = http_json(&url, "POST", "/api/webxr_status", Some(&ok2_body));
    assert_eq!(st, 200);
    let (st, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"start"}"#),
    );
    assert_eq!(st, 200, "{j}");
    // Record 1 real frame in ep2 before stopping (0-frame episodes are refused by the recorder).
    let (st, _) = http_json(
        &url,
        "POST",
        "/api/pose",
        Some(r#"{"left_xyz":[0.37,0.18,0.96],"left_grip_held":true,"left_gripper":0.2}"#),
    );
    assert_eq!(st, 200);
    wait_for(&mut svc, Duration::from_secs(4), "ep2 frame recorded", |s| {
        s.recorder_status.as_ref().is_some_and(|r| r.frame_count >= 1)
    });
    let (st, _) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_controller","action":"stop"}"#),
    );
    assert_eq!(st, 200);
    wait_for(&mut svc, Duration::from_secs(5), "ep2 ReviewReady", |s| {
        s.guided_state == GuidedState::ReviewReady
    });
    let (st, j) = http_json(
        &url,
        "POST",
        "/api/action",
        Some(r#"{"source":"vr_hud","action":"discard"}"#),
    );
    assert_eq!(st, 200, "{j}");
    assert_eq!(j["state"]["home_seq"], 3);
    assert_eq!(j["state"]["capture_stage"], "ReadyToStart");
    assert_eq!(j["state"]["start_gate"]["robot_homed"], false);

    svc.shutdown();
}

#[test]
fn dataset_dir_dedups_prefix_and_splits_on_camera_or_fps_mismatch() {
    assert_eq!(
        sim_loopback::dataset_dir_name_for_id("sim-vr-pick"),
        "sim-vr-pick"
    );
    assert_eq!(
        sim_loopback::dataset_dir_name_for_id("pick"),
        "sim-vr-pick"
    );

    let root = tempfile::tempdir().unwrap();
    let base_dir = root.path().join("sim-vr-pick");
    fs::create_dir_all(base_dir.join("meta")).unwrap();
    fs::write(
        base_dir.join("meta/info.json"),
        serde_json::json!({
            "fps": 30.0,
            "features": {
                "observation.state": {"dtype": "float32"}
            }
        })
        .to_string(),
    )
    .unwrap();

    // Compatible (no cameras, 30 Hz) reuses primary directory.
    let no_cam_frames = vec![sim_loopback::RecordedFrame {
        timestamp_s: 0.0,
        frame_index: 0,
        state: vec![0.0],
        action: vec![0.0],
        cameras: std::collections::BTreeMap::new(),
    }];
    let (chosen_same, reused_same, fps_same) =
        sim_loopback::resolve_compatible_dataset_dir(root.path(), "sim-vr-pick", &no_cam_frames, 30.0);
    assert_eq!(chosen_same, base_dir);
    assert!(reused_same);
    assert!((fps_same - 30.0).abs() < 1e-6);

    // Mismatched FPS (20 Hz vs 30 Hz) isolates into a fresh sibling directory with base reset.
    let (chosen_fps, reused_fps, fps_new) =
        sim_loopback::resolve_compatible_dataset_dir(root.path(), "sim-vr-pick", &no_cam_frames, 20.0);
    assert_ne!(chosen_fps, base_dir);
    assert!(!reused_fps);
    assert!((fps_new - 20.0).abs() < 1e-6);

    // Mismatched camera schema isolates even when FPS matches.
    let mut cams = std::collections::BTreeMap::new();
    cams.insert(
        "head_rgb".into(),
        std::sync::Arc::new(dorobot_studio_core::api::nexus::NexusPreview {
            sequence: 1,
            width: 1,
            height: 1,
            rgb: vec![0, 0, 0],
        }),
    );
    let cam_frames = vec![sim_loopback::RecordedFrame {
        timestamp_s: 0.0,
        frame_index: 0,
        state: vec![0.0],
        action: vec![0.0],
        cameras: cams,
    }];
    let (chosen_cam, reused_cam, _) =
        sim_loopback::resolve_compatible_dataset_dir(root.path(), "sim-vr-pick", &cam_frames, 30.0);
    assert_ne!(chosen_cam, base_dir);
    assert!(!reused_cam);

    // P2-8: path-traversal sanitization and dirty non-empty directory isolation (missing info.json).
    assert_eq!(
        sim_loopback::dataset_dir_name_for_id("../evil\\dir/pick"),
        "sim-vr-evil-dir-pick"
    );
    let dirty_dir = root.path().join("sim-vr-dirty");
    fs::create_dir_all(dirty_dir.join("data")).unwrap();
    fs::write(dirty_dir.join("data/stale.parquet"), b"corrupt").unwrap();
    let (chosen_dirty, reused_dirty, _) =
        sim_loopback::resolve_compatible_dataset_dir(root.path(), "dirty", &no_cam_frames, 20.0);
    assert_ne!(chosen_dirty, dirty_dir);
    assert!(!reused_dirty);
}

#[test]
fn dsim_tick_recording_decoupled_from_slow_action_joint_and_reports_true_dropped_frames() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    use dorobot_studio_core::guided_session::{
        action_joint_topic, recorder_command_topic, recorder_status_topic,
        RecorderCmd, RecorderStatus,
    };
    use zenoh::Wait;

    let tmp = tempfile::tempdir().unwrap();
    let profile_id = "unitree_g1_23dof_dex1";
    let spec = profile_control_spec(profile_id).unwrap();
    let joint_names: Vec<String> = spec.joint_names.iter().map(|s| (*s).to_string()).collect();
    let n_joints = joint_names.len();
    let step_cap = spec.max_delta_per_step[0].max(0.01);
    let act1_v = (step_cap * 0.5).clamp(spec.action_lower[0], spec.action_upper[0]);
    let act2_v = (step_cap * 1.0).clamp(spec.action_lower[0], spec.action_upper[0]);
    let act3_v = (step_cap * 1.5).clamp(spec.action_lower[0], spec.action_upper[0]);

    let live_feed = Arc::new(Mutex::new(sim_loopback::LiveSimFeed::default()));
    let device_id = "sim-g1-decoupled";
    let host = sim_loopback::SimLoopbackHost::start(
        "g1-decoupled",
        device_id,
        profile_id,
        tmp.path().to_path_buf(),
        joint_names.clone(),
        Arc::clone(&live_feed),
    )
    .unwrap();

    let mut cfg = zenoh::Config::default();
    cfg.insert_json5("mode", "\"peer\"").unwrap();
    cfg.insert_json5(
        "connect/endpoints",
        &serde_json::to_string(&vec![host.endpoints.zenoh_endpoint.clone()]).unwrap(),
    )
    .unwrap();
    let z = zenoh::open(cfg).wait().unwrap();
    let cmd_topic = recorder_command_topic(device_id);
    let act_topic = action_joint_topic(device_id);
    let st_sub = z
        .declare_subscriber(recorder_status_topic(device_id))
        .with(zenoh::handlers::RingChannel::new(64))
        .wait()
        .unwrap();

    let wait_status = |desc: &str, pred: &dyn Fn(&RecorderStatus) -> bool| -> RecorderStatus {
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut last = None;
        while Instant::now() < deadline {
            while let Ok(Some(sample)) = st_sub.try_recv() {
                if let Ok(st) = serde_json::from_slice::<RecorderStatus>(&sample.payload().to_bytes()) {
                    if pred(&st) {
                        return st;
                    }
                    last = Some(st);
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {desc}; last status: {last:?}");
    };

    let make_cams = |seq: u64| {
        let mut cams = std::collections::BTreeMap::new();
        for name in ["head", "left_wrist", "right_wrist"] {
            cams.insert(
                name.to_string(),
                Arc::new(dorobot_studio_core::api::nexus::NexusPreview {
                    sequence: seq,
                    width: 2,
                    height: 2,
                    rgb: vec![40, 80, 120, 40, 80, 120, 40, 80, 120, 40, 80, 120],
                }),
            );
        }
        cams
    };

    let send_cmd = |cmd: &RecorderCmd| {
        let bytes = serde_json::to_vec(cmd).unwrap();
        z.put(&cmd_topic, bytes).wait().unwrap();
    };
    let send_action = |val0: f64| {
        let mut positions = vec![0.0; n_joints];
        positions[0] = val0;
        let msg = json!({
            "capture_utc_ns": 1_000u64,
            "joint_names": joint_names,
            "positions": positions,
        });
        z.put(&act_topic, serde_json::to_vec(&msg).unwrap()).wait().unwrap();
    };
    let push_tick = |sim_ns: u64, seq: u64, measured0: f64| {
        let mut measured = vec![0.0; n_joints];
        measured[0] = measured0;
        let mut feed = live_feed.lock().unwrap();
        feed.dsim_publish_hz = Some(20.0);
        feed.sim_time_ns = sim_ns;
        feed.measured_joint_names = joint_names.clone();
        feed.measured_joint_positions = measured;
        feed.cameras = make_cams(seq);
        feed.push_tick_snapshot(sim_ns);
    };

    // Seed DSIM clock before StartEpisode so action_joint never falls back to wall-clock mode.
    push_tick(900_000_000, 1, 0.0);
    // Allow Zenoh peer discovery to settle.
    wait_status("initial recorder heartbeat", &|s| s.state == RecorderState::Idle);

    // Part A: 20 DSIM ticks @ 50 ms with only 3 action_joint messages -> 20 frames, 0 drops, held actions.
    let ep_a = "ep-decoupled-smooth".to_string();
    send_cmd(&RecorderCmd::StartEpisode {
        task_id: "sim-vr-decoupled".into(),
        dataset_id: "ds-smooth".into(),
        episode_uuid: ep_a.clone(),
        atomic_steps: Vec::new(),
        abnormal: false,
    });
    wait_status("ep_a recording", &|s| s.episode_uuid == ep_a && s.state == RecorderState::Recording);

    let base_ns = 1_000_000_000u64;
    for i in 0..20u64 {
        if i == 1 {
            send_action(act1_v);
            thread::sleep(Duration::from_millis(25));
        } else if i == 9 {
            send_action(act2_v);
            thread::sleep(Duration::from_millis(25));
        } else if i == 17 {
            send_action(act3_v);
            thread::sleep(Duration::from_millis(25));
        }
        push_tick(base_ns + i * 50_000_000, 10 + i, i as f64 * 0.001);
        thread::sleep(Duration::from_millis(12));
    }
    let rec_a = wait_status("ep_a 20 frames", &|s| s.episode_uuid == ep_a && s.frame_count == 20);
    assert_eq!(rec_a.dropped_frames, 0, "smooth 20 Hz ticks must report 0 live dropped frames");

    send_cmd(&RecorderCmd::StopEpisode { episode_uuid: ep_a.clone() });
    wait_status("ep_a review", &|s| s.episode_uuid == ep_a && s.state == RecorderState::ReviewReady);
    send_cmd(&RecorderCmd::UploadEpisode {
        episode_uuid: ep_a.clone(),
        dataset_id: "ds-smooth".into(),
        cloud_url: String::new(),
    });
    let up_a = wait_status("ep_a uploaded", &|s| s.episode_uuid == ep_a && s.state == RecorderState::Uploaded);
    let ds_smooth = PathBuf::from(up_a.record_id.as_deref().unwrap());
    let ep0 = LeRobotDataset::open(&ds_smooth).unwrap().load_episode(0).unwrap();
    assert_eq!(ep0.frames.len(), 20);
    assert!(
        (ep0.frames[5].action[0] - act1_v as f32).abs() < 1e-4,
        "expected held action1 {act1_v} at frame 5, got {}",
        ep0.frames[5].action[0]
    );
    assert!(
        (ep0.frames[13].action[0] - act2_v as f32).abs() < 1e-4,
        "expected held action2 {act2_v} at frame 13, got {}",
        ep0.frames[13].action[0]
    );
    let qa_a = crate::closed_loop::RecordingReleaseAdapter::compute_dataset_qa(&ds_smooth, profile_id).unwrap();
    assert_eq!(qa_a.dropped_frames, 0);
    assert_eq!(qa_a.drop_rate_pct(), 0.0);
    assert_eq!(qa_a.missing_camera_frames, 0);

    // Part B & C: 150 ms gap (2 missed frames @ 20 Hz) reports live dropped_frames == 2 matching QA,
    // and repeated identical sim_time_ns ticks (paused DSIM) produce 0 duplicate frames.
    let ep_b = "ep-decoupled-gap".to_string();
    send_cmd(&RecorderCmd::StartEpisode {
        task_id: "sim-vr-decoupled".into(),
        dataset_id: "ds-gap".into(),
        episode_uuid: ep_b.clone(),
        atomic_steps: Vec::new(),
        abnormal: false,
    });
    wait_status("ep_b recording", &|s| s.episode_uuid == ep_b && s.state == RecorderState::Recording);
    let gap_base = 3_000_000_000u64;
    for (k, off_ms) in [0u64, 50, 200, 250].into_iter().enumerate() {
        push_tick(gap_base + off_ms * 1_000_000, 100 + k as u64, 0.05);
        thread::sleep(Duration::from_millis(20));
    }
    // Paused DSIM repeats last sim_time_ns -> must NOT add duplicate frames.
    for r in 0..3u64 {
        push_tick(gap_base + 250_000_000, 200 + r, 0.05);
        thread::sleep(Duration::from_millis(15));
    }
    let rec_b = wait_status("ep_b 4 frames with 2 drops", &|s| {
        s.episode_uuid == ep_b && s.frame_count == 4 && s.dropped_frames == 2
    });
    assert_eq!(rec_b.frame_count, 4);
    assert_eq!(rec_b.dropped_frames, 2);
    // Give one extra poll cycle to confirm paused duplicates did not increment frame_count.
    thread::sleep(Duration::from_millis(60));
    send_cmd(&RecorderCmd::StopEpisode { episode_uuid: ep_b.clone() });
    let rev_b = wait_status("ep_b review", &|s| s.episode_uuid == ep_b && s.state == RecorderState::ReviewReady);
    assert_eq!(rev_b.frame_count, 4);
    assert_eq!(rev_b.dropped_frames, 2);
    send_cmd(&RecorderCmd::UploadEpisode {
        episode_uuid: ep_b.clone(),
        dataset_id: "ds-gap".into(),
        cloud_url: String::new(),
    });
    let up_b = wait_status("ep_b uploaded", &|s| s.episode_uuid == ep_b && s.state == RecorderState::Uploaded);
    let ds_gap = PathBuf::from(up_b.record_id.as_deref().unwrap());
    let qa_b = crate::closed_loop::RecordingReleaseAdapter::compute_dataset_qa(&ds_gap, profile_id).unwrap();
    assert_eq!(qa_b.dropped_frames, 2);
    assert_eq!(qa_b.total_frames, 4);

    drop(host);
}

#[test]
fn s2_start_managed_sim_env_blocks_handless_profiles_before_spawn() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let snapshot_path = manifest_dir.join("../../tools/g1_workbench/dorobot_profiles_snapshot.json");
    let snapshot: Value = serde_json::from_slice(&fs::read(&snapshot_path).unwrap()).unwrap();
    let profiles = snapshot["profiles"].as_object().unwrap();

    for handless in ["agibot_a3", "agibot_a3_vlm_nav"] {
        assert!(profiles.contains_key(handless), "expected {handless} in real profile snapshot");
        let tmp = tempfile::tempdir().unwrap();
        let mut svc = UnifiedOrchService::new();
        svc.dispatch(UnifiedOrchIntent::SelectProfile {
            profile_id: handless.into(),
            device_id: format!("sim-{handless}"),
        });
        wait_for(&mut svc, Duration::from_secs(3), "profile updated", |s| {
            s.profile_id == handless
        });
        svc.dispatch(UnifiedOrchIntent::StartManagedSimEnvironment {
            output_root: tmp.path().to_path_buf(),
            task_title: "handless-test".into(),
        });
        let snap = wait_for(&mut svc, Duration::from_secs(3), "handless rejected", |s| {
            s.last_error_code.as_deref() == Some("E_CAPABILITY_UNSUPPORTED")
        });
        assert_eq!(
            snap.dsim_service.phase,
            crate::managed_services::ManagedServicePhase::Failed
        );
        assert!(snap.dsim_service.pid.is_none(), "must fail before spawning process");
        assert!(snap
            .dsim_service
            .error_zh
            .as_deref()
            .unwrap_or("")
            .contains(handless));
        svc.shutdown();
    }
}

#[test]
fn p1_7_headset_connect_resets_stale_calibration_and_grips() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    wait_for(&mut svc, Duration::from_secs(3), "pre-calibrated", |s| {
        s.vr_pose.calibrated
    });
    let mut held = SimVrPose::default();
    held.left_grip_held = true;
    held.right_grip_held = true;
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(held));
    wait_for(&mut svc, Duration::from_secs(3), "grips held", |s| {
        s.vr_pose.left_grip_held && s.vr_pose.right_grip_held
    });
    svc.dispatch(UnifiedOrchIntent::SetPico4WebXrEndpoint {
        url: Some("https://127.0.0.1:8012/?token=test".into()),
        headset_connected: true,
        client_label: Some("PICO 4 Ultra".into()),
        start_gate: None,
        synced_home_seq: None,
        enforce_start_gate: Some(true),
    });
    let snap = wait_for(&mut svc, Duration::from_secs(3), "headset connected reset", |s| {
        s.xr_headset_connected && !s.vr_pose.calibrated
    });
    assert!(!snap.vr_pose.left_grip_held);
    assert!(!snap.vr_pose.right_grip_held);
    assert_eq!(snap.capture_stage, CaptureStage::Idle);
    assert_eq!(snap.vr_source, VrInputSource::LiveTelevuer);
    svc.shutdown();
}

#[test]
fn web_vr_server_port_in_use_falls_back_to_ephemeral_port() {
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = blocker.local_addr().unwrap().port();
    let shared_snap = Arc::new(std::sync::RwLock::new(UnifiedOrchSnapshot::default()));
    let (tx, _rx) = std::sync::mpsc::channel();
    let srv = web_vr::WebVrServer::start(busy_port, shared_snap, tx)
        .expect("WebVrServer must fall back to ephemeral port on AddrInUse");
    let expected_busy = format!("http://127.0.0.1:{busy_port}");
    assert_ne!(srv.url(), expected_busy);
    assert!(srv.url().starts_with("http://127.0.0.1:"));
    drop(srv);
    drop(blocker);
}

#[test]
fn p1_c_should_attach_dsim_health_requires_matching_profile_id() {
    let matching = json!({
        "ok": true,
        "profile_id": "g1_29dof",
        "control_port": 18510,
        "data_port": 18511,
    });
    assert_eq!(
        service::should_attach_dsim_health(&matching, "g1_29dof"),
        Some((18510, 18511))
    );
    assert_eq!(
        service::should_attach_dsim_health(&matching, "unitree_g1_23dof_dex1"),
        None,
        "mismatched profile_id must not attach"
    );
    let missing_profile = json!({
        "ok": true,
        "control_port": 18510,
        "data_port": 18511,
    });
    assert_eq!(
        service::should_attach_dsim_health(&missing_profile, "g1_29dof"),
        None,
        "untagged DSIM server must not attach blindly"
    );
    let unhealthy = json!({
        "ok": false,
        "profile_id": "g1_29dof",
        "control_port": 18510,
        "data_port": 18511,
    });
    assert_eq!(service::should_attach_dsim_health(&unhealthy, "g1_29dof"), None);
}

#[test]
fn carbon_p2_6_p2_8_p2_10_p2_11_regressions() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    use super::dsim_ext::{decode_wire_joint_command, encode_wire_joint_command, WireJointCommand};

    // P2-6: Reject NaN float and invalid UTF-8 in IJCM decoder.
    let valid_cmd = WireJointCommand {
        timestamp_ns: 123,
        frame_id: "epoch:2".into(),
        names: vec!["j0".into()],
        position: vec![0.25],
        velocity: vec![0.0],
        effort: vec![0.0],
        kp: None,
        kd: None,
    };
    let wire = encode_wire_joint_command(&valid_cmd).unwrap();
    assert_eq!(decode_wire_joint_command(&wire).unwrap().frame_id, "epoch:2");
    let pos_bytes = 0.25f32.to_le_bytes();
    let pos_idx = wire
        .windows(4)
        .position(|w| w == pos_bytes)
        .expect("position float bytes");
    let mut nan_wire = wire.clone();
    nan_wire[pos_idx..pos_idx + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(decode_wire_joint_command(&nan_wire).is_err());

    let str_idx = wire
        .windows(7)
        .position(|w| w == b"epoch:2")
        .expect("frame_id bytes");
    let mut bad_utf8 = wire.clone();
    bad_utf8[str_idx] = 0xFF;
    assert!(decode_wire_joint_command(&bad_utf8).is_err());

    // P2-8: WebVrServer requires Host header on GET and rejects Transfer-Encoding / duplicate Content-Length.
    let shared_snap = Arc::new(std::sync::RwLock::new(UnifiedOrchSnapshot::default()));
    let (tx, _rx) = std::sync::mpsc::channel();
    let srv = web_vr::WebVrServer::start(0, shared_snap, tx).unwrap();
    let port: u16 = srv.url().rsplit(':').next().unwrap().parse().unwrap();
    let send_raw = |req: &str| -> u16 {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out.lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .unwrap_or(0)
    };
    assert_eq!(send_raw("GET /api/state HTTP/1.1\r\nConnection: close\r\n\r\n"), 403);
    assert_eq!(
        send_raw(&format!("POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n")),
        400
    );
    assert_eq!(
        send_raw(&format!("POST /api/action HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 2\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}")),
        400
    );
    drop(srv);

    // P2-10: web_vr_ui.html .badge.err contrast >= 4.5:1 against --panel-2 (#1f2733).
    let html = include_str!("web_vr_ui.html");
    assert!(html.contains(".badge.err { border-color: var(--red); color: #ff7b86; }"));
    assert!(crate::style::wcag_contrast(0xFF7B86, 0x1F2733) >= 4.5);

    // P2-11: Gate B S2 full 13-profile parity check against tools/g1_workbench/dorobot_profiles_snapshot.json.
    let snap_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/g1_workbench/dorobot_profiles_snapshot.json");
    let snap_doc: Value = serde_json::from_slice(&std::fs::read(&snap_path).unwrap()).unwrap();
    let profiles = snap_doc["profiles"].as_object().unwrap();
    assert_eq!(profiles.len(), 13, "expected all 13 real profiles in snapshot");
    let mut handless_seen = 0usize;
    let mut manip_seen = 0usize;
    for (pid, entry) in profiles {
        let mapped = crate::closed_loop::RobotProfileId::from_profile_id(pid)
            .unwrap_or_else(|| panic!("unmapped snapshot profile {pid}"));
        let spec_res = profile_control_spec(pid);
        if matches!(
            pid.as_str(),
            "agibot_a3" | "agibot_a3_vlm_nav" | "deeprobotics_dog" | "q1"
        ) {
            assert!(
                matches!(spec_res, Err(UnifiedOrchError::HandlessProfileBlocked(_))),
                "expected HandlessProfileBlocked for {pid}, got {spec_res:?}"
            );
            assert!(!mapped.has_real_hands());
            handless_seen += 1;
        } else {
            let spec = spec_res.unwrap_or_else(|e| panic!("profile {pid} failed spec: {e}"));
            let exp_joints: Vec<&str> = entry["joint_names"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let exp_units: Vec<&str> = entry["units"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let exp_cams: Vec<&str> = entry["required_cameras"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert_eq!(spec.joint_names, exp_joints.as_slice(), "joint_names mismatch for {pid}");
            assert_eq!(spec.units, exp_units.as_slice(), "units mismatch for {pid}");
            assert_eq!(spec.required_cameras, exp_cams.as_slice(), "required_cameras mismatch for {pid}");
            let exp_fps = entry
                .get("recording")
                .and_then(|r| r.get("fps"))
                .and_then(Value::as_f64)
                .unwrap_or(20.0);
            assert_eq!(spec.recording_fps, exp_fps, "fps mismatch for {pid}");
            for (field, actual) in [
                ("action_lower", spec.action_lower),
                ("action_upper", spec.action_upper),
                ("max_delta_per_step", spec.max_delta_per_step),
            ] {
                let exp: Vec<f64> = entry[field]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_f64().unwrap())
                    .collect();
                assert_eq!(actual, exp.as_slice(), "{field} mismatch for {pid}");
            }
            manip_seen += 1;
        }
    }
    assert_eq!(handless_seen, 4);
    assert_eq!(manip_seen, 9);
}

fn spawn_p0_0_mock_dsim(
    backend_id: &'static str,
    measured_val: f32,
) -> (
    u16,
    u16,
    Arc<AtomicBool>,
    Arc<Mutex<Vec<usize>>>,
    Arc<Mutex<Vec<Value>>>,
    thread::JoinHandle<()>,
    thread::JoinHandle<()>,
) {
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let joint_cmds = Arc::new(Mutex::new(Vec::<usize>::new()));
    let vr_poses = Arc::new(Mutex::new(Vec::<Value>::new()));
    let ack = Arc::new(Mutex::new(0u64));

    let stop_c = Arc::clone(&stop);
    let ack_c = Arc::clone(&ack);
    let spec = profile_control_spec("unitree_g1_23dof_dex1").unwrap();
    let jnames: Vec<String> = spec.joint_names.iter().map(|s| s.to_string()).collect();
    let jnames_c = jnames.clone();
    let ctrl_thread = thread::spawn(move || {
        ctrl_listener.set_nonblocking(true).unwrap();
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut req_buf = [0u8; 4096];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let first = req.lines().next().unwrap_or("");
            let body = if first.starts_with("GET /capabilities ") {
                json!({
                    "protocol_version": 1,
                    "backend_id": backend_id,
                    "robot_id": "unitree_g1_23dof_dex1",
                    "joint_names": jnames_c,
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": true, "estop": true},
                    "data_port": data_port
                })
            } else if first.starts_with("POST ") {
                let mut a = ack_c.lock().unwrap();
                *a += 1;
                json!({"ok": true, "code": "OK", "snapshot": {"version": 1, "phase": "ready", "message": "ok", "ack": *a, "control_epoch": 2, "reset_id": 1, "sim_tick": 0, "paused": false, "estop_latched": false, "recorded_frames": 0, "saved_episodes": 0, "task_success": false}})
            } else {
                let a = *ack_c.lock().unwrap();
                json!({"version": 1, "phase": "ready", "message": "ready", "ack": a, "control_epoch": 1, "reset_id": 0, "sim_tick": 0, "paused": false, "estop_latched": false, "recorded_frames": 0, "saved_episodes": 0, "task_success": false})
            };
            let s = body.to_string();
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", s.len(), s);
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let stop_d = Arc::clone(&stop);
    let joint_cmds_d = Arc::clone(&joint_cmds);
    let vr_poses_d = Arc::clone(&vr_poses);
    let data_thread = thread::spawn(move || {
        data_listener.set_nonblocking(true).unwrap();
        while !stop_d.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = data_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let js_cmd = crate::unified_orchestration::dsim_ext::WireJointCommand {
                timestamp_ns: 1_000_000_000,
                frame_id: "sim".into(),
                names: jnames.clone(),
                position: vec![measured_val; jnames.len()],
                velocity: Vec::new(),
                effort: Vec::new(),
                kp: None,
                kd: None,
            };
            let _ = write_frame(
                &mut stream,
                &DsimFrame::new(
                    TAG_JOINT_STATE,
                    crate::unified_orchestration::dsim_ext::encode_wire_joint_command(&js_cmd).unwrap(),
                    Vec::new(),
                ),
            );
            let _ = stream.flush();
            let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
            while !stop_d.load(Ordering::Acquire) {
                match read_frame(&mut stream) {
                    Ok(frame) if frame.tag == TAG_JOINT_COMMAND => {
                        let cmd = decode_wire_joint_command(&frame.meta).unwrap();
                        joint_cmds_d.lock().unwrap().push(cmd.names.len());
                    }
                    Ok(frame) if frame.tag == TAG_VR_POSE => {
                        if let Ok(val) = serde_json::from_slice::<Value>(&frame.meta) {
                            vr_poses_d.lock().unwrap().push(val);
                        }
                    }
                    Ok(_) => {}
                    Err(dorobot_sim_protocol::DsimError::Io(e))
                        if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    Err(_) => break,
                }
            }
        }
    });
    (ctrl_port, data_port, stop, joint_cmds, vr_poses, ctrl_thread, data_thread)
}

#[test]
fn p0_0_home_robot_seeds_measured_and_suppresses_conflicting_studio_joint_cmd() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    // 1) Studio MuJoCo backend: HomeRobot must NOT emit neutral all-zero TAG_JOINT_COMMAND.
    let (cp, dp, stop, cmds, vr_poses, ct, dt) = spawn_p0_0_mock_dsim("mujoco-g1-studio", 0.25);
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{cp},{dp}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: "g1-p0-0".into(),
    });
    wait_for(&mut svc, Duration::from_secs(4), "studio dsim connected", |s| {
        s.dsim_connected && s.latest_joint_positions.first().is_some_and(|v| (*v - 0.25).abs() < 1e-3)
    });
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    wait_for(&mut svc, Duration::from_secs(3), "calibrated", |s| s.vr_pose.calibrated);
    svc.dispatch(UnifiedOrchIntent::HomeRobot);
    wait_for(&mut svc, Duration::from_secs(3), "homed", |s| s.home_seq >= 2);
    thread::sleep(Duration::from_millis(120));
    assert!(cmds.lock().unwrap().is_empty(), "HomeRobot sent conflicting TAG_JOINT_COMMAND to studio DSIM");

    let mut held = SimVrPose::default();
    held.left_grip_held = true;
    held.left_xyz = [0.35, 0.20, 1.00];
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(held));
    thread::sleep(Duration::from_millis(150));
    assert!(cmds.lock().unwrap().is_empty(), "VR pose teleop sent conflicting TAG_JOINT_COMMAND to studio DSIM");
    assert!(!vr_poses.lock().unwrap().is_empty(), "Studio DSIM must still receive TAG_VR_POSE");
    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ct.join();
    let _ = dt.join();

    // 2) Non-studio backend (isaac-sim): MUST still receive canonical FlatBuffers IJCM TAG_JOINT_COMMAND.
    let (cp2, dp2, stop2, cmds2, _vr2, ct2, dt2) = spawn_p0_0_mock_dsim("isaac-sim", 0.0);
    let mut svc2 = UnifiedOrchService::new();
    svc2.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{cp2},{dp2}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: "g1-p0-0-nonstudio".into(),
    });
    wait_for(&mut svc2, Duration::from_secs(4), "isaac dsim connected", |s| s.dsim_connected);
    svc2.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    wait_for(&mut svc2, Duration::from_secs(3), "calibrated", |s| s.vr_pose.calibrated);
    let mut held2 = SimVrPose::default();
    held2.left_grip_held = true;
    held2.left_xyz = [0.35, 0.20, 1.00];
    svc2.dispatch(UnifiedOrchIntent::SimVrUpdatePose(held2));
    let deadline = Instant::now() + Duration::from_secs(3);
    while cmds2.lock().unwrap().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(cmds2.lock().unwrap().first().copied(), Some(25));
    svc2.shutdown();
    stop2.store(true, Ordering::Release);
    let _ = ct2.join();
    let _ = dt2.join();
}

#[test]
fn p2_2_assembly_preflight_blocks_estop_unloaded_and_real_without_c3_but_allows_sim() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    use crate::closed_loop::{C3SignOffRecord, ClosedLoopState};
    use crate::presets::{contract, ExampleProfile};
    use dorobot_studio_core::api::robotics::{
        LoadedSkill, ModelRecord, ResourceMeta, ResourceRef, RoboticsSnapshot, SkillInstance,
    };

    let mut orch = UnifiedOrchSnapshot::default();
    orch.profile_id = "unitree_g1_23dof_dex1".into();
    orch.heartbeat_ok = true;
    let mut cl = ClosedLoopState::default();
    let mut s = RoboticsSnapshot::default();

    let ckpt = "1".repeat(64);
    let rel = "2".repeat(64);
    let om = "3".repeat(64);
    let model_ref = ResourceRef { id: "act-g1".into(), version: 1 };
    let skill_ref = ResourceRef { id: "grasp-block".into(), version: 1 };
    let mut c = contract(ExampleProfile::Woodblock);
    c.robot_profile = "unitree_g1_23dof_dex1".into();
    s.resources.models.insert(
        model_ref.key(),
        ModelRecord {
            meta: ResourceMeta { reference: model_ref.clone(), name: "ACT".into(), description: String::new() },
            contract: c,
            path: std::path::PathBuf::from("/tmp/act"),
            source_job: None,
            training_step: None,
            provenance: json!({
                "schema_version": crate::model_metadata::MODEL_REGISTRY_SCHEMA_V1,
                "checkpoint_sha256": ckpt,
            }),
        },
    );
    s.resources.skill_instances.insert(
        skill_ref.key(),
        SkillInstance {
            meta: ResourceMeta { reference: skill_ref.clone(), name: "Grasp".into(), description: String::new() },
            definition: ResourceRef { id: "def".into(), version: 1 },
            device: ResourceRef { id: "dev".into(), version: 1 },
            model: Some(model_ref.clone()),
            enabled: true,
            arguments: json!({}),
        },
    );
    let steps = vec![UnifiedSequenceStep {
        skill_id: skill_ref.key(),
        label: "grasp-block".into(),
        action_kind: "skill_invoke".into(),
        simulation_stub: false,
        arguments: json!({}),
    }];

    // Unloaded skill blocked.
    assert!(validate_assembly_preflight(&orch, &cl, &s, &steps, EnvironmentMode::Sim, ComputeTier::Edge5090).is_err());
    s.loaded_skills.insert(
        skill_ref.key(),
        LoadedSkill { skill: skill_ref.clone(), generation: 1, job_id: "j".into(), model: Some(model_ref) },
    );
    // Sim allowed once loaded.
    assert!(validate_assembly_preflight(&orch, &cl, &s, &steps, EnvironmentMode::Sim, ComputeTier::Edge5090).is_ok());

    // E-STOP blocked.
    orch.arp_state = ArpState::Estopped;
    assert!(validate_assembly_preflight(&orch, &cl, &s, &steps, EnvironmentMode::Sim, ComputeTier::Edge5090).is_err());
    orch.arp_state = ArpState::TeleopEnabled;

    // REAL blocked without C3 sign-off.
    assert!(validate_assembly_preflight(&orch, &cl, &s, &steps, EnvironmentMode::Real, ComputeTier::Edge310P).is_err());

    // REAL blocked with forged artifact_sha256 == checkpoint_sha256.
    cl.tier_pins.push(TierWeightPin {
        tier: ComputeTier::Edge310P,
        target_soc: "Ascend310P".into(),
        profile_id: "unitree_g1_23dof_dex1".into(),
        release_sha256: rel.clone(),
        weights_sha256: ckpt.clone(),
        artifact_kind: "om".into(),
        artifact_sha256: ckpt.clone(),
        provenance: EnvironmentMode::Sim,
        sim_to_real_signed_off: true,
    });
    assert!(validate_assembly_preflight(&orch, &cl, &s, &steps, EnvironmentMode::Real, ComputeTier::Edge310P).is_err());

    // REAL allowed with distinct .om artifact + valid C3 sign-off.
    cl.tier_pins.clear();
    cl.tier_pins.push(TierWeightPin {
        tier: ComputeTier::Edge310P,
        target_soc: "Ascend310P".into(),
        profile_id: "unitree_g1_23dof_dex1".into(),
        release_sha256: rel.clone(),
        weights_sha256: ckpt.clone(),
        artifact_kind: "om".into(),
        artifact_sha256: om.clone(),
        provenance: EnvironmentMode::Sim,
        sim_to_real_signed_off: true,
    });
    cl.c3_sign_offs.push(C3SignOffRecord {
        release_sha256: rel,
        checkpoint_sha256: ckpt,
        artifact_sha256: om,
        profile_id: "unitree_g1_23dof_dex1".into(),
        tier: ComputeTier::Edge310P,
        target_soc: "Ascend310P".into(),
        signer: "glight2000".into(),
        evidence_note: "bench verified".into(),
        signed_at_utc: "2026-12-23T00:00:00Z".into(),
    });
    assert!(validate_assembly_preflight(&orch, &cl, &s, &steps, EnvironmentMode::Real, ComputeTier::Edge310P).is_ok());
}

#[test]
fn p2_2_sequence_receipts_distinguish_stub_vs_measured_and_stop_on_failure() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let stub = SequenceStepReceipt {
        index: 0,
        skill_id: "nav@1".into(),
        label: "nav".into(),
        simulation_stub: true,
        observed_success: None,
        message: "stub".into(),
        elapsed_ms: 12,
    };
    let stub_zh = crate::workspace::format_sequence_receipt_line(&stub, false);
    assert!(stub_zh.contains("模拟桩") && !stub_zh.contains("实测通过"), "{stub_zh}");

    let pass = SequenceStepReceipt {
        index: 1,
        skill_id: "home@1".into(),
        label: "home".into(),
        simulation_stub: false,
        observed_success: Some(true),
        message: "ok".into(),
        elapsed_ms: 1200,
    };
    let pass_zh = crate::workspace::format_sequence_receipt_line(&pass, false);
    assert!(pass_zh.contains("实测通过") && pass_zh.contains("1.20s"), "{pass_zh}");

    // End-to-end: uncalibrated reach_cube returns Some(false) and stops immediately without running step 2 (home).
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "fail-fast".into(),
        steps: vec!["nav".into(), "reach".into(), "home".into()],
        target_episodes: 1,
    });
    wait_for(&mut svc, Duration::from_secs(10), "ARP TeleopEnabled", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled && s.heartbeat_ok
    });
    svc.dispatch(UnifiedOrchIntent::RunSkillSequence {
        name: "fail-fast".into(),
        steps: vec![
            UnifiedSequenceStep {
                skill_id: "nav@1".into(),
                label: "nav".into(),
                action_kind: "navigation_stub".into(),
                simulation_stub: true,
                arguments: json!({}),
            },
            UnifiedSequenceStep {
                skill_id: "reach@1".into(),
                label: "reach".into(),
                action_kind: "reach_cube".into(),
                simulation_stub: false,
                arguments: json!({}),
            },
            UnifiedSequenceStep {
                skill_id: "home@1".into(),
                label: "home".into(),
                action_kind: "home".into(),
                simulation_stub: false,
                arguments: json!({}),
            },
        ],
        timeout_sim_s: 10.0,
    });
    let snap = wait_for(&mut svc, Duration::from_secs(4), "sequence fail fast", |s| {
        s.sequence_run.phase == SequenceRunPhase::Failed
    });
    assert_eq!(snap.sequence_run.receipts.len(), 2, "must halt after step 2 failure without retrying or running step 3");
    assert!(snap.sequence_run.receipts[0].simulation_stub);
    assert_eq!(snap.sequence_run.receipts[1].observed_success, Some(false));
    svc.shutdown();
}

#[test]
fn red_green_g41_idle_host_estop_latches_and_rearms_atomically() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let mut svc = UnifiedOrchService::default();
    let _ = dorobot_studio_core::whole_body::trigger_host_estop("test_g41_idle");
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let estopped = wait_for(&mut svc, Duration::from_secs(3), "idle estop latched", |s| {
        s.arp_state == ArpState::Estopped
    });
    assert!(estopped.stop_confirmed, "idle E-STOP with no active backend must be locally rearmable");
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());
    assert!(estopped.status.contains("local idle"));

    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(3), "idle rearmed", |s| {
        s.arp_state == ArpState::Disconnected
    });
    assert!(
        dorobot_studio_core::whole_body::is_host_estop_latched(),
        "orchestration RearmAndReset MUST NOT clear the global host E-STOP latch"
    );
    svc.shutdown();
}

#[test]
fn red_green_g41_unconfirmed_backend_stop_keeps_host_estop_latched_on_rearm() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);
    let ctrl_thread = thread::spawn(move || {
        ctrl_listener.set_nonblocking(true).unwrap();
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut req = [0u8; 4096];
            let Ok(n) = stream.read(&mut req) else { continue };
            let text = String::from_utf8_lossy(&req[..n]);
            let first = text.lines().next().unwrap_or("");
            let body = if first.contains("/capabilities") {
                json!({
                    "protocol_version": 1,
                    "backend_id": "mock-unconfirmed-dsim",
                    "robot_id": "unitree_g1_23dof_dex1",
                    "joint_names": ["j0"],
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": true, "estop": true},
                    "data_port": data_port
                })
            } else if first.contains("/control") && text.contains("estop") {
                // Simulate unconfirmed stop: estop_latched stays false!
                json!({
                    "version": 1, "phase": "running", "message": "relay stuck", "ack": 0,
                    "control_epoch": 1, "reset_id": 0, "sim_tick": 5,
                    "paused": false, "estop_latched": false, "recorded_frames": 0,
                    "saved_episodes": 0, "task_success": false
                })
            } else {
                json!({
                    "version": 1, "phase": "ready", "message": "ok", "ack": 0,
                    "control_epoch": 1, "reset_id": 0, "sim_tick": 5,
                    "paused": false, "estop_latched": false, "recorded_frames": 0,
                    "saved_episodes": 0, "task_success": false
                })
            };
            let b = body.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                b.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let stop_d = Arc::clone(&stop);
    let data_thread = thread::spawn(move || {
        data_listener.set_nonblocking(true).unwrap();
        while !stop_d.load(Ordering::Acquire) {
            if let Ok((_stream, _)) = data_listener.accept() {
                while !stop_d.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(20));
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    let mut svc = UnifiedOrchService::default();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: "g1-sim-01".into(),
    });
    wait_for(&mut svc, Duration::from_secs(3), "dsim connected", |s| {
        s.dsim_connected
    });
    let _ = dorobot_studio_core::whole_body::trigger_host_estop("test_g41_unconfirmed");
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let estopped = wait_for(&mut svc, Duration::from_secs(3), "estop unconfirmed", |s| {
        s.arp_state == ArpState::Estopped && !s.stop_confirmed
    });
    assert_eq!(estopped.last_error_code.as_deref(), Some("E_STOP_UNCONFIRMED"));

    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let after_rearm = wait_for(&mut svc, Duration::from_secs(3), "rearm rejected", |s| {
        s.arp_state == ArpState::Estopped && s.last_error_code.as_deref() == Some("E_STOP_UNCONFIRMED")
    });
    assert!(!after_rearm.stop_confirmed);
    assert!(
        dorobot_studio_core::whole_body::is_host_estop_latched(),
        "G41: host E-STOP MUST remain latched when RearmAndReset rejects due to StopUnconfirmed"
    );

    dorobot_studio_core::whole_body::clear_host_estop();
    stop.store(true, Ordering::Release);
    svc.shutdown();
    let _ = ctrl_thread.join();
    let _ = data_thread.join();
}

#[test]
fn red_green_teleop_input_source_serde_compat_and_so101_profile_defaults() {
    // Legacy snake_case payloads deserialize identically via VrInputSource alias.
    assert_eq!(
        serde_json::from_str::<VrInputSource>(r#""page_simulator""#).unwrap(),
        TeleopInputSource::PageSimulator
    );
    assert_eq!(
        serde_json::from_str::<VrInputSource>(r#""live_televuer""#).unwrap(),
        TeleopInputSource::LiveTelevuer
    );
    assert_eq!(
        serde_json::to_string(&TeleopInputSource::SerialLeaderArm).unwrap(),
        r#""serial_leader_arm""#
    );
    assert_eq!(
        serde_json::to_string(&TeleopInputSource::SyntheticLeader).unwrap(),
        r#""synthetic_leader""#
    );

    // Profile smart defaults across real profiles.
    assert_eq!(
        default_teleop_input_for_profile("so101_follower", false, false),
        TeleopInputSource::SyntheticLeader
    );
    assert_eq!(
        default_teleop_input_for_profile("so101_follower", false, true),
        TeleopInputSource::SerialLeaderArm
    );
    assert_eq!(
        default_teleop_input_for_profile("so100", true, false),
        TeleopInputSource::SerialLeaderArm
    );
    assert_eq!(
        default_teleop_input_for_profile("unitree_g1_23dof_dex1", false, false),
        TeleopInputSource::PageSimulator
    );
    assert_eq!(
        default_teleop_input_for_profile("unitree_g1_23dof_dex1_real", true, false),
        TeleopInputSource::LiveTelevuer
    );
    assert_eq!(
        default_teleop_input_for_profile("adora_nano", false, false),
        TeleopInputSource::PageSimulator
    );

    // Serial leader validation reports WAIT_DEVICE honestly when missing.
    let err = validate_serial_leader_config(&SerialLeaderConfig {
        leader_port: if cfg!(windows) { "COM247" } else { "/dev/ttyACM247" }.into(),
        calibration_dir: String::new(),
        baud_rate: default_leader_baud_rate(),
    })
    .unwrap_err();
    assert!(err.contains("WAIT_DEVICE"), "got: {err}");
}

#[test]
fn s2_profile_input_defaults_and_v2_seed_roundtrip() {
    use crate::closed_loop::RobotProfileId;
    for (pid, expect_ok) in [
        ("unitree_g1_23dof_dex1", true),
        ("unitree_g1_23dof_dex1_real", true),
        ("rebot_b601_rs", true),
        ("dora_max", true),
        ("so101_follower", true),
        ("so101", true),
        ("so100", true),
        ("adora_nano", true),
        ("unknown_profile_xyz", false),
    ] {
        assert_eq!(
            RobotProfileId::from_profile_id(pid).is_some(),
            expect_ok,
            "profile {pid}"
        );
    }

    // Seed v2 creates SO-101 Nexus scene + task while keeping seed_version == 2.
    let dir = tempfile::tempdir().unwrap();
    let mut store = dorobot_studio_core::api::robotics::ResourceStore::default();
    assert!(dorobot_studio_core::api::robotics::migrate_and_seed_v2(&mut store, dir.path()));
    assert_eq!(store.seed_version, 2);
    assert!(store.scenes.contains_key("so101-nexus-tabletop@1"));
    assert_eq!(
        store.scenes["so101-nexus-tabletop@1"].simulator,
        dorobot_studio_core::api::robotics::SimulatorBackend::Nexus
    );
    assert!(store.tasks.contains_key("so101-nexus-cube-task@1"));
    assert_eq!(
        store.tasks["so101-nexus-cube-task@1"].scene.key(),
        "so101-nexus-tabletop@1"
    );
}

#[test]
fn v18_w1_stale_rearm_in_same_batch_blocked_by_newer_estop() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let mut svc = UnifiedOrchService::default();
    // Queue TriggerEstop first, then simulate a stale RearmAndReset arriving in the same worker cycle.
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(3), "initial estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    // Send RearmAndReset + TriggerEstop back-to-back without polling between them.
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let snap = wait_for(&mut svc, Duration::from_secs(3), "estop wins over stale rearm", |s| {
        s.arp_state == ArpState::Estopped
            && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });
    assert_eq!(snap.arp_state, ArpState::Estopped);
    svc.shutdown();
}

#[test]
fn v18_w1_disconnect_preserves_unconfirmed_estop() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);
    let ctrl_thread = thread::spawn(move || {
        ctrl_listener.set_nonblocking(true).unwrap();
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut req = [0u8; 4096];
            let Ok(n) = stream.read(&mut req) else { continue };
            let text = String::from_utf8_lossy(&req[..n]);
            let first = text.lines().next().unwrap_or("");
            let body = if first.contains("/capabilities") {
                json!({
                    "protocol_version": 1,
                    "backend_id": "mock-unconfirmed-disconnect",
                    "robot_id": "unitree_g1_23dof_dex1",
                    "joint_names": ["j0"],
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": true, "estop": true},
                    "data_port": data_port
                })
            } else if first.contains("/control") && text.contains("estop") {
                json!({
                    "version": 1, "phase": "running", "message": "relay stuck", "ack": 0,
                    "control_epoch": 1, "reset_id": 0, "sim_tick": 5,
                    "paused": false, "estop_latched": false, "recorded_frames": 0,
                    "saved_episodes": 0, "task_success": false
                })
            } else {
                json!({
                    "version": 1, "phase": "ready", "message": "ok", "ack": 0,
                    "control_epoch": 1, "reset_id": 0, "sim_tick": 5,
                    "paused": false, "estop_latched": false, "recorded_frames": 0,
                    "saved_episodes": 0, "task_success": false
                })
            };
            let b = body.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                b.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let stop_d = Arc::clone(&stop);
    let data_thread = thread::spawn(move || {
        data_listener.set_nonblocking(true).unwrap();
        while !stop_d.load(Ordering::Acquire) {
            if let Ok((_stream, _)) = data_listener.accept() {
                while !stop_d.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(20));
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    let mut svc = UnifiedOrchService::default();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: None,
        arp_token: None,
        zenoh_endpoint: None,
        robot_id: "g1-sim-02".into(),
    });
    wait_for(&mut svc, Duration::from_secs(3), "dsim connected", |s| s.dsim_connected);
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(3), "estop unconfirmed", |s| {
        s.arp_state == ArpState::Estopped && !s.stop_confirmed
    });
    svc.dispatch(UnifiedOrchIntent::Disconnect);
    let after = wait_for(&mut svc, Duration::from_secs(3), "disconnect keeps unconfirmed", |s| {
        !s.dsim_connected
    });
    assert!(!after.stop_confirmed, "Disconnect must never forge stop_confirmed=true");
    assert_eq!(after.arp_state, ArpState::Estopped, "Disconnect must keep ArpState::Estopped when unconfirmed");

    stop.store(true, Ordering::Release);
    svc.shutdown();
    let _ = ctrl_thread.join();
    let _ = data_thread.join();
}

#[test]
fn red_green_issue145_estop_blocks_connect_home_sequence_and_sim_vr_until_rearm() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "estop-gates".into(),
        steps: vec!["reach".into()],
        target_episodes: 1,
    });
    wait_for(&mut svc, Duration::from_secs(10), "loopback ready", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled
    });

    // 1. Local ArpState::Estopped blocks motion, sequence, reconnect, and survives Disconnect.
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let mut prev_trace = wait_for(&mut svc, Duration::from_secs(3), "local estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    })
    .step_trace
    .len();

    svc.dispatch(UnifiedOrchIntent::HomeRobot);
    prev_trace = wait_for(&mut svc, Duration::from_secs(3), "home blocked by local estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    })
    .step_trace
    .len();

    svc.dispatch(UnifiedOrchIntent::RunSkillSequence {
        name: "blocked".into(),
        steps: vec![UnifiedSequenceStep {
            skill_id: "h".into(),
            label: "home".into(),
            action_kind: "home".into(),
            simulation_stub: false,
            arguments: json!({}),
        }],
        timeout_sim_s: 5.0,
    });
    prev_trace = wait_for(&mut svc, Duration::from_secs(3), "seq blocked by local estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    })
    .step_trace
    .len();

    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(SimVrPose::default()));
    let _ = wait_for(&mut svc, Duration::from_secs(3), "pose blocked by local estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });

    // Tracking state change under E-STOP must keep SafetyState::Estopped.
    svc.dispatch(UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Ok));
    let tr_under_estop = wait_for(&mut svc, Duration::from_secs(3), "tracking keeps estopped safety", |s| {
        s.tracking_status.as_ref().is_some_and(|t| t.tracking_state == TrackingState::Ok)
    });
    assert_eq!(
        tr_under_estop.tracking_status.as_ref().map(|t| t.safety_state),
        Some(SafetyState::Estopped)
    );

    svc.dispatch(UnifiedOrchIntent::Disconnect);
    let after_disc = wait_for(&mut svc, Duration::from_secs(3), "disconnect keeps estop", |s| {
        !s.sim_loopback_active
    });
    assert_eq!(after_disc.arp_state, ArpState::Estopped, "Disconnect must preserve Estopped latch");
    prev_trace = after_disc.step_trace.len();

    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some("ws://127.0.0.1:1".into()),
        arp_token: Some("tok".into()),
        zenoh_endpoint: Some("tcp/127.0.0.1:1".into()),
        robot_id: "g1".into(),
    });
    prev_trace = wait_for(&mut svc, Duration::from_secs(3), "connect blocked after disconnect estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    })
    .step_trace
    .len();

    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "blocked-reconnect".into(),
        steps: vec!["reach".into()],
        target_episodes: 1,
    });
    let _ = wait_for(&mut svc, Duration::from_secs(3), "loopback blocked after disconnect estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });

    // Rearm clears local Estopped state.
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    prev_trace = wait_for(&mut svc, Duration::from_secs(3), "local rearm disconnected", |s| {
        s.arp_state == ArpState::Disconnected
    })
    .step_trace
    .len();

    // 2. Global host E-STOP latch blocks ConnectExternal, StartSimLoopback, HomeRobot, sequence, and pose.
    let _ = dorobot_studio_core::whole_body::trigger_host_estop("test_issue145");
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some("ws://127.0.0.1:1".into()),
        arp_token: Some("tok".into()),
        zenoh_endpoint: Some("tcp/127.0.0.1:1".into()),
        robot_id: "g1".into(),
    });
    prev_trace = wait_for(&mut svc, Duration::from_secs(3), "connect blocked by host estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    })
    .step_trace
    .len();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "blocked-host".into(),
        steps: vec!["reach".into()],
        target_episodes: 1,
    });
    prev_trace = wait_for(&mut svc, Duration::from_secs(3), "loopback blocked by host estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    })
    .step_trace
    .len();
    svc.dispatch(UnifiedOrchIntent::HomeRobot);
    prev_trace = wait_for(&mut svc, Duration::from_secs(3), "home blocked by host estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    })
    .step_trace
    .len();
    svc.dispatch(UnifiedOrchIntent::RunSkillSequence {
        name: "blocked-host".into(),
        steps: vec![UnifiedSequenceStep {
            skill_id: "h".into(),
            label: "home".into(),
            action_kind: "home".into(),
            simulation_stub: false,
            arguments: json!({}),
        }],
        timeout_sim_s: 5.0,
    });
    prev_trace = wait_for(&mut svc, Duration::from_secs(3), "seq blocked by host estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    })
    .step_trace
    .len();
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(SimVrPose::default()));
    let _ = wait_for(&mut svc, Duration::from_secs(3), "pose blocked by host estop", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });
    svc.shutdown();
}

#[derive(Clone)]
struct MockExternalArpHooks {
    publish_estop_on_stop_rpc: Arc<AtomicBool>,
    fail_heartbeat: Arc<AtomicBool>,
    fail_estop_vendor: Arc<AtomicBool>,
    fail_rearm_rpc: Arc<AtomicBool>,
    bump_host_estop_and_fail_stop_on_rearm: Arc<AtomicBool>,
    publish_idle_then_estop_on_rearm: Arc<AtomicBool>,
    publish_pre_idle_pre_estop_post_idle_on_rearm: Arc<AtomicBool>,
    publish_pre_idle_pre_estop_post_idle_post_estop_on_rearm: Arc<AtomicBool>,
    publish_undated_estop_during_rearm: Arc<AtomicBool>,
    rearm_entered_tx: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>,
    rearm_release_rx: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
    svc_rx_counter: Arc<Mutex<Option<Arc<std::sync::atomic::AtomicU64>>>>,
    mono_ns: Arc<std::sync::atomic::AtomicU64>,
}

impl Default for MockExternalArpHooks {
    fn default() -> Self {
        Self {
            publish_estop_on_stop_rpc: Arc::new(AtomicBool::new(false)),
            fail_heartbeat: Arc::new(AtomicBool::new(false)),
            fail_estop_vendor: Arc::new(AtomicBool::new(false)),
            fail_rearm_rpc: Arc::new(AtomicBool::new(false)),
            bump_host_estop_and_fail_stop_on_rearm: Arc::new(AtomicBool::new(false)),
            publish_idle_then_estop_on_rearm: Arc::new(AtomicBool::new(false)),
            publish_pre_idle_pre_estop_post_idle_on_rearm: Arc::new(AtomicBool::new(false)),
            publish_pre_idle_pre_estop_post_idle_post_estop_on_rearm: Arc::new(AtomicBool::new(false)),
            publish_undated_estop_during_rearm: Arc::new(AtomicBool::new(false)),
            rearm_entered_tx: Arc::new(Mutex::new(None)),
            rearm_release_rx: Arc::new(Mutex::new(None)),
            svc_rx_counter: Arc::new(Mutex::new(None)),
            mono_ns: Arc::new(std::sync::atomic::AtomicU64::new(1_000_000)),
        }
    }
}

fn wait_rx_counter(counter: &Option<Arc<std::sync::atomic::AtomicU64>>, target: u64) {
    if let Some(c) = counter {
        let deadline = Instant::now() + Duration::from_secs(2);
        while c.load(Ordering::Acquire) < target && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            c.load(Ordering::Acquire) >= target,
            "timed out waiting for robot_state_rx_counter >= {target}"
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_robot_state_custom(
    z_sess: &zenoh::Session,
    robot_id: &str,
    gate_state: &str,
    robot_state: &str,
    boot: &str,
    mono_ns: u64,
    stop_id: &str,
    stop_confirmed: bool,
    status_age_ms: u64,
) {
    use zenoh::Wait;
    let msg = json!({
        "stream": "robot.state",
        "schema": "robot.state.v1",
        "payload": {
            "gate_state": gate_state,
            "phase": "NONE",
            "robot_state": robot_state,
            "lease_holder": "",
            "robot": {
                "freeze": if stop_confirmed { "confirmed" } else { "unconfirmed" },
                "fault": null,
                "recoverable": false,
                "recover_prompt": null,
                "status_age_ms": status_age_ms,
                "stop_confirmed": stop_confirmed,
                "stop_request": stop_id,
                "sent": {
                    "boot": boot,
                    "mono_ns": mono_ns
                }
            }
        }
    });
    z_sess
        .put(format!("robot/{robot_id}/state"), msg.to_string())
        .wait()
        .unwrap();
}

fn publish_robot_state_undated(
    z_sess: &zenoh::Session,
    robot_id: &str,
    gate_state: &str,
    robot_state: &str,
    stop_id: &str,
    stop_confirmed: bool,
    status_age_ms: u64,
) {
    use zenoh::Wait;
    let msg = json!({
        "stream": "robot.state",
        "schema": "robot.state.v1",
        "payload": {
            "gate_state": gate_state,
            "phase": "NONE",
            "robot_state": robot_state,
            "lease_holder": "",
            "robot": {
                "freeze": if stop_confirmed { "confirmed" } else { "unconfirmed" },
                "fault": null,
                "recoverable": false,
                "recover_prompt": null,
                "status_age_ms": status_age_ms,
                "stop_confirmed": stop_confirmed,
                "stop_request": stop_id
            }
        }
    });
    z_sess
        .put(format!("robot/{robot_id}/state"), msg.to_string())
        .wait()
        .unwrap();
}

fn publish_robot_state_estop(
    z_sess: &zenoh::Session,
    robot_id: &str,
    boot: &str,
    mono_ns: u64,
    stop_id: &str,
    stop_confirmed: bool,
) {
    publish_robot_state_custom(
        z_sess,
        robot_id,
        "ESTOPPED",
        "ESTOPPED",
        boot,
        mono_ns,
        stop_id,
        stop_confirmed,
        5,
    );
}

fn spawn_mock_external_arp_zenoh(
    robot_id: &'static str,
) -> (
    String,
    String,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<String>>>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
    zenoh::Session,
) {
    let (ws_url, zenoh_ep, ops, vendor_verbs, stop, ws_thread, z_sess, _hooks) =
        spawn_mock_external_arp_zenoh_with_hooks(robot_id);
    (ws_url, zenoh_ep, ops, vendor_verbs, stop, ws_thread, z_sess)
}

fn spawn_mock_external_arp_zenoh_with_hooks(
    robot_id: &'static str,
) -> (
    String,
    String,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<String>>>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
    zenoh::Session,
    MockExternalArpHooks,
) {
    use zenoh::Wait;
    let hooks = MockExternalArpHooks::default();
    let probe_sock = TcpListener::bind("127.0.0.1:0").unwrap();
    let zenoh_port = probe_sock.local_addr().unwrap().port();
    drop(probe_sock);
    let zenoh_ep = format!("tcp/127.0.0.1:{zenoh_port}");
    let mut zcfg = zenoh::Config::default();
    zcfg.insert_json5("listen/endpoints", &format!(r#"["{zenoh_ep}"]"#)).unwrap();
    zcfg.insert_json5("scouting/multicast/enabled", "false").unwrap();
    let z_sess = zenoh::open(zcfg).wait().unwrap();
    let vendor_verbs = Arc::new(Mutex::new(Vec::<String>::new()));
    let vv_c = Arc::clone(&vendor_verbs);
    let fail_hb_c = Arc::clone(&hooks.fail_heartbeat);
    let fail_estop_c = Arc::clone(&hooks.fail_estop_vendor);
    let req_topic = format!("robot/{robot_id}/cmd/request");
    let resp_topic = format!("robot/{robot_id}/cmd/response");
    let _req_sub = z_sess
        .declare_subscriber(req_topic)
        .callback({
            let z_pub = z_sess.clone();
            move |sample| {
                let req: Value = serde_json::from_slice(&sample.payload().to_bytes()).unwrap_or(Value::Null);
                let verb = req["verb"].as_str().unwrap_or("");
                vv_c.lock().unwrap().push(verb.to_string());
                if verb == "robot.estop" && fail_estop_c.load(Ordering::Acquire) {
                    let _ = z_pub
                        .put(
                            &resp_topic,
                            json!({
                                "request_id": req["request_id"],
                                "ok": false,
                                "code": "ESTOP_UNCONFIRMED",
                                "msg": "estop failed"
                            })
                            .to_string(),
                        )
                        .wait();
                    return;
                }
                if verb == "robot.heartbeat" && fail_hb_c.load(Ordering::Acquire) {
                    let _ = z_pub
                        .put(
                            &resp_topic,
                            json!({
                                "request_id": req["request_id"],
                                "ok": false,
                                "code": "DEADMAN_EXPIRED",
                                "msg": "heartbeat lost"
                            })
                            .to_string(),
                        )
                        .wait();
                    return;
                }
                let data = match verb {
                    "robot.get_capabilities" => json!({
                        "model": "unitree_g1_23dof_dex1",
                        "robot": {
                            "joint_names": ["j0"],
                            "cameras": ["head"],
                            "teleop_modes": ["lowcmd_sim"],
                            "control_groups": [],
                            "reports_follow_phase": false
                        },
                        "commands": [
                            { "verb": "robot.teleop.enable" },
                            { "verb": "robot.teleop.disable" },
                            { "verb": "robot.reset" },
                            { "verb": "robot.estop" },
                            { "verb": "robot.heartbeat" },
                            { "verb": "robot.release_control" }
                        ]
                    }),
                    "robot.heartbeat" => json!({ "deadline_ms": 500 }),
                    _ => json!({}),
                };
                let _ = z_pub
                    .put(&resp_topic, json!({ "request_id": req["request_id"], "ok": true, "data": data }).to_string())
                    .wait();
            }
        })
        .wait()
        .unwrap();
    // Leak subscriber guard lifetime to z_sess shutdown (test-scoped helper) via background keepalive.
    let stop = Arc::new(AtomicBool::new(false));
    let ws_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let ops = Arc::new(Mutex::new(Vec::<String>::new()));
    let ops_c = Arc::clone(&ops);
    let stop_c = Arc::clone(&stop);
    let hooks_ws = hooks.clone();
    let z_ws = z_sess.clone();
    let ws_thread = thread::spawn(move || {
        let _keep_sub = _req_sub;
        let _ = ws_listener.set_nonblocking(true);
        let mut next_sess = 0u32;
        let epoch = Arc::new(std::sync::atomic::AtomicU64::new(1));
        while !stop_c.load(Ordering::Acquire) {
            let Ok((stream, _)) = ws_listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let ops_t = Arc::clone(&ops_c);
            let stop_t = Arc::clone(&stop_c);
            let epoch_t = Arc::clone(&epoch);
            let hooks_t = hooks_ws.clone();
            let z_t = z_ws.clone();
            next_sess += 1;
            let default_sid = format!("{robot_id}-lease-{next_sess}");
            thread::spawn(move || {
                let _ = stream.set_nonblocking(false);
                let Ok(mut ws) = tungstenite::accept(stream) else { return };
                let _ = ws.get_ref().set_read_timeout(Some(Duration::from_millis(25)));
                let mut claimed = false;
                while !stop_t.load(Ordering::Acquire) {
                    let msg = match ws.read() {
                        Ok(tungstenite::Message::Text(t)) => t,
                        Ok(tungstenite::Message::Ping(p)) => {
                            let _ = ws.send(tungstenite::Message::Pong(p));
                            continue;
                        }
                        Ok(tungstenite::Message::Close(_)) => break,
                        Ok(_) => continue,
                        Err(tungstenite::Error::Io(e))
                            if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                        Err(_) => break,
                    };
                    let Ok(req) = serde_json::from_str::<Value>(&msg) else { continue };
                    let call_id = req["call_id"].clone();
                    let op = req["operation"]["op"].as_str().unwrap_or("").to_string();
                    ops_t.lock().unwrap().push(op.clone());
                    let outcome = match op.as_str() {
                        "open_session" => json!({"status":"ok","value":{"session_id":default_sid,"claimed":false,"heartbeat_interval_ns":"500000000"}}),
                        "claim" => { claimed = true; json!({"status":"ok","value":{"session_id":req["operation"]["params"]["session_id"],"claimed":true,"heartbeat_interval_ns":"500000000"}}) }
                        "heartbeat" => json!({"status":"ok","value":{"released":!claimed,"session":{"claimed":claimed}}}),
                        "stop" => {
                            claimed = false;
                            if hooks_t.publish_estop_on_stop_rpc.load(Ordering::Acquire) {
                                let rx = hooks_t.svc_rx_counter.lock().unwrap().clone();
                                let before = rx.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
                                let ns = hooks_t.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
                                // Match real robot_gate/core.py:954-957: stop_request records call_id.
                                let sid = req["call_id"].as_str().unwrap_or("gw-stop");
                                publish_robot_state_estop(&z_t, robot_id, "mock-ext-boot", ns, sid, true);
                                wait_rx_counter(&rx, before + 1);
                            }
                            json!({"status":"ok","value":{"control_epoch":epoch_t.load(Ordering::SeqCst).to_string()}})
                        }
                        "rearm" => {
                            if let Some(tx) = hooks_t.rearm_entered_tx.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = hooks_t.rearm_release_rx.lock().unwrap().take() {
                                let _ = rx.recv_timeout(Duration::from_secs(5));
                            }
                            if hooks_t.fail_rearm_rpc.load(Ordering::Acquire) {
                                json!({"status":"error","code":"REARM_REJECTED","message":"mock rearm failure"})
                            } else {
                            let n = epoch_t.fetch_add(1, Ordering::SeqCst) + 1;
                            if hooks_t
                                .bump_host_estop_and_fail_stop_on_rearm
                                .swap(false, Ordering::AcqRel)
                            {
                                dorobot_studio_core::whole_body::trigger_host_estop(
                                    "mock_in_flight_rearm_estop",
                                );
                                hooks_t.fail_estop_vendor.store(true, Ordering::Release);
                            }
                            if hooks_t.publish_pre_idle_pre_estop_post_idle_on_rearm.load(Ordering::Acquire) {
                                let rx = hooks_t.svc_rx_counter.lock().unwrap().clone();
                                let before = rx.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
                                for (gs, rs, sid, conf) in [
                                    ("IDLE", "IDLE", "pre-idle", false),
                                    ("ESTOPPED", "ESTOPPED", "pre-estop", true),
                                    ("IDLE", "IDLE", "post-idle", false),
                                ] {
                                    let ns = hooks_t.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
                                    publish_robot_state_custom(&z_t, robot_id, gs, rs, "mock-ext-boot", ns, sid, conf, 5);
                                }
                                wait_rx_counter(&rx, before + 3);
                            } else if hooks_t.publish_pre_idle_pre_estop_post_idle_post_estop_on_rearm.load(Ordering::Acquire) {
                                let rx = hooks_t.svc_rx_counter.lock().unwrap().clone();
                                let before = rx.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
                                for (gs, rs, sid, conf) in [
                                    ("IDLE", "IDLE", "pre-idle", false),
                                    ("ESTOPPED", "ESTOPPED", "pre-estop", true),
                                    ("IDLE", "IDLE", "post-idle", false),
                                    ("ESTOPPED", "ESTOPPED", "post-estop", true),
                                ] {
                                    let ns = hooks_t.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
                                    publish_robot_state_custom(&z_t, robot_id, gs, rs, "mock-ext-boot", ns, sid, conf, 5);
                                }
                                wait_rx_counter(&rx, before + 4);
                            } else if hooks_t.publish_idle_then_estop_on_rearm.load(Ordering::Acquire) {
                                let rx = hooks_t.svc_rx_counter.lock().unwrap().clone();
                                let before = rx.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
                                let ns_idle = hooks_t.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
                                publish_robot_state_custom(
                                    &z_t,
                                    robot_id,
                                    "IDLE",
                                    "IDLE",
                                    "mock-ext-boot",
                                    ns_idle,
                                    "sticky-rearm-stop",
                                    false,
                                    5,
                                );
                                let ns_estop = hooks_t.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
                                publish_robot_state_estop(
                                    &z_t,
                                    robot_id,
                                    "mock-ext-boot",
                                    ns_estop,
                                    "sticky-rearm-stop",
                                    true,
                                );
                                wait_rx_counter(&rx, before + 2);
                            } else if hooks_t.publish_undated_estop_during_rearm.load(Ordering::Acquire) {
                                let rx = hooks_t.svc_rx_counter.lock().unwrap().clone();
                                let before = rx.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
                                for sid in ["undated-in-rpc-1", "undated-in-rpc-2"] {
                                    publish_robot_state_undated(
                                        &z_t,
                                        robot_id,
                                        "ESTOPPED",
                                        "ESTOPPED",
                                        sid,
                                        true,
                                        5,
                                    );
                                }
                                wait_rx_counter(&rx, before + 2);
                            }
                            json!({"status":"ok","value":{"control_epoch":n.to_string()}})
                            }
                        }
                        "release_session" => { claimed = false; json!({"status":"ok","value":{"released":true,"stop_handle":{"control_epoch":epoch_t.load(Ordering::SeqCst).to_string()}}}) }
                        _ => json!({"status":"ok","value":{}}),
                    };
                    let _ = ws.send(tungstenite::Message::Text(json!({"schema":"robot-exec/1","call_id":call_id,"outcome":outcome}).to_string()));
                }
            });
        }
    });
    (format!("ws://127.0.0.1:{ws_port}"), zenoh_ep, ops, vendor_verbs, stop, ws_thread, z_sess, hooks)
}

#[test]
fn red_green_issue145_connect_external_releases_previous_arp_lease_and_external_rearm_calls_backend() {
    use zenoh::Wait;
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess) = spawn_mock_external_arp_zenoh("g1-ext");

    let mut svc = UnifiedOrchService::new();
    // First external connection claims lease 1.
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url.clone()),
        arp_token: Some("tok-ext".into()),
        zenoh_endpoint: Some(zenoh_ep.clone()),
        robot_id: "g1-ext".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "ext 1 connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    // Second ConnectExternal MUST release the old lease before opening the new session.
    let ops_before_second = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-ext".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-ext".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "ext 2 connected", |s| {
        s.arp_state == ArpState::TeleopEnabled && ops.lock().unwrap().len() > ops_before_second + 1
    });
    let second_slice = ops.lock().unwrap()[ops_before_second..].to_vec();
    let rel_pos = second_slice.iter().position(|o| o == "release_session");
    let open_pos = second_slice.iter().position(|o| o == "open_session");
    assert!(
        matches!((rel_pos, open_pos), (Some(r), Some(o)) if r < o),
        "ConnectExternal must release old ARP lease before opening new lease: {second_slice:?}"
    );

    // Remote telemetry GateState::Estopped must persist across ticks until explicit rearm.
    let remote_estop_msg = json!({
        "stream": "robot.state",
        "schema": "robot.state.v1",
        "payload": {
            "gate_state": "ESTOPPED",
            "phase": "NONE",
            "robot_state": "ESTOPPED",
            "lease_holder": ""
        }
    });
    z_sess
        .put("robot/g1-ext/state", remote_estop_msg.to_string())
        .wait()
        .unwrap();
    let estop_snap = wait_for(&mut svc, Duration::from_secs(4), "remote telemetry estop", |s| {
        s.arp_state == ArpState::Estopped && !s.heartbeat_ok
    });
    assert_eq!(estop_snap.arp_state, ArpState::Estopped);
    thread::sleep(Duration::from_millis(250));
    svc.poll();
    {
        let shared = svc.shared_snapshot();
        let live = shared.read().unwrap();
        assert_eq!(live.arp_state, ArpState::Estopped, "remote E-STOP must persist across ticks");
        assert!(!live.heartbeat_ok);
    }

    // Host E-STOP latch MUST block rearming external physical ARP too (zero gateway rearm RPCs).
    let ops_before_host_block = ops.lock().unwrap().len();
    let _ = dorobot_studio_core::whole_body::trigger_host_estop("test_ext_rearm_block");
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(3), "ext rearm blocked by host estop", |s| {
        s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });
    assert!(
        !ops.lock().unwrap()[ops_before_host_block..].iter().any(|o| o == "rearm"),
        "must not send rearm RPC to external ARP while host E-STOP is latched"
    );
    assert!(
        validate_assembly_preflight(
            svc.state(),
            &crate::closed_loop::ClosedLoopState::default(),
            &dorobot_studio_core::api::robotics::RoboticsSnapshot::default(),
            &default_demo_sequence(),
            EnvironmentMode::Sim,
            ComputeTier::Edge5090,
        )
        .is_err(),
        "validate_assembly_preflight must reject under latched host E-STOP"
    );
    let _ = dorobot_studio_core::whole_body::clear_host_estop();

    // External ARP E-STOP -> RearmAndReset MUST send real backend "rearm" and stay Connected across ticks.
    let ops_before_rearm = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let rearmed = wait_for(&mut svc, Duration::from_secs(4), "ext rearmed connected", |s| {
        s.arp_state == ArpState::Connected
    });
    assert!(!rearmed.heartbeat_ok);
    thread::sleep(Duration::from_millis(200));
    svc.poll();
    assert_eq!(svc.shared_snapshot().read().unwrap().arp_state, ArpState::Connected);
    let rearm_slice = ops.lock().unwrap()[ops_before_rearm..].to_vec();
    assert!(
        rearm_slice.iter().any(|o| o == "rearm"),
        "external ARP RearmAndReset must invoke backend rearm: {rearm_slice:?}"
    );

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue145_api_state_never_exposes_pico4_token() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = UnifiedOrchService::new_for_test(tmp.path().join("tls_pico4"));
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "pico4-token-leak".into(),
        steps: vec!["reach".into()],
        target_episodes: 1,
    });
    let ready = wait_for(&mut svc, Duration::from_secs(10), "web vr ready", |s| {
        s.sim_loopback_active && s.web_vr_url.is_some()
    });
    let web_url = ready.web_vr_url.clone().unwrap();

    svc.dispatch(UnifiedOrchIntent::StartManagedPico4Server {
        lan_ip: Some("127.0.0.1".into()),
        port: 0,
        public_relay_url: None,
    });
    let pico_ready = wait_for(&mut svc, Duration::from_secs(6), "pico4 started", |s| {
        s.pico4_paired_full_url.is_some()
    });
    let full_url = pico_ready.pico4_paired_full_url.clone().unwrap();
    let secret_tok = full_url.split("token=").nth(1).unwrap().to_string();
    assert!(!secret_tok.is_empty());

    let (st, j) = http_json(&web_url, "GET", "/api/state", None);
    assert_eq!(st, 200);
    let pub_url = j["pico4_webxr_url"].as_str().unwrap_or("");
    assert!(!pub_url.contains("token="), "GET /api/state leaked token param: {pub_url}");
    assert!(!pub_url.contains(&secret_tok), "GET /api/state leaked secret token: {pub_url}");

    // Even if SetPico4WebXrEndpoint receives a URL containing ?%74oken=..., /api/state and step_trace strip it.
    svc.dispatch(UnifiedOrchIntent::SetPico4WebXrEndpoint {
        url: Some("https://user:pass@192.168.1.10:8012/?%74oken=secret123&ws=wss://192.168.1.10:8012".into()),
        headset_connected: true,
        client_label: Some("PICO".into()),
        start_gate: None,
        synced_home_seq: None,
        enforce_start_gate: None,
    });
    let updated = wait_for(&mut svc, Duration::from_secs(3), "endpoint updated", |s| {
        s.xr_headset_connected
    });
    assert!(
        updated.step_trace.iter().all(|l| !l.contains("secret123") && !l.contains("pass")),
        "step_trace leaked raw URL secret: {:?}",
        updated.step_trace
    );
    let (st2, j2) = http_json(&web_url, "GET", "/api/state", None);
    assert_eq!(st2, 200);
    let pub2 = j2["pico4_webxr_url"].as_str().unwrap_or("");
    assert!(!pub2.contains("secret123") && !pub2.contains("pass") && !pub2.contains("token="), "{pub2}");
    assert!(pub2.starts_with("https://192.168.1.10:8012/?ws="), "{pub2}");

    // validate_webxr_url must not echo raw invalid URL secret.
    let err = validate_webxr_url("http://evil.example/?token=supersecret").unwrap_err().to_string();
    assert!(!err.contains("supersecret"), "validation error echoed URL: {err}");

    // to_web_json sanitizes pico4_pairing_url and pico4_service.endpoint too.
    let mut dirty = UnifiedOrchSnapshot::default();
    dirty.pico4_pairing_url = Some("https://u:p@host:8012/?%54oken=leak1#frag".into());
    dirty.pico4_service.endpoint = Some("https://u:p@host:8012/?token=leak2".into());
    let wj = dirty.to_web_json();
    let wj_str = wj.to_string();
    assert!(!wj_str.contains("leak1") && !wj_str.contains("leak2") && !wj_str.contains("u:p"), "{wj_str}");
    assert_eq!(
        UnifiedOrchSnapshot::sanitize_public_pico4_url("not a valid url?token=leak3#sec"),
        "not a valid url"
    );

    svc.shutdown();
}

#[test]
fn red_green_issue145_loopback_to_external_arp_transition_cancels_sequence_and_stays_disarmed() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let (ws_url, zenoh_ep, _ops, vendor_verbs, stop, ws_thread, z_sess) = spawn_mock_external_arp_zenoh("g1-trans");

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::StartSimLoopback {
        output_root: tmp.path().to_path_buf(),
        task_title: "loopback-to-ext".into(),
        steps: vec!["reach".into()],
        target_episodes: 1,
    });
    wait_for(&mut svc, Duration::from_secs(10), "loopback ready", |s| {
        s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled
    });
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    wait_for(&mut svc, Duration::from_secs(3), "calibrated on loopback", |s| {
        s.vr_pose.calibrated
    });
    svc.dispatch(UnifiedOrchIntent::RunSkillSequence {
        name: "sim-seq".into(),
        steps: vec![
            UnifiedSequenceStep {
                skill_id: "stub".into(),
                label: "stub".into(),
                action_kind: "navigation_stub".into(),
                simulation_stub: true,
                arguments: json!({}),
            },
            UnifiedSequenceStep {
                skill_id: "home".into(),
                label: "home".into(),
                action_kind: "home".into(),
                simulation_stub: false,
                arguments: json!({}),
            },
        ],
        timeout_sim_s: 10.0,
    });

    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-trans".into(),
    });
    let ext = wait_for(&mut svc, Duration::from_secs(6), "switched to external ARP", |s| {
        !s.sim_loopback_active && s.arp_state == ArpState::TeleopEnabled && s.device_id == "g1-trans"
    });
    assert!(!ext.sim_loopback_active);
    assert!(!ext.vr_pose.calibrated, "ARP target switch must invalidate XR calibration");
    assert_eq!(
        ext.sequence_run.phase,
        SequenceRunPhase::Cancelled,
        "ARP target switch must cancel in-flight sim sequence"
    );
    thread::sleep(Duration::from_millis(120));
    let verbs = vendor_verbs.lock().unwrap().clone();
    assert!(
        verbs.iter().all(|v| v != "robot.reset" && !v.contains("stand_up")),
        "stale sim sequence must never send reset/stand_up to new external ARP: {verbs:?}"
    );

    // Direct VR pose streaming must be rejected on external ARP target.
    let mut active_pose = SimVrPose::default();
    active_pose.left_grip_held = true;
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(active_pose));
    wait_for(&mut svc, Duration::from_secs(3), "vr pose blocked on external arp", |s| {
        s.last_error_code.as_deref() == Some("E_CAPABILITY_UNSUPPORTED")
    });

    // E-STOP -> RearmAndReset must stay disarmed (Connected, heartbeat_ok=false).
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "ext estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let rearmed = wait_for(&mut svc, Duration::from_secs(4), "ext rearmed disarmed", |s| {
        s.arp_state == ArpState::Connected
    });
    assert!(!rearmed.heartbeat_ok);

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue145_a1_post_rearm_gateway_self_latch_same_stop_id_relatches() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-a1");

    let mut svc = UnifiedOrchService::new();
    let rx_a1 = Some(svc.robot_state_rx_counter());
    *hooks.svc_rx_counter.lock().unwrap() = rx_a1.clone();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url.clone()),
        arp_token: Some("tok-a1".into()),
        zenoh_endpoint: Some(zenoh_ep.clone()),
        robot_id: "g1-a1".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "a1 connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    // No-op RearmAndReset while NOT estopped must never swallow a queued remote E-STOP.
    let ns0 = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(&z_sess, "g1-a1", "mock-ext-boot", ns0, "queued-remote-a1", true);
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "a1 no-op rearm keeps remote estop", |s| {
        s.arp_state == ArpState::Estopped
    });
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "a1 cleared to connected", |s| {
        s.arp_state == ArpState::Connected
    });

    // Trigger Studio E-STOP first so snap.last_stop_id is populated (hits old last_rearmed_stop_id bug on 4ccd1df).
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let estop_snap = wait_for(&mut svc, Duration::from_secs(4), "a1 triggered estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    let stop_id = estop_snap.last_stop_id.clone().unwrap();
    let before_a1 = rx_a1.as_ref().unwrap().load(Ordering::Acquire);
    let ns1 = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(&z_sess, "g1-a1", "mock-ext-boot", ns1, &stop_id, true);
    wait_rx_counter(&rx_a1, before_a1 + 1);
    svc.poll();

    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "a1 rearmed connected", |s| {
        s.arp_state == ArpState::Connected
    });

    // Without any Connected/Idle frame in between, gateway self-latches with the SAME sticky stop_request.
    let ns2 = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(&z_sess, "g1-a1", "mock-ext-boot", ns2, &stop_id, true);
    wait_for(&mut svc, Duration::from_secs(4), "a1 re-latched same stop id", |s| {
        s.arp_state == ArpState::Estopped
    });

    svc.dispatch(UnifiedOrchIntent::HomeRobot);
    wait_for(&mut svc, Duration::from_secs(3), "a1 home blocked", |s| {
        s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });
    let prev_trace = svc.shared_snapshot().read().unwrap().step_trace.len();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-a1".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-a1".into(),
    });
    wait_for(&mut svc, Duration::from_secs(3), "a1 reconnect blocked", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });

    // In-RPC transition IDLE -> ESTOPPED during WS rearm must NOT be swallowed by drain_pre_rearm
    // and must abort RearmAndReset with E_ESTOP_LATCHED without incrementing home_seq.
    let ops_before_a1_rpc = ops.lock().unwrap().len();
    let home_seq_before_a1 = svc.shared_snapshot().read().unwrap().home_seq;
    hooks.publish_idle_then_estop_on_rearm.store(true, Ordering::Release);
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let post_rpc_state = wait_for(&mut svc, Duration::from_secs(4), "a1 in-rpc estop latched", |s| {
        ops.lock().unwrap()[ops_before_a1_rpc..].iter().any(|o| o == "rearm")
            && s.arp_state == ArpState::Estopped
            && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
            && s.status.contains("re-latched")
    });
    assert_eq!(post_rpc_state.arp_state, ArpState::Estopped);
    assert_eq!(post_rpc_state.home_seq, home_seq_before_a1);
    hooks.publish_idle_then_estop_on_rearm.store(false, Ordering::Release);

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue145_a2_robot_still_estopped_after_rearm_same_stop_id_relatches() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, _ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-a2");

    let mut svc = UnifiedOrchService::new();
    let rx_a2 = Some(svc.robot_state_rx_counter());
    *hooks.svc_rx_counter.lock().unwrap() = rx_a2.clone();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-a2".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-a2".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "a2 connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let estop_snap = wait_for(&mut svc, Duration::from_secs(4), "a2 triggered estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    let stop_id = estop_snap.last_stop_id.clone().unwrap();

    let before_a2 = rx_a2.as_ref().unwrap().load(Ordering::Acquire);
    let ns1 = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(&z_sess, "g1-a2", "mock-ext-boot", ns1, &stop_id, true);
    wait_rx_counter(&rx_a2, before_a2 + 1);
    svc.poll();

    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "a2 rearmed connected", |s| {
        s.arp_state == ArpState::Connected
    });

    // Robot remains physically ESTOPPED and keeps reporting the exact same stop_id periodically.
    for _ in 0..2 {
        let ns_p = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
        publish_robot_state_estop(&z_sess, "g1-a2", "mock-ext-boot", ns_p, &stop_id, true);
        thread::sleep(Duration::from_millis(15));
    }
    wait_for(&mut svc, Duration::from_secs(4), "a2 relatched on persistent estop", |s| {
        s.arp_state == ArpState::Estopped
    });

    // Also verify robot-only ESTOPPED (gate_state=IDLE, robot_state=ESTOPPED, fresh status_age_ms=5) re-latches.
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "a2 rearmed connected 2", |s| {
        s.arp_state == ArpState::Connected
    });
    let ns_ro = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_custom(
        &z_sess,
        "g1-a2",
        "IDLE",
        "ESTOPPED",
        "mock-ext-boot",
        ns_ro,
        &stop_id,
        true,
        5,
    );
    wait_for(&mut svc, Duration::from_secs(4), "a2 relatched on robot-only estopped", |s| {
        s.arp_state == ArpState::Estopped
    });

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue150_heartbeat_failure_racing_with_rearm_never_noops_or_skips_unconfirmed() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-150-race");

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-150-race".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-150-race".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "150-race connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    // Fail vendor heartbeat AND vendor estop, then immediately dispatch RearmAndReset before ticks
    // observe the transition: must NEVER no-op to Connected or skip E_STOP_UNCONFIRMED.
    hooks.fail_estop_vendor.store(true, Ordering::Release);
    hooks.fail_heartbeat.store(true, Ordering::Release);
    let ops_before = ops.lock().unwrap().len();
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(60));
        svc.dispatch(UnifiedOrchIntent::RearmAndReset);
        let snap = svc.shared_snapshot().read().unwrap().clone();
        if snap.arp_state == ArpState::Estopped {
            break;
        }
    }
    let race_snap = wait_for(&mut svc, Duration::from_secs(4), "150-race unconfirmed estop", |s| {
        s.arp_state == ArpState::Estopped && !s.stop_confirmed
    });
    assert_eq!(race_snap.last_error_code.as_deref(), Some("E_STOP_UNCONFIRMED"));
    assert!(
        !ops.lock().unwrap()[ops_before..].iter().any(|o| o == "rearm"),
        "racing RearmAndReset must not send gateway rearm during unconfirmed heartbeat-loss stop"
    );
    hooks.fail_estop_vendor.store(false, Ordering::Release);
    hooks.fail_heartbeat.store(false, Ordering::Release);

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue150_in_rpc_pre_idle_pre_estop_post_idle_does_not_false_latch() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-150-m");

    let mut svc = UnifiedOrchService::new();
    *hooks.svc_rx_counter.lock().unwrap() = Some(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-150-m".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-150-m".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "150-m connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "150-m estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });

    // [IDLE(pre), ESTOPPED(pre), IDLE(post)] in RPC window must NOT falsely latch Connected.
    hooks
        .publish_pre_idle_pre_estop_post_idle_on_rearm
        .store(true, Ordering::Release);
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "150-m rearmed clean", |s| {
        s.arp_state == ArpState::Connected && s.last_error_code.is_none()
    });
    thread::sleep(Duration::from_millis(200));
    svc.poll();
    assert_eq!(svc.shared_snapshot().read().unwrap().arp_state, ArpState::Connected);
    hooks
        .publish_pre_idle_pre_estop_post_idle_on_rearm
        .store(false, Ordering::Release);

    // [IDLE(pre), ESTOPPED(pre), IDLE(post), ESTOPPED(post)] MUST latch Estopped and abort rearm
    // with E_ESTOP_LATCHED without publishing success status or incrementing home_seq.
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "150-m estop 2", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    let ops_before_post = ops.lock().unwrap().len();
    let home_seq_before = svc.shared_snapshot().read().unwrap().home_seq;
    hooks
        .publish_pre_idle_pre_estop_post_idle_post_estop_on_rearm
        .store(true, Ordering::Release);
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let post = wait_for(&mut svc, Duration::from_secs(4), "150-m trailing estop latches", |s| {
        ops.lock().unwrap()[ops_before_post..].iter().any(|o| o == "rearm")
            && s.arp_state == ArpState::Estopped
            && s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
            && s.status.contains("re-latched")
    });
    assert_eq!(post.arp_state, ArpState::Estopped);
    assert_eq!(post.home_seq, home_seq_before);
    hooks
        .publish_pre_idle_pre_estop_post_idle_post_estop_on_rearm
        .store(false, Ordering::Release);

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue150_post_reply_late_estop_remote_fail_closed_and_retry_recovers() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, _ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-150-r");

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-150-r".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-150-r".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "150-r connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let stop_snap = wait_for(&mut svc, Duration::from_secs(4), "150-r estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    let stop_id = stop_snap.last_stop_id.clone().unwrap();

    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "150-r rearmed", |s| {
        s.arp_state == ArpState::Connected
    });

    // Late remote ESTOPPED arriving after WS reply conservatively re-latches fail-closed.
    let ns_late = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(&z_sess, "g1-150-r", "mock-ext-boot", ns_late, &stop_id, true);
    let relatched = wait_for(&mut svc, Duration::from_secs(4), "150-r remote fail closed", |s| {
        s.arp_state == ArpState::Estopped
    });
    assert!(relatched.stop_confirmed, "stop_confirmed must remain true so retry recovers");

    // Retrying RearmAndReset recovers cleanly to Connected.
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "150-r retry recovered", |s| {
        s.arp_state == ArpState::Connected
    });

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue150_robot_only_silent_driver_estop_consistent_fail_closed() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, _ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-150-ro");

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-150-ro".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-150-ro".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "150-ro connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    // Remote silent-driver robot-only ESTOPPED latches fail-closed.
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "150-ro estop 1", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "150-ro rearmed 1", |s| {
        s.arp_state == ArpState::Connected
    });
    let ns_ro = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_custom(
        &z_sess,
        "g1-150-ro",
        "IDLE",
        "ESTOPPED",
        "mock-ext-boot",
        ns_ro,
        "ro-silent-remote",
        true,
        5_000,
    );
    wait_for(&mut svc, Duration::from_secs(4), "150-ro remote silent latched", |s| {
        s.arp_state == ArpState::Estopped
    });

    // Same-host Linux silent-driver robot-only ESTOPPED also latches fail-closed consistently.
    if let Some(here) = dorobot_studio_core::robot_state::host_boot_id() {
        svc.dispatch(UnifiedOrchIntent::RearmAndReset);
        wait_for(&mut svc, Duration::from_secs(4), "150-ro rearmed 2", |s| {
            s.arp_state == ArpState::Connected
        });
        thread::sleep(Duration::from_millis(20));
        let now_ns = dorobot_studio_core::guided_session::monotonic_ns().unwrap();
        publish_robot_state_custom(
            &z_sess,
            "g1-150-ro",
            "IDLE",
            "ESTOPPED",
            here,
            now_ns,
            "ro-silent-local",
            true,
            5_000,
        );
        wait_for(&mut svc, Duration::from_secs(4), "150-ro same-host silent latched", |s| {
            s.arp_state == ArpState::Estopped
        });
    }

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue150_same_host_integration_late_pre_rearm_ignored_and_post_rearm_latches() {
    let Some(here) = dorobot_studio_core::robot_state::host_boot_id() else {
        // Non-Linux platforms lack /proc/sys/kernel/random/boot_id; covered on Linux CI & WSL2.
        return;
    };
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, _ops, _vv, stop, ws_thread, z_sess, _hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-150-local");

    let mut svc = UnifiedOrchService::new();
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-150-local".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-150-local".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "150-local connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let stop_snap = wait_for(&mut svc, Duration::from_secs(4), "150-local estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    let stop_id = stop_snap.last_stop_id.clone().unwrap();

    // Capture pre-rearm CLOCK_MONOTONIC before RearmAndReset; publish AFTER WS reply returns.
    let pre_ns = dorobot_studio_core::guided_session::monotonic_ns().unwrap();
    thread::sleep(Duration::from_millis(15));

    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(4), "150-local rearmed", |s| {
        s.arp_state == ArpState::Connected
    });

    publish_robot_state_estop(&z_sess, "g1-150-local", here, pre_ns, &stop_id, true);
    thread::sleep(Duration::from_millis(200));
    svc.poll();
    assert_eq!(
        svc.shared_snapshot().read().unwrap().arp_state,
        ArpState::Connected,
        "same-host late pre-rearm ESTOPPED arriving after WS reply must be ignored"
    );

    // Post-rearm frame with the SAME sticky stop_id MUST latch immediately.
    let post_ns = dorobot_studio_core::guided_session::monotonic_ns().unwrap();
    publish_robot_state_estop(&z_sess, "g1-150-local", here, post_ns, &stop_id, true);
    wait_for(&mut svc, Duration::from_secs(4), "150-local post-rearm latched", |s| {
        s.arp_state == ArpState::Estopped
    });

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue145_b1_remote_estop_with_buffered_rpc_frames_rearms_cleanly() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-b1");
    hooks.publish_estop_on_stop_rpc.store(true, Ordering::Release);

    let mut svc = UnifiedOrchService::new();
    *hooks.svc_rx_counter.lock().unwrap() = Some(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-b1".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-b1".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "b1 connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    let ns1 = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(&z_sess, "g1-b1", "mock-ext-boot", ns1, "remote-stop-b1", true);
    wait_for(&mut svc, Duration::from_secs(4), "b1 remote estop latched", |s| {
        s.arp_state == ArpState::Estopped
    });

    let ops_before = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let rearmed = wait_for(&mut svc, Duration::from_secs(4), "b1 rearmed connected", |s| {
        s.arp_state == ArpState::Connected
    });
    assert!(!rearmed.heartbeat_ok);
    thread::sleep(Duration::from_millis(200));
    svc.poll();
    assert_eq!(
        svc.shared_snapshot().read().unwrap().arp_state,
        ArpState::Connected,
        "remote E-STOP + rearm_disarmed internal stop RPC must not re-latch Connected"
    );
    let slice = ops.lock().unwrap()[ops_before..].to_vec();
    let stop_count = slice.iter().filter(|o| o.as_str() == "stop").count();
    let rearm_count = slice.iter().filter(|o| o.as_str() == "rearm").count();
    assert_eq!(stop_count, 1, "expected exactly 1 stop during rearm: {slice:?}");
    assert_eq!(rearm_count, 1, "expected exactly 1 rearm RPC: {slice:?}");

    // A subsequent fresh remote E-STOP must still latch Estopped immediately.
    let ns2 = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(&z_sess, "g1-b1", "mock-ext-boot", ns2, "remote-stop-b1-next", true);
    wait_for(&mut svc, Duration::from_secs(4), "b1 fresh remote estop latches", |s| {
        s.arp_state == ArpState::Estopped
    });

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_issue145_b2_heartbeat_loss_estop_rearms_cleanly() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-b2");
    hooks.publish_estop_on_stop_rpc.store(true, Ordering::Release);

    let mut svc = UnifiedOrchService::new();
    *hooks.svc_rx_counter.lock().unwrap() = Some(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url.clone()),
        arp_token: Some("tok-b2".into()),
        zenoh_endpoint: Some(zenoh_ep.clone()),
        robot_id: "g1-b2".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "b2 connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    // Fail vendor heartbeats so ArpWsClient's real heartbeat thread trips maintain_lease -> emergency_stop.
    hooks.fail_heartbeat.store(true, Ordering::Release);
    let latched = wait_for(&mut svc, Duration::from_secs(6), "b2 heartbeat loss estop", |s| {
        s.arp_state == ArpState::Estopped
    });
    assert!(latched.stop_confirmed, "confirmed stop RPC should set stop_confirmed=true");
    assert!(!latched.vr_pose.calibrated);
    assert!(!latched.vr_pose.left_grip_held && !latched.vr_pose.right_grip_held);
    hooks.fail_heartbeat.store(false, Ordering::Release);

    let ops_before = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let rearmed = wait_for(&mut svc, Duration::from_secs(4), "b2 rearmed connected", |s| {
        s.arp_state == ArpState::Connected
    });
    assert!(!rearmed.heartbeat_ok);
    thread::sleep(Duration::from_millis(200));
    svc.poll();
    assert_eq!(
        svc.shared_snapshot().read().unwrap().arp_state,
        ArpState::Connected,
        "heartbeat-loss stop id must not falsely re-latch after rearm"
    );
    let slice = ops.lock().unwrap()[ops_before..].to_vec();
    assert!(
        slice.iter().any(|o| o.as_str() == "rearm"),
        "expected backend rearm RPC after heartbeat loss: {slice:?}"
    );

    // Unconfirmed emergency_stop during heartbeat loss MUST set stop_confirmed=false and block rearm.
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-b2".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-b2".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "b2 reconnected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });
    hooks.fail_estop_vendor.store(true, Ordering::Release);
    hooks.fail_heartbeat.store(true, Ordering::Release);
    let unconf = wait_for(&mut svc, Duration::from_secs(6), "b2 unconfirmed heartbeat loss", |s| {
        s.arp_state == ArpState::Estopped && !s.stop_confirmed
    });
    assert_eq!(unconf.last_error_code.as_deref(), Some("E_STOP_UNCONFIRMED"));
    let prev_trace = unconf.step_trace.len();
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    wait_for(&mut svc, Duration::from_secs(3), "b2 rearm blocked when unconfirmed", |s| {
        s.step_trace.len() > prev_trace && s.last_error_code.as_deref() == Some("E_STOP_UNCONFIRMED")
    });
    hooks.fail_estop_vendor.store(false, Ordering::Release);
    hooks.fail_heartbeat.store(false, Ordering::Release);

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_pr151_undated_gate_rearms_cleanly_and_relatches_on_post_rpc_estop() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, _ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-151-undated");
    hooks
        .publish_undated_estop_during_rearm
        .store(true, Ordering::Release);

    let mut svc = UnifiedOrchService::new();
    *hooks.svc_rx_counter.lock().unwrap() = Some(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-151-undated".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-151-undated".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "151-undated connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "151-undated estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });

    // Non-RNC/1 gate omits `sent` and emits ESTOPPED while `_rearm` waits for driver ack.
    svc.dispatch(UnifiedOrchIntent::RearmAndReset);
    let rearmed = wait_for(&mut svc, Duration::from_secs(4), "151-undated rearmed", |s| {
        s.arp_state == ArpState::Connected
    });
    assert_ne!(rearmed.last_error_code.as_deref(), Some("E_ESTOP_LATCHED"));

    // Post-RPC undated ESTOPPED must immediately re-latch fail-closed against rearm_fence.
    publish_robot_state_undated(
        &z_sess,
        "g1-151-undated",
        "ESTOPPED",
        "ESTOPPED",
        "undated-post-rpc",
        true,
        5,
    );
    wait_for(
        &mut svc,
        Duration::from_secs(4),
        "151-undated post-rpc relatch",
        |s| s.arp_state == ArpState::Estopped,
    );

    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_pr142_rearm_with_host_epoch_holds_latch_until_backend_ack() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-142-epoch");
    let mut svc = UnifiedOrchService::new();
    hooks
        .svc_rx_counter
        .lock()
        .unwrap()
        .replace(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-142".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-142-epoch".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "142-epoch connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    // 1. Trigger E-STOP while vendor stop is unconfirmed: RearmWithHostEpoch must keep host latch.
    hooks.fail_estop_vendor.store(true, Ordering::Release);
    let e1 = dorobot_studio_core::whole_body::trigger_host_estop("test_142_unconf");
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "142-epoch unconf estop", |s| {
        s.arp_state == ArpState::Estopped && !s.stop_confirmed
    });
    let ops_before_unconf = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 });
    wait_for(&mut svc, Duration::from_secs(4), "142-epoch unconf reject", |s| {
        s.last_error_code.as_deref() == Some("E_STOP_UNCONFIRMED")
    });
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());
    assert!(!ops.lock().unwrap()[ops_before_unconf..].iter().any(|o| o == "rearm"));

    // 2. Confirm stop, then bump host epoch: stale expected_epoch must be refused without rearm.
    hooks.fail_estop_vendor.store(false, Ordering::Release);
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "142-epoch confirmed estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    let e2 = dorobot_studio_core::whole_body::trigger_host_estop("test_142_newer_epoch");
    let ops_before_stale = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 });
    wait_for(&mut svc, Duration::from_secs(4), "142-epoch stale reject", |s| {
        s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
    });
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());
    assert!(!ops.lock().unwrap()[ops_before_stale..].iter().any(|o| o == "rearm"));

    // 3. Matching expected_epoch succeeds on backend AND atomically clears host latch.
    let ops_before_ok = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e2 });
    let rearmed = wait_for(&mut svc, Duration::from_secs(4), "142-epoch rearmed", |s| {
        s.arp_state == ArpState::Connected
    });
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
    assert_ne!(rearmed.last_error_code.as_deref(), Some("E_ESTOP_LATCHED"));
    assert!(ops.lock().unwrap()[ops_before_ok..].iter().any(|o| o == "rearm"));

    dorobot_studio_core::whole_body::clear_host_estop();
    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_pr142_rearm_abort_on_in_flight_estop_and_backend_rearm_failure() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-142-abort");
    let mut svc = UnifiedOrchService::new();
    hooks
        .svc_rx_counter
        .lock()
        .unwrap()
        .replace(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-142-abort".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-142-abort".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "142-abort connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    // Confirmed E-STOP establishes epoch e1 and stop_id_1.
    let e1 = dorobot_studio_core::whole_body::trigger_host_estop("test_142_abort_init");
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let s1 = wait_for(&mut svc, Duration::from_secs(4), "142-abort estop 1", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    let stop_id_1 = s1.last_stop_id.clone().expect("expected stop_id_1");

    // Case A: backend rearm RPC failure keeps host latch SET and ARP Estopped.
    hooks.fail_rearm_rpc.store(true, Ordering::Release);
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 });
    wait_for(&mut svc, Duration::from_secs(4), "142-abort rearm fail", |s| {
        s.arp_state == ArpState::Estopped && s.last_error_code.is_some()
    });
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());
    hooks.fail_rearm_rpc.store(false, Ordering::Release);

    // Case B: newer host E-STOP fires during in-flight rearm RPC AND follow-up operator_stop
    // fails -> MUST generate a new stop_id, set stop_confirmed=false, return E_STOP_UNCONFIRMED,
    // and block a subsequent Resume even when expected_epoch matches the new epoch e2.
    hooks
        .bump_host_estop_and_fail_stop_on_rearm
        .store(true, Ordering::Release);
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 });
    let s_abort = wait_for(&mut svc, Duration::from_secs(4), "142-abort in-flight estop", |s| {
        s.arp_state == ArpState::Estopped
            && s.last_error_code.as_deref() == Some("E_STOP_UNCONFIRMED")
    });
    assert!(!s_abort.stop_confirmed, "abort path must clear stop_confirmed when stop fails");
    assert_ne!(
        s_abort.last_stop_id.as_deref(),
        Some(stop_id_1.as_str()),
        "abort path must record a fresh stop_id"
    );
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());
    let e2 = dorobot_studio_core::whole_body::host_estop_epoch();
    assert!(e2 > e1, "expected host epoch bump: e1={e1}, e2={e2}");

    let ops_before_blocked = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e2 });
    wait_for(
        &mut svc,
        Duration::from_secs(4),
        "142-abort resume blocked while unconfirmed",
        |s| s.last_error_code.as_deref() == Some("E_STOP_UNCONFIRMED"),
    );
    assert!(
        !ops.lock().unwrap()[ops_before_blocked..]
            .iter()
            .any(|o| o == "rearm"),
        "must not send gateway rearm while stop_confirmed is false"
    );
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());

    // Once vendor stop succeeds and confirms, matching epoch e2 completes rearm cleanly.
    hooks.fail_estop_vendor.store(false, Ordering::Release);
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "142-abort confirmed stop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e2 });
    wait_for(&mut svc, Duration::from_secs(4), "142-abort rearm ok", |s| {
        s.arp_state == ArpState::Connected
    });
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());

    dorobot_studio_core::whole_body::clear_host_estop();
    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_pr142_fu_external_arp_non_estopped_resets_calibration_and_blocks_active_teleop() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-142-noop");
    let mut svc = UnifiedOrchService::new();
    hooks
        .svc_rx_counter
        .lock()
        .unwrap()
        .replace(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-142-noop".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-142-noop".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "ext teleop enabled", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });

    // Case 1: External ARP is actively TeleopEnabled while host latch is active ->
    // RearmWithHostEpoch MUST refuse clearing host latch and MUST trigger backend stop!
    let e1 = dorobot_studio_core::whole_body::trigger_host_estop("ext_active_teleop_latch");
    let ops_before = ops.lock().unwrap().len();
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 });
    wait_for(
        &mut svc,
        Duration::from_secs(4),
        "ext active teleop refused",
        |s| {
            s.last_error_code.as_deref() == Some("E_ESTOP_LATCHED")
                || s.arp_state == ArpState::Estopped
        },
    );
    assert!(
        dorobot_studio_core::whole_body::is_host_estop_latched(),
        "must not clear host latch while external ARP is actively TeleopEnabled"
    );
    assert!(
        ops.lock().unwrap()[ops_before..]
            .iter()
            .any(|o| o.contains("stop")),
        "expected backend emergency stop when refusing non-estopped active teleop rearm, ops={:?}",
        &ops.lock().unwrap()[ops_before..]
    );

    // Case 2: Rearm into disarmed Connected, then trigger host latch e2 and call RearmWithHostEpoch
    // (hits skipped_noop_external branch) -> resets XR calibration/grip and clears e2 atomically.
    wait_for(&mut svc, Duration::from_secs(4), "ext stop confirmed", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 });
    wait_for(&mut svc, Duration::from_secs(4), "ext connected disarmed", |s| {
        s.arp_state == ArpState::Connected && !dorobot_studio_core::whole_body::is_host_estop_latched()
    });
    // Re-calibrate and hold grip BEFORE triggering e2 so we genuinely prove skipped_noop_external resets them.
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    let mut held_pose = SimVrPose::default();
    held_pose.tracking_state = TrackingState::Ok;
    held_pose.calibrated = true;
    held_pose.left_grip_held = true;
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(held_pose));
    let pre_e2 = wait_for(&mut svc, Duration::from_secs(2), "pre-e2 calibrated", |s| {
        s.vr_pose.calibrated && s.vr_pose.left_grip_held
    });
    assert!(pre_e2.vr_pose.calibrated);
    assert!(pre_e2.vr_pose.left_grip_held);
    let e2 = dorobot_studio_core::whole_body::trigger_host_estop("ext_connected_latch");
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e2 });
    let s2 = wait_for(&mut svc, Duration::from_secs(4), "ext connected rearm", |s| {
        !dorobot_studio_core::whole_body::is_host_estop_latched() && !s.vr_pose.calibrated
    });
    assert!(!s2.vr_pose.calibrated);
    assert!(!s2.vr_pose.left_grip_held);

    // Case 3: RearmAndReset (without host latch) detects a concurrent E-STOP dispatched
    // WHILE a real WebSocket "rearm" RPC is in flight -> fails closed with E_ESTOP_LATCHED,
    // updates rearm_seq/last_rearm_error, and sends follow-up stop RPC to the gateway.
    dorobot_studio_core::whole_body::clear_host_estop();
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "ext estop before rpc rearm", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    *hooks.rearm_entered_tx.lock().unwrap() = Some(entered_tx);
    *hooks.rearm_release_rx.lock().unwrap() = Some(release_rx);
    let seq_before = svc.state().rearm_seq;
    let ops_before_rpc = ops.lock().unwrap().len();
    let reply_rx = svc.dispatch_with_reply(UnifiedOrchIntent::RearmAndReset);
    entered_rx
        .recv_timeout(Duration::from_secs(4))
        .expect("rearm RPC must enter mock gateway");
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    let _ = release_tx.send(());
    let rpc_res = reply_rx
        .recv_timeout(Duration::from_secs(4))
        .expect("rearm reply must arrive");
    assert!(
        matches!(rpc_res, Err(UnifiedOrchError::EstopLatched)),
        "RearmAndReset must fail closed when TriggerEstop arrives during real rearm RPC, got: {rpc_res:?}"
    );
    let after_rpc = wait_for(&mut svc, Duration::from_secs(4), "post-rpc estop latched", |s| {
        s.rearm_seq > seq_before && s.arp_state == ArpState::Estopped
    });
    assert!(
        after_rpc
            .last_rearm_error
            .as_deref()
            .is_some_and(|e| e.contains("E_ESTOP_LATCHED")),
        "expected last_rearm_error to record E_ESTOP_LATCHED, got: {:?}",
        after_rpc.last_rearm_error
    );
    assert!(
        ops.lock().unwrap()[ops_before_rpc..]
            .iter()
            .any(|o| o.contains("stop")),
        "expected follow-up stop RPC after in-flight rearm abort, ops={:?}",
        &ops.lock().unwrap()[ops_before_rpc..]
    );

    dorobot_studio_core::whole_body::clear_host_estop();
    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_pr156_external_arp_noop_abort_paths() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ws_url, zenoh_ep, ops, _vv, stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("g1-156-noop-abort");
    let mut svc = UnifiedOrchService::new();
    hooks
        .svc_rx_counter
        .lock()
        .unwrap()
        .replace(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: None,
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-156-noop".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "g1-156-noop-abort".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "noop connected", |s| {
        s.arp_state == ArpState::TeleopEnabled
    });
    // Move into disarmed Connected state so subsequent rearm enters `skipped_noop_external`.
    let e0 = dorobot_studio_core::whole_body::trigger_host_estop("noop_init");
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "noop init estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed
    });
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e0 });
    wait_for(&mut svc, Duration::from_secs(4), "noop disarmed", |s| {
        s.arp_state == ArpState::Connected && !dorobot_studio_core::whole_body::is_host_estop_latched()
    });

    // (a) Concurrent estop_pending inside skipped_noop_external clears calibration/grip, stops,
    // returns EstopLatched, and preserves the host latch.
    svc.dispatch(UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr));
    let mut pose = SimVrPose::default();
    pose.tracking_state = TrackingState::Ok;
    pose.calibrated = true;
    pose.left_grip_held = true;
    svc.dispatch(UnifiedOrchIntent::SimVrUpdatePose(pose));
    wait_for(&mut svc, Duration::from_secs(2), "noop calibrated", |s| {
        s.vr_pose.calibrated && s.vr_pose.left_grip_held
    });
    let estop_flag = svc.estop_pending_flag();
    svc.set_noop_external_hook(Some(Arc::new(move || {
        estop_flag.store(true, Ordering::SeqCst);
    })));
    let e1 = dorobot_studio_core::whole_body::trigger_host_estop("noop_concurrent_pending");
    let ops_before_a = ops.lock().unwrap().len();
    let res_a = svc
        .dispatch_with_reply(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 })
        .recv_timeout(Duration::from_secs(4))
        .expect("noop reply a");
    svc.set_noop_external_hook(None);
    assert!(matches!(res_a, Err(UnifiedOrchError::EstopLatched)), "got: {res_a:?}");
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());
    let snap_a = wait_for(&mut svc, Duration::from_secs(4), "noop estop a", |s| {
        s.arp_state == ArpState::Estopped
    });
    assert!(!snap_a.vr_pose.calibrated);
    assert!(!snap_a.vr_pose.left_grip_held);
    assert!(ops.lock().unwrap()[ops_before_a..].iter().any(|o| o.contains("stop")));

    // Clear back into disarmed Connected for case (b).
    svc.estop_pending_flag().store(false, Ordering::SeqCst);
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 });
    wait_for(&mut svc, Duration::from_secs(4), "noop disarmed b", |s| {
        s.arp_state == ArpState::Connected && !dorobot_studio_core::whole_body::is_host_estop_latched()
    });

    // (b) Queued remote ESTOPPED frame drained inside skipped_noop_external aborts with EstopLatched.
    let z_pub = z_sess.clone();
    let rx_cnt = hooks.svc_rx_counter.lock().unwrap().clone();
    let mono = Arc::clone(&hooks.mono_ns);
    svc.set_noop_external_hook(Some(Arc::new(move || {
        let before = rx_cnt.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
        let ns = mono.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
        publish_robot_state_estop(&z_pub, "g1-156-noop-abort", "mock-ext-boot", ns, "noop-remote-estop", true);
        wait_rx_counter(&rx_cnt, before + 1);
    })));
    let e2 = dorobot_studio_core::whole_body::trigger_host_estop("noop_remote_frame");
    let res_b = svc
        .dispatch_with_reply(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e2 })
        .recv_timeout(Duration::from_secs(4))
        .expect("noop reply b");
    svc.set_noop_external_hook(None);
    assert!(matches!(res_b, Err(UnifiedOrchError::EstopLatched)), "got: {res_b:?}");
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());

    // (c) Concurrent host epoch bump inside skipped_noop_external refuses clearing newer latch.
    svc.dispatch(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e2 });
    wait_for(&mut svc, Duration::from_secs(4), "noop disarmed c", |s| {
        s.arp_state == ArpState::Connected && !dorobot_studio_core::whole_body::is_host_estop_latched()
    });
    let e3 = dorobot_studio_core::whole_body::trigger_host_estop("noop_epoch_before");
    svc.set_noop_external_hook(Some(Arc::new(|| {
        let _ = dorobot_studio_core::whole_body::trigger_host_estop("noop_epoch_bumped");
    })));
    let res_c = svc
        .dispatch_with_reply(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e3 })
        .recv_timeout(Duration::from_secs(4))
        .expect("noop reply c");
    svc.set_noop_external_hook(None);
    assert!(matches!(res_c, Err(UnifiedOrchError::EstopLatched)), "got: {res_c:?}");
    assert!(dorobot_studio_core::whole_body::is_host_estop_latched());

    dorobot_studio_core::whole_body::clear_host_estop();
    svc.shutdown();
    stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[derive(Default)]
struct DsimBarrierHooks {
    fail_estop: AtomicBool,
    pause_barriers: Mutex<std::collections::VecDeque<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    estop_barrier: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    rearm_barrier: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    reset_barrier: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

struct BarrierDsimGuard {
    stop: Arc<AtomicBool>,
    unblock: Vec<mpsc::Sender<()>>,
    ctrl_thread: Option<thread::JoinHandle<()>>,
    data_thread: Option<thread::JoinHandle<()>>,
}

impl Drop for BarrierDsimGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for tx in self.unblock.drain(..) {
            let _ = tx.send(());
        }
        if let Some(h) = self.ctrl_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.data_thread.take() {
            let _ = h.join();
        }
    }
}

fn spawn_barrier_mock_dsim(
    backend_id: &'static str,
) -> (
    u16,
    u16,
    Arc<Mutex<Vec<String>>>,
    Arc<DsimBarrierHooks>,
    BarrierDsimGuard,
) {
    let ctrl_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ctrl_port = ctrl_listener.local_addr().unwrap().port();
    let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data_listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let actions = Arc::new(Mutex::new(Vec::<String>::new()));
    let phase = Arc::new(Mutex::new("ready".to_string()));
    let ack = Arc::new(Mutex::new(0u64));
    let hooks = Arc::new(DsimBarrierHooks::default());

    let spec = profile_control_spec("unitree_g1_23dof_dex1").unwrap();
    let jnames: Vec<String> = spec.joint_names.iter().map(|s| s.to_string()).collect();

    let stop_c = Arc::clone(&stop);
    let actions_c = Arc::clone(&actions);
    let phase_c = Arc::clone(&phase);
    let ack_c = Arc::clone(&ack);
    let hooks_c = Arc::clone(&hooks);
    let ctrl_thread = thread::spawn(move || {
        ctrl_listener.set_nonblocking(true).unwrap();
        while !stop_c.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = ctrl_listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            // Explicitly restore blocking mode on accepted sockets (Linux/Windows accept parity).
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            let header_end = loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break raw.windows(4).position(|w| w == b"\r\n\r\n"),
                    Ok(n) => {
                        raw.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break Some(pos);
                        }
                    }
                    Err(_) => break None,
                }
            };
            let mut req_body = String::new();
            let mut first = String::new();
            if let Some(pos) = header_end {
                let head = String::from_utf8_lossy(&raw[..pos]).into_owned();
                first = head.lines().next().unwrap_or("").to_string();
                let content_len = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                let target = (pos + 4).saturating_add(content_len);
                while raw.len() < target {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                }
                req_body =
                    String::from_utf8_lossy(&raw[(pos + 4)..raw.len().min(target)]).into_owned();
            }
            let body = if first.starts_with("GET /capabilities ") {
                json!({
                    "protocol_version": 1,
                    "backend_id": backend_id,
                    "robot_id": "unitree_g1_23dof_dex1",
                    "joint_names": jnames,
                    "cameras": [],
                    "transports": ["tcp-framed"],
                    "capabilities": {"reset": true, "pause_step": true, "record_episode": true, "export_lerobot_v3": false, "remote_host": true, "estop": true},
                    "data_port": data_port
                })
            } else if first.starts_with("POST ") {
                let action = serde_json::from_str::<Value>(&req_body)
                    .ok()
                    .and_then(|v| v.get("action").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                let barrier = match action.as_str() {
                    "pause" => hooks_c
                        .pause_barriers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pop_front(),
                    "estop" => hooks_c.estop_barrier.lock().unwrap_or_else(|e| e.into_inner()).take(),
                    "rearm" => hooks_c.rearm_barrier.lock().unwrap_or_else(|e| e.into_inner()).take(),
                    "reset" => hooks_c.reset_barrier.lock().unwrap_or_else(|e| e.into_inner()).take(),
                    _ => None,
                };
                if let Some((entered_tx, release_rx)) = barrier {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(4));
                }
                actions_c.lock().unwrap_or_else(|e| e.into_inner()).push(action.clone());
                let mut a = ack_c.lock().unwrap_or_else(|e| e.into_inner());
                *a += 1;
                if action == "estop" && hooks_c.fail_estop.load(Ordering::Acquire) {
                    let cur_phase = phase_c.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    json!({
                        "ok": false,
                        "code": "ESTOP_REJECTED",
                        "reason": "injected stop failure",
                        "snapshot": {
                            "version": 1,
                            "phase": cur_phase,
                            "message": "stop failed",
                            "ack": *a,
                            "control_epoch": 2,
                            "reset_id": 1,
                            "sim_tick": 0,
                            "paused": false,
                            "estop_latched": false,
                            "recorded_frames": 0,
                            "saved_episodes": 0,
                            "task_success": false
                        }
                    })
                } else {
                    let mut ph = phase_c.lock().unwrap_or_else(|e| e.into_inner());
                    if action == "estop" {
                        *ph = "estopped".into();
                    } else if action == "rearm" || action == "reset" {
                        *ph = "ready".into();
                    }
                    let estop_latched = *ph == "estopped";
                    let cur_phase = ph.clone();
                    drop(ph);
                    json!({
                        "ok": true,
                        "code": "OK",
                        "snapshot": {
                            "version": 1,
                            "phase": cur_phase,
                            "message": "ok",
                            "ack": *a,
                            "control_epoch": 2,
                            "reset_id": 1,
                            "sim_tick": 0,
                            "paused": false,
                            "estop_latched": estop_latched,
                            "recorded_frames": 0,
                            "saved_episodes": 0,
                            "task_success": false
                        }
                    })
                }
            } else {
                let cur_phase = phase_c.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let estop_latched = cur_phase == "estopped";
                let a = *ack_c.lock().unwrap_or_else(|e| e.into_inner());
                json!({
                    "version": 1,
                    "phase": cur_phase,
                    "message": "status",
                    "ack": a,
                    "control_epoch": 1,
                    "reset_id": 0,
                    "sim_tick": 0,
                    "paused": false,
                    "estop_latched": estop_latched,
                    "recorded_frames": 0,
                    "saved_episodes": 0,
                    "task_success": false
                })
            };
            let s = body.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                s.len(),
                s
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let stop_d = Arc::clone(&stop);
    let data_thread = thread::spawn(move || {
        data_listener.set_nonblocking(true).unwrap();
        let mut kept_streams = Vec::new();
        while !stop_d.load(Ordering::Acquire) {
            match data_listener.accept() {
                Ok((stream, _)) => kept_streams.push(stream),
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    let guard = BarrierDsimGuard {
        stop,
        unblock: Vec::new(),
        ctrl_thread: Some(ctrl_thread),
        data_thread: Some(data_thread),
    };
    (ctrl_port, data_port, actions, hooks, guard)
}

#[test]
fn red_green_pr159_duplicate_rearm_with_same_host_epoch_runs_backend_rpc_once() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ctrl_port, data_port, dsim_actions, dsim_hooks, mut dsim_guard) =
        spawn_barrier_mock_dsim("mock-dsim-pr159");
    let (ws_url, zenoh_ep, ops, _vv, arp_stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("unitree_g1_23dof_dex1");
    let mut svc = UnifiedOrchService::new();
    hooks
        .svc_rx_counter
        .lock()
        .unwrap()
        .replace(svc.robot_state_rx_counter());
    svc.dispatch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-pr159-dup".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "unitree_g1_23dof_dex1".into(),
    });
    wait_for(&mut svc, Duration::from_secs(6), "pr159-dup connected", |s| {
        s.dsim_connected && s.arp_state == ArpState::TeleopEnabled
    });

    // 1. Trigger host + backend E-STOP and wait for confirmed estop on both DSIM and ARP.
    let e1 = dorobot_studio_core::whole_body::trigger_host_estop("pr159_dup_rearm");
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "pr159-dup estopped", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    let dsim_rearm_before = dsim_actions.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|a| a.as_str() == "rearm").count();
    let dsim_reset_before = dsim_actions.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|a| a.as_str() == "reset").count();
    let arp_rearm_before = ops.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|o| o.as_str() == "rearm").count();

    // 2. Queue TWO RearmWithHostEpoch { expected_epoch: e1 } back-to-back.
    //    Both must succeed, yet backend DSIM/ARP rearm RPCs must execute exactly ONCE.
    let rx_a = svc.dispatch_with_reply(UnifiedOrchIntent::RearmWithHostEpoch {
        expected_epoch: e1,
    });
    let rx_b = svc.dispatch_with_reply(UnifiedOrchIntent::RearmWithHostEpoch {
        expected_epoch: e1,
    });
    let res_a = rx_a.recv_timeout(Duration::from_secs(4)).expect("reply A");
    let res_b = rx_b.recv_timeout(Duration::from_secs(4)).expect("reply B");
    assert!(res_a.is_ok(), "first rearm must succeed: {res_a:?}");
    assert!(res_b.is_ok(), "duplicate same-epoch rearm must return idempotent Ok: {res_b:?}");
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
    assert_eq!(
        dsim_actions.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|a| a.as_str() == "rearm").count() - dsim_rearm_before,
        1,
        "DSIM rearm RPC must run exactly once for duplicate same-epoch requests"
    );
    assert_eq!(
        dsim_actions.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|a| a.as_str() == "reset").count() - dsim_reset_before,
        1,
        "DSIM reset RPC must run exactly once for duplicate same-epoch requests"
    );
    assert_eq!(
        ops.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|o| o.as_str() == "rearm").count() - arp_rearm_before,
        1,
        "ARP rearm RPC must run exactly once for duplicate same-epoch requests"
    );

    // 2b. Two-phase pause barrier so `SendDsimControl("pause")` #2 and the duplicate
    //     `RearmWithHostEpoch` are popped into the SAME worker batch: the remote ESTOPPED
    //     frame is published strictly AFTER batch 1's tick() and BEFORE Verify/Rearm runs.
    let (p1_entered_tx, p1_entered_rx) = mpsc::channel();
    let (p1_release_tx, p1_release_rx) = mpsc::channel();
    let (p2_entered_tx, p2_entered_rx) = mpsc::channel();
    let (p2_release_tx, p2_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(p1_release_tx.clone());
    dsim_guard.unblock.push(p2_release_tx.clone());
    {
        let mut q = dsim_hooks.pause_barriers.lock().unwrap();
        q.push_back((p1_entered_tx, p1_release_rx));
        q.push_back((p2_entered_tx, p2_release_rx));
    }
    svc.dispatch(UnifiedOrchIntent::SendDsimControl("pause".into()));
    p1_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must pause inside DSIM pause RPC #1");
    // Queue pause #2 and duplicate RearmWithHostEpoch together while batch 1 is blocked.
    svc.dispatch(UnifiedOrchIntent::SendDsimControl("pause".into()));
    let rx_remote_estop = svc.dispatch_with_reply(UnifiedOrchIntent::RearmWithHostEpoch {
        expected_epoch: e1,
    });
    let _ = p1_release_tx.send(());
    p2_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must enter DSIM pause RPC #2 in the same batch as rearm");
    let rx_cnt = hooks.svc_rx_counter.lock().unwrap().clone();
    let before_rx = rx_cnt.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
    let ns = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(
        &z_sess,
        "unitree_g1_23dof_dex1",
        "mock-ext-boot",
        ns,
        "pr159-dup-remote-estop",
        true,
    );
    wait_rx_counter(&rx_cnt, before_rx + 1);
    let _ = p2_release_tx.send(());
    let res_remote_estop = rx_remote_estop
        .recv_timeout(Duration::from_secs(4))
        .expect("remote estop reply");
    assert!(
        matches!(res_remote_estop, Err(UnifiedOrchError::EstopLatched)),
        "queued remote ESTOPPED frame must block idempotent rearm skip: {res_remote_estop:?}"
    );
    let snap_after_remote = wait_for(&mut svc, Duration::from_secs(4), "pr159-dup remote estopped", |s| {
        s.arp_state == ArpState::Estopped
    });
    assert_eq!(snap_after_remote.arp_state, ArpState::Estopped);
    assert_eq!(
        dsim_actions.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|a| a.as_str() == "rearm").count() - dsim_rearm_before,
        1
    );
    assert_eq!(
        ops.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|o| o.as_str() == "rearm").count() - arp_rearm_before,
        1
    );

    // 3a. Fail-closed: when host latch is cleared at newer epoch e2 != e1, stale e1 MUST be rejected.
    let e2 = dorobot_studio_core::whole_body::trigger_host_estop("pr159_dup_newer");
    assert!(dorobot_studio_core::whole_body::clear_host_estop_if_epoch(e2));
    let res_stale = svc
        .dispatch_with_reply(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e1 })
        .recv_timeout(Duration::from_secs(4))
        .expect("stale reply");
    assert!(
        matches!(res_stale, Err(UnifiedOrchError::EstopLatched)),
        "mismatched cleared epoch must fail closed: {res_stale:?}"
    );
    assert_eq!(
        dsim_actions.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|a| a.as_str() == "rearm").count() - dsim_rearm_before,
        1
    );
    assert_eq!(
        ops.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|o| o.as_str() == "rearm").count() - arp_rearm_before,
        1
    );

    // 3b. Fail-closed: when host latch is cleared at e2 but backend is still Estopped,
    //     RearmWithHostEpoch { expected_epoch: e2 } MUST be rejected without sending rearm RPCs.
    svc.dispatch(UnifiedOrchIntent::TriggerEstop);
    wait_for(&mut svc, Duration::from_secs(4), "pr159-dup backend-only estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
    let res_backend_estop = svc
        .dispatch_with_reply(UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch: e2 })
        .recv_timeout(Duration::from_secs(4))
        .expect("backend estop reply");
    assert!(
        matches!(res_backend_estop, Err(UnifiedOrchError::EstopLatched)),
        "backend-still-estopped must fail closed even when host latch is clear: {res_backend_estop:?}"
    );
    assert_eq!(
        dsim_actions.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|a| a.as_str() == "rearm").count() - dsim_rearm_before,
        1
    );
    assert_eq!(
        ops.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|o| o.as_str() == "rearm").count() - arp_rearm_before,
        1
    );

    dorobot_studio_core::whole_body::clear_host_estop();
    svc.shutdown();
    arp_stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_pr159_entrypoint_post_clear_retry_skips_redundant_rearm_and_allows_backend_only_estop() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ctrl_port, data_port, dsim_actions, dsim_hooks, mut dsim_guard) =
        spawn_barrier_mock_dsim("mock-dsim-pr159-entry");
    let (ws_url, zenoh_ep, ops, _vv, arp_stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("unitree_g1_23dof_dex1");
    let rt = crate::plugin_runtime::PluginRuntimeHandle::isolated_live();
    let shared = match &rt {
        crate::plugin_runtime::PluginRuntimeHandle::Live(inner) => {
            let g = inner.lock().unwrap();
            hooks
                .svc_rx_counter
                .lock()
                .unwrap()
                .replace(g.unified_orch.robot_state_rx_counter());
            g.unified_orch.shared_snapshot()
        }
        #[cfg(test)]
        _ => unreachable!(),
    };
    let wait_shared = |label: &str, pred: fn(&UnifiedOrchSnapshot) -> bool| {
        let dl = Instant::now() + Duration::from_secs(6);
        while Instant::now() < dl {
            let snap = shared.read().unwrap().clone();
            if pred(&snap) {
                return snap;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {label}: {:?}", shared.read().unwrap());
    };
    let wait_ticket = |ticket: &crate::HostRearmTicket| {
        let dl = Instant::now() + Duration::from_secs(4);
        while Instant::now() < dl {
            if let Some(res) = ticket.try_result() {
                return res;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for HostRearmTicket");
    };
    let count_dsim = |action: &str| {
        dsim_actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|a| a.as_str() == action)
            .count()
    };
    let count_arp = |op: &str| {
        ops.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|o| o.as_str() == op)
            .count()
    };

    rt.dispatch_orch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-pr159-entry".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "unitree_g1_23dof_dex1".into(),
    });
    wait_shared("entrypoint connected", |s| {
        s.dsim_connected && s.arp_state == ArpState::TeleopEnabled
    });

    // 1. Trigger host + backend estop, rearm through production entrypoint.
    let e1 = dorobot_studio_core::whole_body::trigger_host_estop("pr159_entry_rearm");
    rt.dispatch_orch(UnifiedOrchIntent::TriggerEstop);
    wait_shared("entrypoint estopped", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    let dsim_rearm_before = count_dsim("rearm");
    let dsim_reset_before = count_dsim("reset");
    let arp_rearm_before = count_arp("rearm");

    let ticket1 = rt
        .request_tracked_host_rearm(e1)
        .expect("first rearm request succeeds")
        .expect("active estopped backend must return ticket");
    assert_eq!(wait_ticket(&ticket1), Ok(()));
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 1);
    assert_eq!(count_dsim("reset") - dsim_reset_before, 1);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 1);

    // 2. Post-clear retry through production entrypoint MUST route through worker
    //    (VerifyAlreadyCleared), return Ok(()), and emit zero extra rearm/reset RPCs.
    let ticket_verify = rt
        .request_tracked_host_rearm(e1)
        .expect("second post-clear rearm request should queue worker verification")
        .expect("active session must verify via worker instead of UI short-circuit");
    assert_eq!(wait_ticket(&ticket_verify), Ok(()));
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 1);
    assert_eq!(count_dsim("reset") - dsim_reset_before, 1);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 1);

    // 3. P1 #1 reproducer A: TriggerEstop paused inside DSIM stop RPC (`estop_pending` already
    //    false, published snapshot still shows Connected/ready/stop_confirmed=true). Production
    //    entrypoint MUST wait for worker and report E_STOP_UNCONFIRMED (never Ok(None)).
    dsim_hooks.fail_estop.store(true, Ordering::Release);
    hooks.fail_estop_vendor.store(true, Ordering::Release);
    let (estop_entered_tx, estop_entered_rx) = mpsc::channel();
    let (estop_release_tx, estop_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(estop_release_tx.clone());
    *dsim_hooks.estop_barrier.lock().unwrap() = Some((estop_entered_tx, estop_release_rx));
    rt.dispatch_orch(UnifiedOrchIntent::TriggerEstop);
    estop_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must pause inside DSIM estop RPC");
    let ticket_estop_race = rt
        .request_tracked_host_rearm(e1)
        .expect("race rearm should queue behind in-flight stop RPC")
        .expect("must NOT return Ok(None) while stop RPC is in flight");
    assert_eq!(
        ticket_estop_race.try_result(),
        None,
        "verification must stay pending until paused stop RPC finishes"
    );
    let _ = estop_release_tx.send(());
    let estop_race_err = wait_ticket(&ticket_estop_race)
        .expect_err("failed in-flight stop must reject rearm verification");
    assert!(
        estop_race_err.contains("E_STOP_UNCONFIRMED"),
        "expected E_STOP_UNCONFIRMED, got: {estop_race_err}"
    );
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 1);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 1);

    // Recover cleanly back to Connected (counts -> 2).
    dsim_hooks.fail_estop.store(false, Ordering::Release);
    hooks.fail_estop_vendor.store(false, Ordering::Release);
    rt.dispatch_orch(UnifiedOrchIntent::TriggerEstop);
    wait_shared("entrypoint recovered estop", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    let ticket_rec = rt
        .request_tracked_host_rearm(e1)
        .expect("recover rearm succeeds")
        .expect("recover rearm ticket");
    assert_eq!(wait_ticket(&ticket_rec), Ok(()));
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 2);
    assert_eq!(count_dsim("reset") - dsim_reset_before, 2);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 2);

    // 4. P1 #1 reproducer B: two-phase pause barrier puts pause #2 and VerifyAlreadyCleared
    //    in the SAME worker batch so tick() cannot run between publishing the remote ESTOPPED
    //    frame and VerifyAlreadyCleared draining robot_state_sub.
    let (p1_entered_tx, p1_entered_rx) = mpsc::channel();
    let (p1_release_tx, p1_release_rx) = mpsc::channel();
    let (p2_entered_tx, p2_entered_rx) = mpsc::channel();
    let (p2_release_tx, p2_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(p1_release_tx.clone());
    dsim_guard.unblock.push(p2_release_tx.clone());
    {
        let mut q = dsim_hooks.pause_barriers.lock().unwrap();
        q.push_back((p1_entered_tx, p1_release_rx));
        q.push_back((p2_entered_tx, p2_release_rx));
    }
    rt.dispatch_orch(UnifiedOrchIntent::SendDsimControl("pause".into()));
    p1_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must pause inside DSIM pause RPC #1");
    rt.dispatch_orch(UnifiedOrchIntent::SendDsimControl("pause".into()));
    let ticket_remote = rt
        .request_tracked_host_rearm(e1)
        .expect("remote-estop verify queues in same batch as pause #2")
        .expect("must return ticket to inspect inbox in worker");
    let _ = p1_release_tx.send(());
    p2_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must enter DSIM pause RPC #2 in the same batch as verify");
    let rx_cnt = hooks.svc_rx_counter.lock().unwrap().clone();
    let before_rx = rx_cnt.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
    let ns = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(
        &z_sess,
        "unitree_g1_23dof_dex1",
        "mock-ext-boot",
        ns,
        "pr159-entry-remote-estop",
        true,
    );
    wait_rx_counter(&rx_cnt, before_rx + 1);
    let _ = p2_release_tx.send(());
    let remote_err = wait_ticket(&ticket_remote)
        .expect_err("queued remote ESTOPPED frame must fail VerifyAlreadyCleared");
    assert!(
        remote_err.contains("E_ESTOP_LATCHED"),
        "expected E_ESTOP_LATCHED, got: {remote_err}"
    );
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 2);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 2);

    // 5. P2 #1: two concurrent backend-only rearms via production entrypoint while 1st rearm RPC
    //    is paused MUST both succeed while executing DSIM rearm/reset and ARP rearm only ONCE.
    rt.dispatch_orch(UnifiedOrchIntent::TriggerEstop);
    wait_shared("entrypoint backend-only estopped", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
    let (rearm_entered_tx, rearm_entered_rx) = mpsc::channel();
    let (rearm_release_tx, rearm_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(rearm_release_tx.clone());
    *dsim_hooks.rearm_barrier.lock().unwrap() = Some((rearm_entered_tx, rearm_release_rx));
    let t_bo1 = rt
        .request_tracked_host_rearm(e1)
        .expect("backend-only rearm 1 succeeds")
        .expect("backend-only estop must dispatch ticket 1");
    rearm_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must pause inside first backend-only rearm RPC");
    let t_bo2 = rt
        .request_tracked_host_rearm(e1)
        .expect("backend-only rearm 2 succeeds")
        .expect("backend-only estop must dispatch ticket 2");
    let _ = rearm_release_tx.send(());
    assert_eq!(wait_ticket(&t_bo1), Ok(()));
    assert_eq!(wait_ticket(&t_bo2), Ok(()));
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 3);
    assert_eq!(count_dsim("reset") - dsim_reset_before, 3);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 3);

    // 6. P1 #1 (stale backend-only rearm queued behind a new remote ESTOPPED frame):
    //    t_a and t_b capture the same backend_estop_epoch; after t_a succeeds and a new
    //    remote ESTOPPED arrives before t_b runs, t_b MUST return E_ESTOP_LATCHED with zero
    //    extra rearm RPCs (never clearing the new remote E-STOP).
    rt.dispatch_orch(UnifiedOrchIntent::TriggerEstop);
    wait_shared("entrypoint step6 estopped", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
    let (r6_entered_tx, r6_entered_rx) = mpsc::channel();
    let (r6_release_tx, r6_release_rx) = mpsc::channel();
    let (p6_entered_tx, p6_entered_rx) = mpsc::channel();
    let (p6_release_tx, p6_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(r6_release_tx.clone());
    dsim_guard.unblock.push(p6_release_tx.clone());
    *dsim_hooks.rearm_barrier.lock().unwrap() = Some((r6_entered_tx, r6_release_rx));
    dsim_hooks
        .pause_barriers
        .lock()
        .unwrap()
        .push_back((p6_entered_tx, p6_release_rx));
    let t_a = rt
        .request_tracked_host_rearm(e1)
        .expect("step6 rearm a")
        .expect("step6 ticket a");
    r6_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must pause inside step6 rearm a");
    rt.dispatch_orch(UnifiedOrchIntent::SendDsimControl("pause".into()));
    let t_b = rt
        .request_tracked_host_rearm(e1)
        .expect("step6 rearm b")
        .expect("step6 ticket b");
    let _ = r6_release_tx.send(());
    p6_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must enter pause between t_a and t_b");
    let rx_cnt6 = hooks.svc_rx_counter.lock().unwrap().clone();
    let before_rx6 = rx_cnt6.as_ref().map_or(0, |c| c.load(Ordering::Acquire));
    let ns6 = hooks.mono_ns.fetch_add(1_000_000, Ordering::SeqCst) + 1_000_000;
    publish_robot_state_estop(
        &z_sess,
        "unitree_g1_23dof_dex1",
        "mock-ext-boot",
        ns6,
        "pr159-step6-new-remote-estop",
        true,
    );
    wait_rx_counter(&rx_cnt6, before_rx6 + 1);
    let _ = p6_release_tx.send(());
    assert_eq!(wait_ticket(&t_a), Ok(()));
    let tb_err = wait_ticket(&t_b)
        .expect_err("stale backend-only rearm must NOT clear a newer remote E-STOP");
    assert!(
        tb_err.contains("E_ESTOP_LATCHED"),
        "expected E_ESTOP_LATCHED for stale t_b, got: {tb_err}"
    );
    wait_shared("step6 stays estopped", |s| s.arp_state == ArpState::Estopped);
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 4);
    assert_eq!(count_dsim("reset") - dsim_reset_before, 4);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 4);

    // 7. P2 #1: once e2 is triggered and cleared (!host_latched, host_epoch == e2 > e1),
    //    stale expected_epoch e1 MUST be rejected unconditionally at the production entrypoint
    //    both while backend is Estopped and after backend recovers.
    let e2 = dorobot_studio_core::whole_body::trigger_host_estop("pr159_step7_newer");
    assert!(dorobot_studio_core::whole_body::clear_host_estop_if_epoch(e2));
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
    let stale_while_estopped = match rt.request_tracked_host_rearm(e1) {
        Ok(t) => panic!("stale e1 while backend estopped must fail closed, got ticket: {}", t.is_some()),
        Err(e) => e,
    };
    assert!(
        stale_while_estopped.contains("E_ESTOP_LATCHED"),
        "expected E_ESTOP_LATCHED, got: {stale_while_estopped}"
    );
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 4);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 4);

    let t_rec_e2 = rt
        .request_tracked_host_rearm(e2)
        .expect("current e2 should recover backend")
        .expect("backend estopped ticket");
    assert_eq!(wait_ticket(&t_rec_e2), Ok(()));
    assert_eq!(count_dsim("rearm") - dsim_rearm_before, 5);
    assert_eq!(count_arp("rearm") - arp_rearm_before, 5);

    let stale_while_clear = match rt.request_tracked_host_rearm(e1) {
        Ok(t) => panic!("stale e1 while backend clear must fail closed, got ticket: {}", t.is_some()),
        Err(e) => e,
    };
    assert!(
        stale_while_clear.contains("E_ESTOP_LATCHED"),
        "expected E_ESTOP_LATCHED, got: {stale_while_clear}"
    );

    dorobot_studio_core::whole_body::clear_host_estop();
    if let crate::plugin_runtime::PluginRuntimeHandle::Live(inner) = &rt {
        inner.lock().unwrap().unified_orch.shutdown();
    }
    arp_stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}

#[test]
fn red_green_pr159_in_rpc_relatch_and_mid_rpc_estop_block_redundant_rearm() {
    let _estop_guard = crate::HostEstopTestGuard::acquire();
    let (ctrl_port, data_port, dsim_actions, dsim_hooks, mut dsim_guard) =
        spawn_barrier_mock_dsim("mock-dsim-pr159-mid-rpc");
    let (ws_url, zenoh_ep, ops, _vv, arp_stop, ws_thread, z_sess, hooks) =
        spawn_mock_external_arp_zenoh_with_hooks("unitree_g1_23dof_dex1");
    let rt = crate::plugin_runtime::PluginRuntimeHandle::isolated_live();
    let shared = match &rt {
        crate::plugin_runtime::PluginRuntimeHandle::Live(inner) => {
            let g = inner.lock().unwrap();
            hooks
                .svc_rx_counter
                .lock()
                .unwrap()
                .replace(g.unified_orch.robot_state_rx_counter());
            g.unified_orch.shared_snapshot()
        }
        #[cfg(test)]
        _ => unreachable!(),
    };
    let wait_shared = |label: &str, pred: fn(&UnifiedOrchSnapshot) -> bool| {
        let dl = Instant::now() + Duration::from_secs(6);
        while Instant::now() < dl {
            let snap = shared.read().unwrap().clone();
            if pred(&snap) {
                return snap;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {label}: {:?}", shared.read().unwrap());
    };
    let wait_ticket = |ticket: &crate::HostRearmTicket| {
        let dl = Instant::now() + Duration::from_secs(4);
        while Instant::now() < dl {
            if let Some(res) = ticket.try_result() {
                return res;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for HostRearmTicket");
    };
    let count_dsim = |action: &str| {
        dsim_actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|a| a.as_str() == action)
            .count()
    };
    let count_arp = |op: &str| {
        ops.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|o| o.as_str() == op)
            .count()
    };

    rt.dispatch_orch(UnifiedOrchIntent::ConnectExternal {
        dsim_endpoint: Some(format!("127.0.0.1:{ctrl_port},{data_port}")),
        arp_ws_url: Some(ws_url),
        arp_token: Some("tok-pr159-mid-rpc".into()),
        zenoh_endpoint: Some(zenoh_ep),
        robot_id: "unitree_g1_23dof_dex1".into(),
    });
    wait_shared("mid-rpc connected", |s| {
        s.dsim_connected && s.arp_state == ArpState::TeleopEnabled
    });

    // Case A (P1 #1 - BackendOnlyIfEstopped): in-RPC remote E-STOP re-latch inside ARP rearm RPC
    // MUST bump backend_estop_epoch so a queued 2nd ticket fails closed with zero extra rearm RPCs.
    let e0 = dorobot_studio_core::whole_body::host_estop_epoch();
    rt.dispatch_orch(UnifiedOrchIntent::TriggerEstop);
    wait_shared("case A estopped", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    assert!(!dorobot_studio_core::whole_body::is_host_estop_latched());
    let dsim_rearm_a = count_dsim("rearm");
    let dsim_reset_a = count_dsim("reset");
    let arp_rearm_a = count_arp("rearm");
    let (ra_entered_tx, ra_entered_rx) = mpsc::channel();
    let (ra_release_tx, ra_release_rx) = mpsc::channel();
    let (pa_entered_tx, pa_entered_rx) = mpsc::channel();
    let (pa_release_tx, pa_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(ra_release_tx.clone());
    dsim_guard.unblock.push(pa_release_tx.clone());
    *dsim_hooks.rearm_barrier.lock().unwrap() = Some((ra_entered_tx, ra_release_rx));
    dsim_hooks
        .pause_barriers
        .lock()
        .unwrap()
        .push_back((pa_entered_tx, pa_release_rx));
    hooks
        .publish_idle_then_estop_on_rearm
        .store(true, Ordering::Release);
    let ta1 = rt
        .request_tracked_host_rearm(e0)
        .expect("case A t1")
        .expect("case A ticket 1");
    ra_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("case A worker must pause inside DSIM rearm");
    rt.dispatch_orch(UnifiedOrchIntent::SendDsimControl("pause".into()));
    let ta2 = rt
        .request_tracked_host_rearm(e0)
        .expect("case A t2")
        .expect("case A ticket 2");
    let _ = ra_release_tx.send(());
    pa_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("case A worker must pause between t1 and t2");
    hooks
        .publish_idle_then_estop_on_rearm
        .store(false, Ordering::Release);
    let _ = pa_release_tx.send(());
    let ta1_err = wait_ticket(&ta1).expect_err("case A t1 must fail on in-RPC re-latch");
    let ta2_err = wait_ticket(&ta2).expect_err("case A t2 must fail closed on stale backend epoch");
    assert!(ta1_err.contains("E_ESTOP_LATCHED"), "got ta1={ta1_err}");
    assert!(ta2_err.contains("E_ESTOP_LATCHED"), "got ta2={ta2_err}");
    wait_shared("case A stays estopped", |s| s.arp_state == ArpState::Estopped);
    assert_eq!(count_dsim("rearm") - dsim_rearm_a, 1);
    assert_eq!(count_dsim("reset") - dsim_reset_a, 1);
    assert_eq!(count_arp("rearm") - arp_rearm_a, 1);

    // Case B (P1 #1 - HostEpoch): same in-RPC remote E-STOP re-latch MUST reject queued 2nd
    // HostEpoch ticket with zero extra rearm RPCs and keep the host latch engaged.
    let e_h = dorobot_studio_core::whole_body::trigger_host_estop("pr159_case_b_host");
    rt.dispatch_orch(UnifiedOrchIntent::TriggerEstop);
    wait_shared("case B estopped", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    let dsim_rearm_b = count_dsim("rearm");
    let dsim_reset_b = count_dsim("reset");
    let arp_rearm_b = count_arp("rearm");
    let (rb_entered_tx, rb_entered_rx) = mpsc::channel();
    let (rb_release_tx, rb_release_rx) = mpsc::channel();
    let (pb_entered_tx, pb_entered_rx) = mpsc::channel();
    let (pb_release_tx, pb_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(rb_release_tx.clone());
    dsim_guard.unblock.push(pb_release_tx.clone());
    *dsim_hooks.rearm_barrier.lock().unwrap() = Some((rb_entered_tx, rb_release_rx));
    dsim_hooks
        .pause_barriers
        .lock()
        .unwrap()
        .push_back((pb_entered_tx, pb_release_rx));
    hooks
        .publish_idle_then_estop_on_rearm
        .store(true, Ordering::Release);
    let tb1 = rt
        .request_tracked_host_rearm(e_h)
        .expect("case B t1")
        .expect("case B ticket 1");
    rb_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("case B worker must pause inside DSIM rearm");
    rt.dispatch_orch(UnifiedOrchIntent::SendDsimControl("pause".into()));
    let tb2 = rt
        .request_tracked_host_rearm(e_h)
        .expect("case B t2")
        .expect("case B ticket 2");
    let _ = rb_release_tx.send(());
    pb_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("case B worker must pause between t1 and t2");
    hooks
        .publish_idle_then_estop_on_rearm
        .store(false, Ordering::Release);
    let _ = pb_release_tx.send(());
    let tb1_err = wait_ticket(&tb1).expect_err("case B t1 must fail on in-RPC re-latch");
    let tb2_err = wait_ticket(&tb2).expect_err("case B t2 must fail closed on stale backend epoch");
    assert!(tb1_err.contains("E_ESTOP_LATCHED"), "got tb1={tb1_err}");
    assert!(tb2_err.contains("E_ESTOP_LATCHED"), "got tb2={tb2_err}");
    assert!(
        dorobot_studio_core::whole_body::is_host_estop_latched(),
        "host latch must stay set after in-RPC re-latch"
    );
    wait_shared("case B stays estopped", |s| s.arp_state == ArpState::Estopped);
    assert_eq!(count_dsim("rearm") - dsim_rearm_b, 1);
    assert_eq!(count_dsim("reset") - dsim_reset_b, 1);
    assert_eq!(count_arp("rearm") - arp_rearm_b, 1);
    assert!(dorobot_studio_core::whole_body::clear_host_estop_if_epoch(e_h));

    // Case C1 (P1 #2 - TriggerEstop during DSIM Rearm): MUST abort before DSIM Reset and ARP rearm.
    rt.dispatch_orch(UnifiedOrchIntent::TriggerEstop);
    wait_shared("case C1 estopped", |s| {
        s.arp_state == ArpState::Estopped && s.stop_confirmed && s.dsim_phase == "estopped"
    });
    let dsim_rearm_c1 = count_dsim("rearm");
    let dsim_reset_c1 = count_dsim("reset");
    let arp_rearm_c1 = count_arp("rearm");
    let (rc1_entered_tx, rc1_entered_rx) = mpsc::channel();
    let (rc1_release_tx, rc1_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(rc1_release_tx.clone());
    *dsim_hooks.rearm_barrier.lock().unwrap() = Some((rc1_entered_tx, rc1_release_rx));
    let tc1 = rt
        .request_tracked_host_rearm(e_h)
        .expect("case C1 rearm")
        .expect("case C1 ticket");
    rc1_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("case C1 worker must pause inside DSIM rearm");
    let c1_estop_rx = match &rt {
        crate::plugin_runtime::PluginRuntimeHandle::Live(inner) => inner
            .lock()
            .unwrap()
            .unified_orch
            .dispatch_with_reply(UnifiedOrchIntent::TriggerEstop),
        #[cfg(test)]
        _ => unreachable!(),
    };
    let _ = rc1_release_tx.send(());
    let tc1_err = wait_ticket(&tc1).expect_err("case C1 must abort on mid-RPC E-STOP");
    assert!(tc1_err.contains("E_ESTOP_LATCHED"), "got tc1={tc1_err}");
    let _ = c1_estop_rx
        .recv_timeout(Duration::from_secs(4))
        .expect("case C1 queued TriggerEstop must finish before Case C2 starts");
    wait_shared("case C1 stays estopped", |s| {
        s.arp_state == ArpState::Estopped && s.dsim_phase == "estopped" && s.stop_confirmed
    });
    assert_eq!(count_dsim("rearm") - dsim_rearm_c1, 1);
    assert_eq!(
        count_dsim("reset") - dsim_reset_c1,
        0,
        "DSIM Reset must NOT be sent after TriggerEstop arrived during DSIM Rearm"
    );
    assert_eq!(
        count_arp("rearm") - arp_rearm_c1,
        0,
        "ARP rearm must NOT be sent after TriggerEstop arrived during DSIM Rearm"
    );

    // Case C2 (P1 #2 - TriggerEstop during DSIM Reset): MUST abort before ARP rearm.
    let dsim_rearm_c2 = count_dsim("rearm");
    let dsim_reset_c2 = count_dsim("reset");
    let arp_rearm_c2 = count_arp("rearm");
    let (rc2_entered_tx, rc2_entered_rx) = mpsc::channel();
    let (rc2_release_tx, rc2_release_rx) = mpsc::channel();
    dsim_guard.unblock.push(rc2_release_tx.clone());
    *dsim_hooks.reset_barrier.lock().unwrap() = Some((rc2_entered_tx, rc2_release_rx));
    let tc2 = rt
        .request_tracked_host_rearm(e_h)
        .expect("case C2 rearm")
        .expect("case C2 ticket");
    rc2_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("case C2 worker must pause inside DSIM reset");
    let c2_estop_rx = match &rt {
        crate::plugin_runtime::PluginRuntimeHandle::Live(inner) => inner
            .lock()
            .unwrap()
            .unified_orch
            .dispatch_with_reply(UnifiedOrchIntent::TriggerEstop),
        #[cfg(test)]
        _ => unreachable!(),
    };
    let _ = rc2_release_tx.send(());
    let tc2_err = wait_ticket(&tc2).expect_err("case C2 must abort on mid-RPC E-STOP");
    assert!(tc2_err.contains("E_ESTOP_LATCHED"), "got tc2={tc2_err}");
    let _ = c2_estop_rx
        .recv_timeout(Duration::from_secs(4))
        .expect("case C2 queued TriggerEstop must finish");
    wait_shared("case C2 stays estopped", |s| {
        s.arp_state == ArpState::Estopped && s.dsim_phase == "estopped" && s.stop_confirmed
    });
    assert_eq!(count_dsim("rearm") - dsim_rearm_c2, 1);
    assert_eq!(count_dsim("reset") - dsim_reset_c2, 1);
    assert_eq!(
        count_arp("rearm") - arp_rearm_c2,
        0,
        "ARP rearm must NOT be sent after TriggerEstop arrived during DSIM Reset"
    );

    dorobot_studio_core::whole_body::clear_host_estop();
    if let crate::plugin_runtime::PluginRuntimeHandle::Live(inner) = &rt {
        inner.lock().unwrap().unified_orch.shutdown();
    }
    arp_stop.store(true, Ordering::Release);
    let _ = ws_thread.join();
    drop(z_sess);
}
