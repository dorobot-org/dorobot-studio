//! Full-stack live integration test:
//! `dorobot-cloud` <-> `dorobot-studio-core` (`CloudTaskClient` + `ArpRemoteBackend` + `GuidedCollectionSession`)
//! <-> `dorobot` (`robot_gate` `robot-exec/1` WS + `arp-sdk` Zenoh bridge + `RecorderController` + `CloudUploader`).
//!
//! Validates F-02.5 (#206), F-02.2 (#7), P-03.2 (#42), and F-02.3 (#8) against live services.

use dorobot_studio_core::{
    arp_backend::{ArpRemoteBackend, ArpRemoteControl, ArpState, ArpWsClient, TeleopMode, VerbSet},
    collection_task_client::{CloudTaskClient, RecordFilters, TaskFilters},
    guided_session::{
        preview_topic, recorder_command_topic, recorder_status_topic, GuidedCollectionSession,
        GuidedState, PreviewFrame, RecorderState, RecorderStatus,
    },
};
use serde_json::json;
use std::{
    env, fs, thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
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
    let mut arp = ArpRemoteBackend::new(arp_client);
    arp.connect().expect("arp connect");
    let caps = arp.capabilities().expect("capabilities").clone();
    assert_eq!(arp.verb_set(), VerbSet::Generic);
    arp.open_and_claim_lease().expect("claim arp lease");
    arp.stand_up_reset().expect("stand_up_reset");
    arp.enable_teleop(TeleopMode::Named("sim".into()))
        .expect("enable teleop");
    assert_eq!(arp.state(), ArpState::TeleopEnabled);

    // Verify E-stop fence & rearm under live ARP lease
    arp.emergency_stop().expect("estop");
    assert_eq!(arp.state(), ArpState::Estopped);
    arp.stand_up_reset().expect("rearm");
    assert_eq!(arp.state(), ArpState::LeaseHeld);
    arp.enable_teleop(TeleopMode::Named("sim".into()))
        .expect("re-enable teleop");
    assert_eq!(arp.state(), ArpState::TeleopEnabled);

    // 3. Studio GuidedCollectionSession drives real dorobot RecorderController over Zenoh (F-02.5 / F-02.2 / P-03.2)
    let status_sub = session
        .declare_subscriber(recorder_status_topic(&robot_id))
        .wait()
        .expect("subscribe recorder status");
    let preview_sub = session
        .declare_subscriber(preview_topic(&robot_id, "head_rgb"))
        .wait()
        .expect("subscribe preview");
    let cmd_topic = recorder_command_topic(&robot_id);

    let mut guided = GuidedCollectionSession::new(
        &claimed.task_id,
        &claimed.dataset_id,
        claimed.atomic_steps.clone(),
    );
    let episode_uuid = "ep_studio_arp_e2e_001";
    let start_cmd = guided.start(episode_uuid, false).expect("start guided");
    session
        .put(&cmd_topic, serde_json::to_vec(&start_cmd).unwrap())
        .wait()
        .expect("publish start_episode");

    // Keep ARP lease alive while recording frames & marking atomic steps
    let mut marked_steps = 0usize;
    let rec_start = Instant::now();
    let step_count = claimed.atomic_steps.len().saturating_sub(1);
    while rec_start.elapsed() < Duration::from_millis(1600) {
        arp.maintain_lease().expect("maintain_lease");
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

    // Wait for ReviewReady from dorobot RecorderController
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut review_status: Option<RecorderStatus> = None;
    while Instant::now() < deadline {
        arp.maintain_lease().expect("maintain_lease during stop");
        while let Ok(Some(sample)) = preview_sub.try_recv() {
            guided.push_preview(PreviewFrame {
                camera: "head_rgb".into(),
                jpeg: sample.payload().to_bytes().to_vec(),
            });
        }
        if let Ok(Some(sample)) = status_sub.recv_timeout(Duration::from_millis(50)) {
            if let Ok(st) = serde_json::from_slice::<RecorderStatus>(&sample.payload().to_bytes()) {
                guided.apply_status(&st);
                if st.state == RecorderState::ReviewReady && st.episode_uuid == episode_uuid {
                    review_status = Some(st);
                    break;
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
        arp.maintain_lease().expect("maintain_lease during upload");
        if let Ok(Some(sample)) = status_sub.recv_timeout(Duration::from_millis(50)) {
            if let Ok(st) = serde_json::from_slice::<RecorderStatus>(&sample.payload().to_bytes()) {
                guided.apply_status(&st);
                if st.state == RecorderState::Uploaded && st.episode_uuid == episode_uuid {
                    uploaded_status = Some(st);
                    break;
                }
                if st.state == RecorderState::Error && st.episode_uuid == episode_uuid {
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

    // Release ARP lease cleanly
    arp.release_lease().expect("release_lease");
    assert_eq!(arp.state(), ArpState::Connected);

    // 4. Studio CloudTaskClient verifies 4-dim record filtering, detail, and download + SHA-256 (F-02.3 #8)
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
        by_all_four.total >= 1,
        "expected >= 1 record matching all 4 filters, got 0"
    );
    let rec_id = by_all_four.items[0].record_id.clone();
    let rec_detail = cloud.get_record(&rec_id).expect("get_record");
    let rec_download = cloud.download_record(&rec_id).expect("download_record");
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
            "downloaded_record_id": rec_id,
            "closure_sha256_matched": true,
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
