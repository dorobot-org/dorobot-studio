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
    publisher.ingest_cloud((0..PAGE_POINTS + 1).map(|x| [x as f32, 0.0, 1.0]));
    publisher.publish_pending();
    let client = MappingClient::connect(&endpoint, "test-robot").unwrap();
    let first = scene(&client, "run-a", 1);
    assert!(client.last_error().is_none());
    assert_eq!(first.map.len(), PAGE_POINTS + 1);
    assert_eq!(first.map[PAGE_POINTS], [PAGE_POINTS as f32, 0.0, 1.0]);
    assert!(!first.scan.is_empty());

    publisher.ingest_cloud([[1.0, 1.0, 1.0]]);
    publisher.publish_pending();
    assert_eq!(
        scene(&client, "run-a", 2).map.last(),
        Some(&[1.0, 1.0, 1.0])
    );

    publisher.ingest_cloud([[2.0, 2.0, 2.0]]);
    let missed = publisher.commit().unwrap();
    assert_eq!(missed.sequence, 3);
    publisher.ingest_cloud([[3.0, 3.0, 3.0]]);
    publisher.publish_pending();
    let recovered = scene(&client, "run-a", 4);
    assert!(recovered.map.contains(&[2.0, 2.0, 2.0]));
    assert_eq!(recovered.map.last(), Some(&[3.0, 3.0, 3.0]));

    publisher.ingest_cloud([[4.0, 4.0, 4.0], [10_000.0, 0.0, 0.0]]);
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
    publisher.ingest_cloud([[7.0, 6.0, 5.0]]);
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
