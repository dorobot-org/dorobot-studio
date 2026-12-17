//! Full-stack live integration test (sim/loopback or hardware):
//! `dorobot-cloud` <-> `dorobot-studio-core` (`CloudTaskClient` + `ArpRemoteBackend` + `GuidedCollectionSession`)
//! <-> `dorobot` (`robot_gate` `robot-exec/1` WS + `arp-sdk` Zenoh bridge + `RecorderController` + `CloudUploader`).
//!
//! Run with live services configured via `E2E_*` env vars (see `pilot1-acceptance` Batch 1 runner).

use dorobot_studio_core::{
    arp_backend::{ArpRemoteBackend, ArpRemoteControl, ArpState, ArpWsClient, TeleopMode, VerbSet},
    collection_task_client::{CloudTaskClient, RecordFilters, TaskFilters},
    guided_session::{
        preview_topic, recorder_command_topic, recorder_status_topic, GuidedCollectionSession,
        GuidedState, PreviewFrame, RecorderCmd, RecorderState, RecorderStatus,
    },
};
use serde_json::json;
use std::{
    env, fs, thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use zenoh::Wait;

fn open_zenoh_client(endpoint: &str) -> zenoh::Session {
    let endpoints = serde_json::to_string(&[endpoint]).unwrap();
    let mut config = zenoh::Config::default();
    for (key, value) in [
        ("mode", r#""client""#),
        ("connect/endpoints", endpoints.as_str()),
        ("connect/timeout_ms", "2000"),
        ("scouting/multicast/enabled", "false"),
        ("scouting/gossip/enabled", "false"),
    ] {
        config.insert_json5(key, value).expect("zenoh config");
    }
    zenoh::open(config)
        .wait()
        .expect("open zenoh client session")
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

/// Ensures ARP lease release and active episode discard even if an assertion panics mid-test.
struct CleanupGuard {
    arp: ArpRemoteBackend,
    session: zenoh::Session,
    cmd_topic: String,
    active_episode: Option<String>,
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if let Some(ep) = self.active_episode.take() {
            let cmd = RecorderCmd::DiscardEpisode { episode_uuid: ep };
            if let Ok(bytes) = serde_json::to_vec(&cmd) {
                let _ = self.session.put(&self.cmd_topic, bytes).wait();
            }
        }
        if matches!(
            self.arp.state(),
            ArpState::TeleopEnabled | ArpState::LeaseHeld | ArpState::Estopped
        ) {
            let _ = self.arp.release_lease();
        }
    }
}

#[test]
#[ignore = "requires live dorobot-cloud, robot_gate, and recorder stack (set E2E_* env vars)"]
fn studio_arp_cloud_guided_collection_and_records_e2e() {
    let cloud_url = env::var("E2E_CLOUD_URL").expect("E2E_CLOUD_URL");
    let cloud_token = env::var("E2E_CLOUD_TOKEN").expect("E2E_CLOUD_TOKEN");
    let ws_url = env::var("E2E_GATE_WS_URL").expect("E2E_GATE_WS_URL");
    let gate_token = env::var("E2E_GATE_TOKEN").expect("E2E_GATE_TOKEN");
    let zenoh_endpoint = env::var("E2E_ZENOH_ENDPOINT").expect("E2E_ZENOH_ENDPOINT");
    let robot_id = env::var("E2E_ROBOT_ID").expect("E2E_ROBOT_ID");
    let task_id = env::var("E2E_TASK_ID").expect("E2E_TASK_ID");
    let project = env::var("E2E_PROJECT").expect("E2E_PROJECT");
    let scene = env::var("E2E_SCENE").expect("E2E_SCENE");
    let report_path = env::var("E2E_REPORT_PATH").ok();

    // 1. Studio CloudTaskClient lists and claims the dispatched collection task (F-02.5)
    let cloud = CloudTaskClient::new(&cloud_url, &cloud_token).expect("CloudTaskClient::new");
    let listed_tasks = cloud
        .list(&TaskFilters {
            project: Some(&project),
            ..Default::default()
        })
        .expect("list collection tasks");
    assert!(
        listed_tasks.items.iter().any(|t| t.task_id == task_id),
        "expected task {task_id} in listed tasks"
    );
    let claimed = cloud
        .claim(&task_id, &robot_id, Some("studio-operator-e2e"))
        .expect("claim collection task");
    assert_eq!(claimed.task_id, task_id);
    assert_eq!(claimed.status, "IN_PROGRESS");
    assert!(claimed.atomic_steps.len() >= 2);

    // 2. Studio ArpRemoteBackend acquires exclusive ARP lease, enables teleop, tests E-Stop & rearm
    let session = open_zenoh_client(&zenoh_endpoint);
    let arp_client =
        ArpWsClient::new(&ws_url, &gate_token, &robot_id, session.clone()).expect("ArpWsClient");
    let cmd_topic = recorder_command_topic(&robot_id);
    let mut guard = CleanupGuard {
        arp: ArpRemoteBackend::new(arp_client),
        session: session.clone(),
        cmd_topic: cmd_topic.clone(),
        active_episode: None,
    };

    guard.arp.connect().expect("arp connect");
    let caps = guard.arp.capabilities().expect("capabilities").clone();
    assert_eq!(guard.arp.verb_set(), VerbSet::Generic);
    guard.arp.open_and_claim_lease().expect("claim arp lease");
    guard.arp.stand_up_reset().expect("stand_up_reset");
    guard
        .arp
        .enable_teleop(TeleopMode::Named("sim".into()))
        .expect("enable teleop");
    assert_eq!(guard.arp.state(), ArpState::TeleopEnabled);

    // Verify E-stop fence & rearm under live ARP lease
    guard.arp.emergency_stop().expect("estop");
    assert_eq!(guard.arp.state(), ArpState::Estopped);
    guard.arp.stand_up_reset().expect("rearm");
    assert_eq!(guard.arp.state(), ArpState::LeaseHeld);
    guard
        .arp
        .enable_teleop(TeleopMode::Named("sim".into()))
        .expect("re-enable teleop");
    assert_eq!(guard.arp.state(), ArpState::TeleopEnabled);

    // 3. Studio GuidedCollectionSession drives real dorobot RecorderController over Zenoh
    let status_sub = session
        .declare_subscriber(recorder_status_topic(&robot_id))
        .wait()
        .expect("subscribe recorder status");
    let preview_sub = session
        .declare_subscriber(preview_topic(&robot_id, "head_rgb"))
        .wait()
        .expect("subscribe preview");

    let mut guided = GuidedCollectionSession::new(
        &claimed.task_id,
        &claimed.dataset_id,
        claimed.atomic_steps.clone(),
    );
    let episode_uuid = format!("ep_studio_arp_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let start_cmd = guided.start(&episode_uuid, false).expect("start guided");
    guard.active_episode = Some(episode_uuid.clone());
    session
        .put(&cmd_topic, serde_json::to_vec(&start_cmd).unwrap())
        .wait()
        .expect("publish start_episode");

    // Keep ARP lease alive while recording frames & marking atomic steps
    let mut marked_steps = 0usize;
    let rec_start = Instant::now();
    let step_count = claimed.atomic_steps.len().saturating_sub(1);
    while rec_start.elapsed() < Duration::from_millis(1600) {
        guard.arp.maintain_lease().expect("maintain_lease");
        while let Ok(Some(sample)) = preview_sub.try_recv() {
            guided.push_preview(PreviewFrame {
                camera: "head_rgb".into(),
                jpeg: sample.payload().to_bytes().to_vec(),
            });
        }
        if marked_steps < step_count
            && rec_start.elapsed() >= Duration::from_millis(450 * (marked_steps as u64 + 1))
        {
            let cmd = guided.mark_step(now_ns()).expect("mark_step");
            session
                .put(&cmd_topic, serde_json::to_vec(&cmd).unwrap())
                .wait()
                .expect("publish mark_step");
            marked_steps += 1;
        }
        thread::sleep(Duration::from_millis(40));
    }

    let stop_cmd = guided.stop().expect("stop guided");
    session
        .put(&cmd_topic, serde_json::to_vec(&stop_cmd).unwrap())
        .wait()
        .expect("publish stop_episode");

    // Wait for ReviewReady (and fail fast on RecorderState::Error)
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut review_status: Option<RecorderStatus> = None;
    while Instant::now() < deadline {
        guard
            .arp
            .maintain_lease()
            .expect("maintain_lease during stop");
        while let Ok(Some(sample)) = preview_sub.try_recv() {
            guided.push_preview(PreviewFrame {
                camera: "head_rgb".into(),
                jpeg: sample.payload().to_bytes().to_vec(),
            });
        }
        if let Ok(Some(sample)) = status_sub.recv_timeout(Duration::from_millis(50)) {
            if let Ok(st) = serde_json::from_slice::<RecorderStatus>(&sample.payload().to_bytes()) {
                guided.apply_status(&st);
                if st.episode_uuid == episode_uuid && st.state == RecorderState::ReviewReady {
                    review_status = Some(st);
                    break;
                }
                if st.episode_uuid == episode_uuid && st.state == RecorderState::Error {
                    panic!("recorder failed during finalization: {:?}", st.error);
                }
            }
        }
    }
    let review_st = review_status.expect("expected ReviewReady status from dorobot recorder");
    assert_eq!(guided.state(), GuidedState::ReviewReady);
    assert!(
        review_st.frame_count > 0,
        "expected recorded frames > 0, got {}",
        review_st.frame_count
    );

    // Trigger onboard direct upload via RecorderController -> CloudUploader (F-02.2 / P-03.2)
    let upload_cmd = guided.upload(&cloud_url).expect("upload guided");
    session
        .put(&cmd_topic, serde_json::to_vec(&upload_cmd).unwrap())
        .wait()
        .expect("publish upload_episode");

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut uploaded_status: Option<RecorderStatus> = None;
    while Instant::now() < deadline {
        guard
            .arp
            .maintain_lease()
            .expect("maintain_lease during upload");
        if let Ok(Some(sample)) = status_sub.recv_timeout(Duration::from_millis(50)) {
            if let Ok(st) = serde_json::from_slice::<RecorderStatus>(&sample.payload().to_bytes()) {
                guided.apply_status(&st);
                if st.episode_uuid == episode_uuid && st.state == RecorderState::Uploaded {
                    uploaded_status = Some(st);
                    break;
                }
                if st.episode_uuid == episode_uuid && st.state == RecorderState::Error {
                    panic!("recorder reported upload error: {:?}", st.error);
                }
            }
        }
    }
    let uploaded_st = uploaded_status.expect("expected Uploaded status with Cloud record_id");
    let dataset_record_id = uploaded_st
        .record_id
        .clone()
        .expect("Uploaded status must carry Cloud record_id");
    assert_eq!(guided.state(), GuidedState::Uploaded);
    guard.active_episode = None;

    // Release ARP lease cleanly
    guard.arp.release_lease().expect("release_lease");
    assert_eq!(guard.arp.state(), ArpState::Connected);

    // 4. Studio CloudTaskClient verifies 4-dim filtering returns the exact uploaded record
    //    and cryptographically verifies every downloaded file's SHA-256 (F-02.3 #8)
    let all_records = cloud
        .list_records(&RecordFilters {
            project: Some(&project),
            ..Default::default()
        })
        .expect("list records by project");
    let by_scene = cloud
        .list_records(&RecordFilters {
            project: Some(&project),
            scene: Some(&scene),
            ..Default::default()
        })
        .expect("list records by scene");
    let by_device = cloud
        .list_records(&RecordFilters {
            project: Some(&project),
            device_id: Some(&robot_id),
            ..Default::default()
        })
        .expect("list records by device");
    let by_all_four = cloud
        .list_records(&RecordFilters {
            project: Some(&project),
            scene: Some(&scene),
            device_id: Some(&robot_id),
            task_id: Some(&task_id),
            ..Default::default()
        })
        .expect("list records by all 4 dims");
    assert!(
        by_all_four
            .items
            .iter()
            .any(|item| item.record_id == dataset_record_id),
        "uploaded record {dataset_record_id} not found under 4-dim filter"
    );

    let rec_detail = cloud
        .get_record(&dataset_record_id)
        .expect("get_record for uploaded record");
    assert_eq!(rec_detail.num_frames, review_st.frame_count);
    assert!(!rec_detail.files.is_empty(), "record must list stored files");

    let mut verified_files = 0usize;
    for f in &rec_detail.files {
        let bytes = cloud
            .download_record_file(&dataset_record_id, &f.path, &f.sha256)
            .expect("download_record_file SHA-256 verification");
        assert_eq!(bytes.len() as u64, f.bytes);
        verified_files += 1;
    }

    let rec_download = cloud
        .download_record(&dataset_record_id)
        .expect("download_record");
    assert_eq!(
        rec_download.closure_sha256.as_deref(),
        Some(rec_detail.closure_sha256.as_str())
    );
    assert!(
        rec_download.bytes.starts_with(&[0x1f, 0x8b]),
        "downloaded archive must be gzip"
    );

    let report = json!({
        "status": "PASS",
        "backend_mode": "sim",
        "robot_model": caps.model,
        "robot_id": robot_id,
        "verb_set": "Generic",
        "arp_lease_estop_rearm_release": true,
        "task_id": claimed.task_id,
        "dataset_id": claimed.dataset_id,
        "episode_uuid": episode_uuid,
        "marked_steps": marked_steps,
        "recorded_frames": review_st.frame_count,
        "preview_frames_received": guided.preview().len(),
        "max_skew_ms": review_st.max_skew_ms,
        "dataset_upload_record_id": dataset_record_id,
        "studio_records_query": {
            "by_project_total": all_records.total,
            "by_scene_total": by_scene.total,
            "by_device_total": by_device.total,
            "by_all_four_dims_total": by_all_four.total,
            "uploaded_record_found_in_4dim": true,
            "num_frames_matched": rec_detail.num_frames == review_st.frame_count,
            "verified_files_sha256_count": verified_files,
            "downloaded_record_id": dataset_record_id,
            "closure_header_matched": rec_download.closure_sha256.as_deref() == Some(rec_detail.closure_sha256.as_str()),
            "downloaded_bytes": rec_download.bytes.len(),
            "downloaded_archive_sha256": rec_download.archive_sha256,
        }
    });
    if let Some(path) = report_path {
        fs::write(&path, serde_json::to_string_pretty(&report).unwrap())
            .expect("write E2E_REPORT_PATH");
    }
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}
