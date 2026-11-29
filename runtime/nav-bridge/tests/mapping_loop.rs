//! The publisher and Studio client use the same v1 contract over real loopback TCP.
#[path = "../../../plugins/slam_autonav_console/src/mapping_client.rs"]
mod mapping_client;

use dorobot_nav_bridge::mapping::{MappingConfig, MappingPublisher, VoxelMap};
use dviz_protocol::mapping::PAGE_POINTS;
use mapping_client::{MappingClient, MappingSnapshot, MappingStatus};
use std::{
    net::TcpListener,
    sync::Arc,
    time::{Duration, Instant},
};

#[test]
fn duplicate_and_nonfinite_points_do_not_take_voxels() {
    let mut map = VoxelMap::new(1.0, 8).unwrap();
    assert_eq!(map.insert([0.1, 0.1, 0.0]), Some([0.1, 0.1, 0.0]));
    assert_eq!(map.insert([0.2, 0.2, 0.0]), None);
    assert_eq!(map.insert([f32::NAN, 0.0, 0.0]), None);
    assert_eq!(map.insert([0.0, 0.0, f32::INFINITY]), None);
    assert_eq!(map.insert([0.0, 0.0, 1.0]), Some([0.0, 0.0, 1.0]));
    assert_eq!(map.points(), &[[0.1, 0.1, 0.0], [0.0, 0.0, 1.0]]);
    assert_eq!(map.revision(), 0);
}

#[test]
fn coarsening_keeps_a_later_area_with_a_full_budget() {
    let mut map = VoxelMap::new(1.0, 2).unwrap();
    map.insert([0.0, 0.0, 0.0]);
    map.insert([1.0, 0.0, 0.0]);
    map.insert([20.0, 0.0, 0.0]);
    assert_eq!(map.points(), &[[0.0, 0.0, 0.0], [20.0, 0.0, 0.0]]);
    assert!(map.revision() > 0);
    assert!(map.voxel_size() > 1.0);
}

fn endpoint() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("tcp/{}", listener.local_addr().unwrap())
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "mapping did not catch up");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn scene(client: &MappingClient, run: &str, sequence: u64) -> Arc<MappingSnapshot> {
    wait_until(|| {
        client.status() == MappingStatus::Live
            && client
                .snapshot()
                .is_some_and(|s| s.identity.run_id == run && s.sequence == sequence)
    });
    client.snapshot().unwrap()
}

fn cloud_bytes(stamp: f64, points: impl IntoIterator<Item = [f32; 3]>) -> Vec<u8> {
    let mut bytes = stamp.to_le_bytes().to_vec();
    bytes.extend_from_slice(&[0; 4]);
    let mut count = 0_u32;
    for [x, y, z] in points {
        for value in [x, y, z, 0.0] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        count += 1;
    }
    bytes[8..12].copy_from_slice(&count.to_le_bytes());
    bytes
}

fn odom_bytes(stamp: f64, frame: &str, [x, y, z]: [f32; 3]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "header": {"timestamp": stamp, "frame_id": frame},
        "pose": {
            "position": {"x": x, "y": y, "z": z},
            "orientation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}
        }
    }))
    .unwrap()
}

fn verified_cloud(
    publisher: &mut MappingPublisher,
    stamp: f64,
    points: impl IntoIterator<Item = [f32; 3]>,
) {
    publisher
        .ingest_source("odom", &odom_bytes(stamp, "odom", [0.0; 3]))
        .unwrap();
    publisher
        .ingest_source("cloud_world", &cloud_bytes(stamp, points))
        .unwrap();
}

#[test]
fn frame_mismatch_quarantines_cloud_and_restarts_with_verified_geometry() {
    let endpoint = endpoint();
    let mut publisher = MappingPublisher::listen(MappingConfig {
        robot_id: "frame-test".into(),
        run_id: "frame-run".into(),
        frame: "lio".into(),
        listen: endpoint.clone(),
        ..MappingConfig::default()
    })
    .unwrap();
    let client = MappingClient::connect(&endpoint, "frame-test").unwrap();

    let first = [1.0, 2.0, 3.0];
    publisher
        .ingest_source("cloud_world", &cloud_bytes(1.0, [first]))
        .unwrap();
    assert!(
        publisher.commit().is_none(),
        "cloud appeared before odometry confirmed its frame"
    );
    publisher
        .ingest_source("odom", &odom_bytes(1.1, "lio", first))
        .unwrap();
    publisher.publish_pending();
    let running = scene(&client, "frame-run", 1);
    assert_eq!(&*running.map, &[first]);

    let wrong = [90.0, 50.0, 60.0];
    publisher
        .ingest_source("cloud_world", &cloud_bytes(2.0, [wrong]))
        .unwrap();
    assert!(
        publisher.commit().is_none(),
        "future cloud appeared before matching odometry"
    );
    assert!(publisher
        .ingest_source("odom", &odom_bytes(2.0, "other", wrong))
        .is_err());
    publisher
        .ingest_source("cloud_world", &cloud_bytes(2.5, [wrong]))
        .unwrap();
    publisher
        .ingest_source("cloud_world", &cloud_bytes(4.0, [wrong]))
        .unwrap();
    publisher
        .ingest_source("odom", &odom_bytes(1.5, "lio", first))
        .unwrap();
    assert!(
        publisher.commit().is_none(),
        "delayed odometry released quarantined data"
    );
    wait_until(|| {
        client.status() == MappingStatus::Stale
            && client.snapshot().is_some_and(|s| s.sequence == 2)
    });
    let cleared = client.snapshot().unwrap();
    assert!(cleared.identity.revision > running.identity.revision);
    assert!(cleared.map.is_empty() && cleared.scan.is_empty() && cleared.path.is_empty());
    assert!(cleared.pose.is_none());

    let recovered = [3.0, 4.0, 5.0];
    publisher
        .ingest_source("odom", &odom_bytes(3.0, "lio", recovered))
        .unwrap();
    publisher
        .ingest_source("cloud_world", &cloud_bytes(3.0, [recovered]))
        .unwrap();
    publisher.publish_pending();
    let snapshot = scene(&client, "frame-run", 3);
    assert_eq!(&*snapshot.map, &[recovered]);
    assert_eq!(&*snapshot.path, &[recovered]);

    let next = [4.0, 5.0, 6.0];
    publisher
        .ingest_source("cloud_world", &cloud_bytes(4.0, [next]))
        .unwrap();
    publisher
        .ingest_source("odom", &odom_bytes(2.0, "other", wrong))
        .expect("delayed mismatch predates the verified frame");
    publisher
        .ingest_source("odom", &odom_bytes(4.0, "lio", next))
        .unwrap();
    publisher
        .ingest_source("cloud_world", &cloud_bytes(3.5, [wrong]))
        .unwrap();
    publisher
        .ingest_source("odom", &odom_bytes(3.5, "lio", wrong))
        .unwrap();
    publisher.publish_pending();
    let snapshot = scene(&client, "frame-run", 4);
    assert_eq!(snapshot.identity.revision, cleared.identity.revision);
    assert_eq!(&*snapshot.map, &[recovered, next]);
    assert_eq!(&*snapshot.scan, &[next]);
    assert_eq!(snapshot.pose.unwrap().position, next);

    assert!(publisher
        .ingest_source("odom", &odom_bytes(5.0, "other", wrong))
        .is_err());
    wait_until(|| {
        client.status() == MappingStatus::Stale
            && client.snapshot().is_some_and(|s| s.sequence == 5)
    });
    let cleared_again = client.snapshot().unwrap();
    assert!(cleared_again.identity.revision > snapshot.identity.revision);
    assert!(cleared_again.map.is_empty() && cleared_again.pose.is_none());
    publisher.close();
}

#[test]
fn tcp_late_join_gap_revision_and_restart() {
    let endpoint = endpoint();
    let mut config = MappingConfig {
        robot_id: "test-robot".into(),
        run_id: "run-a".into(),
        listen: endpoint.clone(),
        point_budget: PAGE_POINTS + 4,
        voxel_size: 1.0,
        ..MappingConfig::default()
    };
    let mut publisher = MappingPublisher::listen(config.clone()).unwrap();
    verified_cloud(
        &mut publisher,
        1.0,
        (0..PAGE_POINTS + 1).map(|x| [x as f32, 0.0, 1.0]),
    );
    publisher.publish_pending();
    let client = MappingClient::connect(&endpoint, "test-robot").unwrap();
    let first = scene(&client, "run-a", 1);
    assert!(client.last_error().is_none());
    assert_eq!(first.map.len(), PAGE_POINTS + 1);
    assert_eq!(first.map[PAGE_POINTS], [PAGE_POINTS as f32, 0.0, 1.0]);
    assert!(!first.scan.is_empty());

    verified_cloud(&mut publisher, 2.0, [[1.0, 1.0, 1.0]]);
    publisher.publish_pending();
    assert_eq!(
        scene(&client, "run-a", 2).map.last(),
        Some(&[1.0, 1.0, 1.0])
    );

    verified_cloud(&mut publisher, 3.0, [[2.0, 2.0, 2.0]]);
    let missed = publisher.commit().unwrap();
    assert_eq!(missed.sequence, 3);
    verified_cloud(&mut publisher, 4.0, [[3.0, 3.0, 3.0]]);
    publisher.publish_pending();
    let recovered = scene(&client, "run-a", 4);
    assert!(recovered.map.contains(&[2.0, 2.0, 2.0]));
    assert_eq!(recovered.map.last(), Some(&[3.0, 3.0, 3.0]));

    verified_cloud(&mut publisher, 5.0, [[4.0, 4.0, 4.0], [10_000.0, 0.0, 0.0]]);
    publisher.publish_pending();
    let coarse = scene(&client, "run-a", 5);
    assert!(coarse.identity.revision > 0);
    assert!(coarse.map.len() <= PAGE_POINTS + 4);
    assert!(coarse.map.contains(&[10_000.0, 0.0, 0.0]));
    assert!(coarse.map.len() < recovered.map.len());

    publisher.close();
    wait_until(|| client.status() == MappingStatus::Stale);
    assert_eq!(client.snapshot().unwrap().identity.run_id, "run-a");
    config.run_id = "run-b".into();
    let mut publisher = MappingPublisher::listen(config).unwrap();
    wait_until(|| {
        client.status() == MappingStatus::Waiting
            && client
                .snapshot()
                .is_some_and(|s| s.identity.run_id == "run-b" && s.map.is_empty())
    });
    verified_cloud(&mut publisher, 1.0, [[7.0, 6.0, 5.0]]);
    publisher.publish_pending();
    assert_eq!(&*scene(&client, "run-b", 1).map, &[[7.0, 6.0, 5.0]]);
    publisher.close();
}

#[test]
fn input_pose_preserves_height_and_rejects_another_frame() {
    let bytes = br#"{"header":{"timestamp":3.0,"frame_id":"mapping"},"pose":{"position":{"x":1.0,"y":-2.0,"z":3.0},"orientation":{"x":0.0,"y":0.6,"z":0.0,"w":0.8}}}"#;
    let pose = dorobot_nav_bridge::mapping::parse_lio_pose(bytes, "mapping").unwrap();
    assert_eq!(pose.position, [1.0, -2.0, 3.0]);
    assert_eq!(pose.orientation, [0.0, 0.6, 0.0, 0.8]);
    assert!(dorobot_nav_bridge::mapping::parse_lio_pose(bytes, "map").is_err());
}

#[test]
fn dora_observer_publishes_registered_cloud_and_pose() {
    use serde_json::json;
    use std::{
        fs,
        process::{Child, Command, Stdio},
    };

    struct Node(Child, std::path::PathBuf);
    impl Drop for Node {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    let dir = std::env::temp_dir().join(format!("dorobot-map-preview-test-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let endpoint = endpoint();
    let config = dir.join("config.json");
    let inputs = dir.join("inputs.json");
    fs::write(&config, json!({
        "listen": endpoint, "robot_id": "observer-test", "profile": "tracer_fixture", "frame": "lio"
    }).to_string()).unwrap();
    let mut cloud = 1.0_f64.to_le_bytes().to_vec();
    cloud.extend_from_slice(&2u32.to_le_bytes());
    for value in [1.0_f32, 2.0, 3.0, 0.1, 4.0, 5.0, 6.0, 0.2] {
        cloud.extend_from_slice(&value.to_le_bytes());
    }
    let odom = json!({
        "header": {"timestamp": 1.0, "frame_id": "lio"},
        "pose": {
            "position": {"x": 1.0, "y": 2.0, "z": 3.0},
            "orientation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}
        }
    })
    .to_string();
    let events = json!({
        "id": "map_preview",
        "events": [
            {"time_offset_secs": 0.6, "type": "Input", "id": "cloud_world", "data": cloud, "data_type": "UInt8"},
            {"time_offset_secs": 0.65, "type": "Input", "id": "odom", "data": odom},
            {"time_offset_secs": 2.5, "type": "Stop"}
        ]
    });
    fs::write(&inputs, events.to_string()).unwrap();
    let mut node = Node(
        Command::new(env!("CARGO_BIN_EXE_dorobot-map-preview"))
            .arg(config)
            .current_dir(&dir)
            .env_remove("DORA_NODE_CONFIG")
            .env("DORA_TEST_WITH_INPUTS", inputs)
            .env("DORA_TEST_WRITE_OUTPUTS_TO", dir.join("outputs.jsonl"))
            .env("MAPPING_PREVIEW_RUN_ID", "fixture-run")
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
        dir,
    );
    let client = MappingClient::connect(&endpoint, "observer-test").unwrap();
    wait_until(|| {
        client
            .snapshot()
            .is_some_and(|s| s.pose.is_some() && s.map.len() == 2)
    });
    let snapshot = client.snapshot().unwrap();
    assert_eq!(snapshot.identity.run_id, "fixture-run");
    assert_eq!(&*snapshot.map, &[[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
    assert_eq!(&*snapshot.scan, &*snapshot.map);
    assert_eq!(&*snapshot.path, &[[1.0, 2.0, 3.0]]);
    assert_eq!(snapshot.pose.unwrap().position, [1.0, 2.0, 3.0]);
    wait_until(|| node.0.try_wait().unwrap().is_some());
    assert!(node.0.wait().unwrap().success());
}
