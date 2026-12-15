use super::*;
use std::time::{Duration, Instant};
const URDF: &str = r#"<robot name="sample"><link name="base"><visual><geometry><mesh filename="meshes/part.stl"/></geometry></visual></link><link name="tool"/><joint name="slide" type="prismatic"><parent link="base"/><child link="tool"/><axis xyz="1 0 0"/><limit lower="0" upper="1" effort="3" velocity="1"/></joint><ros2_control name="sample_control" type="system"><hardware><plugin>not/executed</plugin></hardware><joint name="slide"><command_interface name="position"/><state_interface name="position"/></joint><sensor name="camera"><state_interface name="image"/></sensor></ros2_control><gazebo reference="tool"><sensor name="eye" type="camera"><camera><image><width>320</width><height>240</height></image></camera></sensor></gazebo></robot>"#;
const STL:&str="solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n";
fn meta(id: &str) -> ResourceMeta {
    ResourceMeta {
        reference: ResourceRef {
            id: id.into(),
            version: 1,
        },
        name: id.into(),
        description: String::new(),
    }
}
fn fixture() -> (tempfile::TempDir, PathBuf, RobotImportRequest) {
    let root = crate::runtime::root().join("tmp/robot-manager-tests");
    fs::create_dir_all(&root).unwrap();
    let temp = tempfile::Builder::new()
        .prefix("case-")
        .tempdir_in(root)
        .unwrap();
    let package = temp.path().join("description");
    fs::create_dir_all(package.join("meshes")).unwrap();
    fs::write(package.join("model.urdf"), URDF).unwrap();
    fs::write(package.join("meshes/part.stl"), STL).unwrap();
    fs::write(package.join("model.srdf"),"<robot name=\"sample\"><group name=\"arm\"><joint name=\"slide\"/></group><disable_collisions link1=\"base\" link2=\"tool\" reason=\"Adjacent\"/></robot>").unwrap();
    fs::write(package.join("LICENSE"), "Fixture only").unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let request = RobotImportRequest {
        meta: meta("fixture.robot"),
        package_root: package.clone(),
        urdf: package.join("model.urdf"),
        srdf: Some(package.join("model.srdf")),
        category: "mobile_manipulator".into(),
        source: "isolated fixture".into(),
        license: "Fixture".into(),
    };
    (temp, data, request)
}
#[test]
fn preserves_original_metadata_and_loads_real_mesh_without_qualifying_adapters() {
    let (_temp, data, request) = fixture();
    let asset = import(&data, request.clone()).unwrap();
    assert!(asset.import.available && asset.preview.available);
    assert!(!asset.simulation.available && !asset.training.available);
    assert_eq!(
        fs::read_to_string(data.join(&asset.archive).join(&asset.urdf)).unwrap(),
        URDF
    );
    assert_eq!(asset.joints.len(), 1);
    assert_eq!(asset.semantic_groups.len(), 2);
    assert_eq!(asset.control_interfaces.len(), 1);
    assert_eq!(asset.sensors.len(), 2);
    let preview = load_preview(&data, &asset).unwrap();
    assert_eq!(preview.links.len(), 2);
    assert!(preview.links[0].mesh_data.is_some());
    let manifest: Value = serde_json::from_slice(
        &fs::read(data.join("imports/robot-records/fixture.robot/1.json")).unwrap(),
    )
    .unwrap();
    assert!(!manifest["archive"].as_str().unwrap().contains(':'));
    assert_eq!(
        import(&data, request).unwrap().content_sha256,
        asset.content_sha256
    );
}
#[test]
fn missing_mesh_imports_description_but_never_claims_complete_preview() {
    let (_temp, data, request) = fixture();
    fs::remove_file(request.package_root.join("meshes/part.stl")).unwrap();
    let asset = import(&data, request).unwrap();
    assert!(asset.import.available);
    assert!(!asset.preview.available);
    assert!(asset.preview.missing[0].contains("Missing"));
}
#[test]
fn rejects_bad_tree_entities_xacro_nonfinite_and_wrong_srdf() {
    for text in ["<!DOCTYPE robot [<!ENTITY x SYSTEM 'file:///invalid'>]><robot name='x'/>","<robot name='${name}'/>","<robot name='x'><link name='a'/><link name='b'/></robot>","<robot name='x'><link name='a'><visual><geometry><sphere radius='NaN'/></geometry></visual></link></robot>"] {
        let (_temp,data,request)=fixture();fs::write(&request.urdf,text).unwrap();assert!(import(&data,request).is_err(),"{text}");
    }
    let (_temp, data, request) = fixture();
    fs::write(request.srdf.as_ref().unwrap(), "<robot name='different'/>").unwrap();
    assert!(import(&data, request).unwrap_err().contains("SRDF"));
}
#[test]
fn resource_resolution_confines_paths_and_resolves_standard_package_uri() {
    let (_temp, data, request) = fixture();
    let root = real_path(&request.package_root).unwrap();
    let urdf = root.join("model.urdf");
    assert!(
        resource_path(&root, &urdf, "../outside.stl", &BTreeMap::new())
            .unwrap_err()
            .contains("escapes")
    );
    assert!(resource_path(
        &root,
        &urdf,
        "https://example.invalid/a.stl",
        &BTreeMap::new()
    )
    .is_err());
    assert!(resource_path(&root, &urdf, "C:/outside.stl", &BTreeMap::new()).is_err());
    assert!(resource_path(
        &root,
        &urdf,
        "package://description/meshes/part.stl",
        &BTreeMap::new()
    )
    .is_ok());
    let mut request = request;
    request.urdf = data.join("foreign.urdf");
    fs::write(&request.urdf, URDF).unwrap();
    assert!(import(&data, request).unwrap_err().contains("escapes"));
}
#[test]
fn package_xml_name_resolves_renamed_ros_repository_and_rejects_duplicates() {
    let (_temp, data, request) = fixture();
    fs::write(
        request.package_root.join("package.xml"),
        "<package><name>actual_description</name></package>",
    )
    .unwrap();
    fs::write(
        &request.urdf,
        URDF.replace(
            "meshes/part.stl",
            "package://actual_description/meshes/part.stl",
        ),
    )
    .unwrap();
    assert!(import(&data, request.clone()).unwrap().preview.available);
    fs::create_dir(request.package_root.join("duplicate")).unwrap();
    fs::write(
        request.package_root.join("duplicate/package.xml"),
        "<package><name>actual_description</name></package>",
    )
    .unwrap();
    assert!(import(&data, request)
        .unwrap_err()
        .contains("Duplicate package"));
}
#[test]
fn rejects_over_limit_file_without_reading_it_and_integrity_changes() {
    let (_temp, data, request) = fixture();
    let file = fs::File::create(request.package_root.join("large")).unwrap();
    file.set_len(MAX_FILE + 1).unwrap();
    assert!(import(&data, request.clone())
        .unwrap_err()
        .contains("limit"));
    fs::remove_file(request.package_root.join("large")).unwrap();
    let asset = import(&data, request).unwrap();
    fs::write(data.join(&asset.archive).join("meshes/part.stl"), "changed").unwrap();
    assert!(load_preview(&data, &asset)
        .err()
        .unwrap()
        .contains("integrity"));
}
#[test]
fn symlink_or_junction_is_rejected_by_the_shared_path_guard() {
    let (_temp, _data, request) = fixture();
    let meta = fs::metadata(&request.package_root).unwrap();
    assert!(!linked(&meta));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            request.package_root.join("LICENSE"),
            request.package_root.join("link"),
        )
        .unwrap();
        assert!(real_path(&request.package_root.join("link")).is_err());
    }
    #[cfg(windows)]
    {
        use std::process::Command;
        let root = real_path(&request.package_root).unwrap();
        let link = root.join("linked-directory");
        let target = root.join("meshes");
        // Isolated fixture only, both final absolute targets stay inside this case.
        let normal = |path: &Path| {
            path.to_string_lossy()
                .strip_prefix(r"\\?\")
                .unwrap_or(&path.to_string_lossy())
                .replace('/', "\\")
        };
        let result = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(normal(&link))
            .arg(normal(&target))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(real_path(&link).is_err());
        assert!(real_path(&link.join("part.stl")).is_err());
        fs::remove_dir(link).unwrap();
    }
}
fn wait(service: &mut RoboticsService, ready: impl Fn(&RoboticsSnapshot) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        service.poll();
        if ready(&service.state) {
            return;
        }
        assert!(Instant::now() < deadline, "{}", service.state.status);
        std::thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn real_service_import_configuration_single_robot_binding_and_restart_are_offline() {
    let (_temp, data, request) = fixture();
    let mut config = RuntimeConfig::default();
    config.data_root = data;
    config.worker_program = None;
    let mut service = RoboticsService::new(config.clone());
    service.dispatch(RoboticsIntent::ImportRobot(request));
    wait(&mut service, |s| {
        s.robot_import
            .as_ref()
            .is_some_and(|i| i.phase == "completed")
    });
    service.dispatch(RoboticsIntent::ConfigureRobot(RobotConfigurationRequest {
        meta: meta("configuration"),
        asset: meta("fixture.robot").reference,
        base_mode: BaseMode::Fixed,
        scene: Some(meta("scene")),
    }));
    wait(&mut service, |s| s.resources.scenes.contains_key("scene@1"));
    let scene = &service.state.resources.scenes["scene@1"];
    assert_eq!(scene.principal_device.key(), "configuration@1");
    let task = TaskDefinition {
        meta: meta("task"),
        scene: scene.meta.reference.clone(),
        contract: scene.contract.clone(),
        call_schema: serde_json::json!({}),
        conditions: SuccessConditions::default(),
        configuration: serde_json::json!({}),
    };
    service.dispatch(RoboticsIntent::SaveTask(task));
    wait(&mut service, |s| s.resources.tasks.contains_key("task@1"));
    service.dispatch(RoboticsIntent::SetRobotArchived {
        asset: meta("fixture.robot").reference,
        archived: true,
    });
    wait(&mut service, |s| {
        s.resources
            .archived_robot_assets
            .contains("fixture.robot@1")
    });
    assert!(service
        .state
        .resources
        .devices
        .contains_key("configuration@1"));
    assert!(service.state.resources.tasks.contains_key("task@1"));
    assert!(data_files_exist(&service.state));
    service.dispatch(RoboticsIntent::SetRobotArchived {
        asset: meta("fixture.robot").reference,
        archived: false,
    });
    wait(&mut service, |s| {
        s.resources.archived_robot_assets.is_empty()
    });
    let mut false_g1 = service.state.resources.devices["configuration@1"].clone();
    false_g1.meta = meta("fake");
    false_g1.contract.robot_profile = "g1u1-fixed-dex1-3cam".into();
    service.dispatch(RoboticsIntent::SaveDevice(false_g1));
    wait(&mut service, |s| s.status.contains("cannot claim"));
    assert!(!service.state.resources.devices.contains_key("fake@1"));
    let mut job:JobRequest=serde_json::from_value(serde_json::json!({"operation":"load_scene","scene":{"id":"scene","version":1},"parameters":{}})).unwrap();
    job.robot_id = Some("configuration".into());
    let before = service.state.revision;
    service.dispatch(RoboticsIntent::SubmitJob(job));
    wait(&mut service, |s| s.revision > before);
    assert!(service.state.status.contains("description/preview only"));
    assert!(service.state.jobs.is_empty());
    assert!(service.state.controller_owners.is_empty());
    service.shutdown();
    let mut restored = RoboticsService::new(config);
    wait(&mut restored, |s| s.resources.robot_assets.len() == 1);
    assert_eq!(
        restored.state.resources.tasks["task@1"].scene.key(),
        "scene@1"
    );
    restored.shutdown();
}
fn data_files_exist(s: &RoboticsSnapshot) -> bool {
    s.resources
        .robot_assets
        .values()
        .all(|a| s.data_root.join(&a.archive).join(&a.urdf).is_file())
}
#[test]
fn immutable_revisions_have_independent_records_and_atomic_manifest_integrity() {
    let (_temp, data, request) = fixture();
    let first = import(&data, request.clone()).unwrap();
    let mut next = request.clone();
    next.meta.reference.version = 2;
    next.meta.name = "Renamed v2".into();
    let second = import(&data, next).unwrap();
    assert_eq!(first.content_sha256, second.content_sha256);
    assert!(data
        .join("imports/robot-records/fixture.robot/1.json")
        .is_file());
    assert!(data
        .join("imports/robot-records/fixture.robot/2.json")
        .is_file());
    fs::write(
        data.join(format!("imports/robots/{}.json", first.content_sha256)),
        b"{",
    )
    .unwrap();
    assert!(import(&data, request)
        .unwrap_err()
        .contains("manifest is incomplete"));
}
#[test]
fn unrelated_robot_catalog_is_shared_in_snapshots_and_absent_from_worker_payload() {
    let (_temp, data, request) = fixture();
    let asset = std::sync::Arc::new(import(&data, request).unwrap());
    let mut store = ResourceStore::default();
    let baseline = serde_json::to_vec(&store.worker_resources()).unwrap();
    for index in 0..20 {
        store
            .robot_assets
            .insert(format!("robot-{index}@1"), asset.clone());
    }
    let snapshot = store.clone();
    assert!(std::sync::Arc::ptr_eq(
        &store.robot_assets["robot-0@1"],
        &snapshot.robot_assets["robot-0@1"]
    ));
    assert_eq!(
        serde_json::to_vec(&store.worker_resources()).unwrap(),
        baseline
    );
    assert_eq!(
        serde_json::from_slice::<ResourceStore>(&serde_json::to_vec(&store).unwrap())
            .unwrap()
            .robot_assets
            .len(),
        20
    );
}
#[test]
fn directory_enumeration_is_bounded_even_when_entries_are_empty_directories() {
    let (_temp, data, request) = fixture();
    for index in 0..8193 {
        fs::create_dir(request.package_root.join(format!("empty-{index}"))).unwrap();
    }
    assert!(import(&data, request).unwrap_err().contains("entry limit"));
}
#[test]
#[ignore = "Explicit local bundled G1 CPU mesh import; never starts simulation or a service"]
fn bundled_g1_description_import_and_real_mesh_preview() {
    let project = crate::runtime::root();
    let source=project.join(".cache/robot-profiles/g1-23dof-custom/d25553986e318d84baab5f946de8639b99ace04c0726f10a2e934a0a3c38bf15");
    let root =
        project.join("tmp/robotics/migration-verification-20261201/robot-manager/bundled-g1");
    fs::create_dir_all(&root).unwrap();
    let urdf = source.join("g1_23_custom.urdf");
    let original = fs::read(&urdf).unwrap();
    assert_eq!(
        hash(&original).to_uppercase(),
        "700F338593768FC2E95C216BDF7206779B52BA4334EB911B02BCAFE8CDDD42DC"
    );
    let asset=import(&root,RobotImportRequest {meta:meta("bundled.g1-23.description"),package_root:source,urdf,srdf:None,category:"humanoid".into(),source:"Current prepared G1-23 custom assembly d25553986e318d84baab5f946de8639b99ace04c0726f10a2e934a0a3c38bf15; source retained".into(),license:"See original prepared assembly notices; not reclassified by importer".into()}).unwrap();
    let model = load_preview(&root, &asset).unwrap();
    assert!(asset.preview.available, "{:?}", asset.preview.missing);
    assert!(model.links.len() > 20);
    assert!(model.links.iter().filter(|l| l.mesh_data.is_some()).count() > 10);
    assert_eq!(
        fs::read(root.join(&asset.archive).join(&asset.urdf)).unwrap(),
        original
    );
    fs::write(root.join("receipt.json"),serde_json::to_vec_pretty(&serde_json::json!({"passed":true,"description":asset,"loaded_links":model.links.len(),"visual_links":model.links.iter().filter(|l|l.mesh_data.is_some()).count(),"source_urdf_sha256":hash(&original),"original_xml_unchanged":true,"physics_or_training_started":false})).unwrap()).unwrap();
}
