use dviz_protocol::mapping::{MapIdentity, MapKind, MapMetadata, MapPacket, MapPose};

fn update() -> MapPacket {
    MapPacket {
        identity: MapIdentity {
            robot_id: "tracer".into(),
            run_id: "run-1".into(),
            frame: "lio".into(),
            revision: 0,
        },
        sequence: 2,
        metadata: MapMetadata {
            profile: "tracer".into(),
            cloud_hz: 10.0,
            odom_hz: 10.0,
            point_budget: 100_000,
            voxel_size: 0.15,
            source_age_ms: 0,
        },
        kind: MapKind::Update {
            snapshot_required: false,
        },
        pose: Some(MapPose {
            position: [1.0, 2.0, 3.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        map: vec![[1.25, -4.0, 0.0]],
        scan: Some(vec![[0.0, 2.0, 3.0]]),
        path: Some(vec![[0.0, 0.0, 1.0]]),
    }
}

#[test]
fn uses_little_endian_xyz_for_each_layer() {
    let packet = update();
    let bytes = packet.encode();
    let (_, binary) = dviz_protocol::parse_message(&bytes).unwrap();
    let first_point = [
        1.25_f32.to_le_bytes(),
        (-4.0_f32).to_le_bytes(),
        0.0_f32.to_le_bytes(),
    ]
    .concat();
    assert_eq!(&binary.unwrap()[..12], &first_point);
    assert_eq!(MapPacket::decode(&bytes), Some(packet));
}

#[test]
fn refuses_invalid_xyz_and_wrong_binary_length() {
    let mut bytes = update().encode();
    bytes.push(0);
    assert!(MapPacket::decode(&bytes).is_none());
    bytes.pop();
    bytes.pop();
    assert!(MapPacket::decode(&bytes).is_none());
    let mut packet = update();
    packet.map[0][2] = f32::NAN;
    assert!(MapPacket::decode(&packet.encode()).is_none());
}

#[test]
fn refuses_bad_page_manifest_and_wildcard_robot() {
    let mut packet = update();
    packet.kind = MapKind::Page {
        index: 0,
        pages: 2,
        points: 1,
    };
    assert!(MapPacket::decode(&packet.encode()).is_none());
    assert!(dviz_protocol::mapping::updates_key("*").is_none());
    assert!(dviz_protocol::mapping::snapshot_key("alpha/beta").is_none());
}
