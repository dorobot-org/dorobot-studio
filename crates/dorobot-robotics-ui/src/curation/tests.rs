use super::*;
use crate::closed_loop::EnvironmentMode;
use crate::unified_orchestration::profile_control_spec;
use crate::unified_orchestration::sim_loopback::{
    append_v3_episodes_parquet, compute_cumulative_v3_stats, encode_rgb8_png,
    upsert_v3_tasks_parquet, write_bytes_atomic, write_parquet_atomic,
};
use arrow_array::{
    builder::{BinaryBuilder, Float32Builder, ListBuilder, StringBuilder, StructBuilder},
    Array, Float64Array, Int64Array, RecordBatch,
};
use arrow_schema::{DataType, Field, Fields, Schema};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::Arc;

fn snapshot_tree_sha256(root: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(base, &p, out);
            } else if p.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                let bytes = fs::read(&p).unwrap();
                let mut h = Sha256::new();
                h.update(&bytes);
                out.insert(rel, format!("{:x}", h.finalize()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn write_synthetic_v3_dataset(
    root: &Path,
    profile_id: &str,
    episodes: usize,
    frames_per_ep: usize,
    include_cams: &[&str],
    inject_nan: bool,
) {
    let spec = profile_control_spec(profile_id).unwrap();
    let jnames: Vec<String> = spec.joint_names.iter().map(|s| s.to_string()).collect();
    let dim = jnames.len();
    let fps = spec.recording_fps;
    let meta_dir = root.join("meta");
    let data_dir = root.join("data/chunk-000");
    fs::create_dir_all(&meta_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let (_, total_tasks) = upsert_v3_tasks_parquet(&meta_dir, "pick_cube").unwrap();
    let png_bytes = encode_rgb8_png(8, 6, &vec![120u8; 8 * 6 * 3]).unwrap();

    let mut prior_frames = 0u64;
    for ep in 0..episodes {
        let mut ep_ids = Vec::with_capacity(frames_per_ep);
        let mut frame_ids = Vec::with_capacity(frames_per_ep);
        let mut global_ids = Vec::with_capacity(frames_per_ep);
        let mut task_ids = Vec::with_capacity(frames_per_ep);
        let mut timestamps = Vec::with_capacity(frames_per_ep);
        let mut sb_state = ListBuilder::new(Float32Builder::new());
        let mut sb_action = ListBuilder::new(Float32Builder::new());

        for f in 0..frames_per_ep {
            ep_ids.push(ep as i64);
            frame_ids.push(f as i64);
            global_ids.push((prior_frames + f as u64) as i64);
            task_ids.push(0i64);
            timestamps.push(f as f64 / fps);
            let frac = f as f32 / (frames_per_ep.max(2) - 1) as f32;
            for j in 0..dim {
                let lo = spec.action_lower[j] as f32;
                let hi = spec.action_upper[j] as f32;
                let mid = 0.5 * (lo + hi);
                let step = (spec.max_delta_per_step[j] as f32 * 0.25).min((hi - lo) * 0.1);
                let mut val = (mid + step * (f as f32 * 0.3 + ep as f32 * 0.1).sin()).clamp(lo, hi);
                if j >= dim.saturating_sub(2) {
                    // Keep the last 2 joints (often grippers or small-step axes) smooth
                    // and strictly within the real profile's max_delta_per_step limit.
                    let span = (hi - lo).min(step * (frames_per_ep.max(2) - 1) as f32);
                    val = (mid - 0.5 * span + span * frac).clamp(lo, hi);
                }
                if inject_nan && ep == 0 && f == 2 && j == 0 {
                    sb_state.values().append_value(f32::NAN);
                } else {
                    sb_state.values().append_value(val);
                }
                sb_action.values().append_value(val);
            }
            sb_state.append(true);
            sb_action.append(true);
        }

        let state_arr = sb_state.finish();
        let action_arr = sb_action.finish();
        let mut fields = vec![
            Field::new("episode_index", DataType::Int64, false),
            Field::new("frame_index", DataType::Int64, false),
            Field::new("index", DataType::Int64, false),
            Field::new("task_index", DataType::Int64, false),
            Field::new("timestamp", DataType::Float64, false),
            Field::new("observation.state", state_arr.data_type().clone(), false),
            Field::new("action", action_arr.data_type().clone(), false),
        ];
        let mut cols: Vec<Arc<dyn Array>> = vec![
            Arc::new(Int64Array::from(ep_ids)),
            Arc::new(Int64Array::from(frame_ids)),
            Arc::new(Int64Array::from(global_ids)),
            Arc::new(Int64Array::from(task_ids)),
            Arc::new(Float64Array::from(timestamps)),
            Arc::new(state_arr),
            Arc::new(action_arr),
        ];
        let mut hf_features = serde_json::Map::new();
        for cam in include_cams {
            let cam_key = format!("observation.images.{cam}");
            let sfields = Fields::from(vec![
                Field::new("bytes", DataType::Binary, true),
                Field::new("path", DataType::Utf8, true),
            ]);
            let mut st_b = StructBuilder::new(
                sfields.clone(),
                vec![Box::new(BinaryBuilder::new()), Box::new(StringBuilder::new())],
            );
            for f in 0..frames_per_ep {
                st_b.field_builder::<BinaryBuilder>(0)
                    .unwrap()
                    .append_value(&png_bytes);
                st_b.field_builder::<StringBuilder>(1)
                    .unwrap()
                    .append_value(format!("images/{cam_key}/episode-{ep:06}/frame-{f:06}.png"));
                st_b.append(true);
            }
            cols.push(Arc::new(st_b.finish()));
            fields.push(Field::new(&cam_key, DataType::Struct(sfields), true));
            hf_features.insert(cam_key, json!({"_type": "Image"}));
        }
        let mut smeta = HashMap::new();
        if !hf_features.is_empty() {
            smeta.insert(
                "huggingface".into(),
                json!({"info": {"features": Value::Object(hf_features)}}).to_string(),
            );
        }
        let schema = Arc::new(Schema::new_with_metadata(fields, smeta));
        let batch = RecordBatch::try_new(schema.clone(), cols).unwrap();
        write_parquet_atomic(&data_dir.join(format!("file-{ep:03}.parquet")), schema, &batch).unwrap();
        append_v3_episodes_parquet(
            &meta_dir,
            ep as i64,
            "pick_cube",
            frames_per_ep as i64,
            0,
            ep as i64,
            prior_frames as i64,
            (prior_frames + frames_per_ep as u64) as i64,
        )
        .unwrap();
        prior_frames += frames_per_ep as u64;
    }

    let stats = compute_cumulative_v3_stats(root).unwrap();
    write_bytes_atomic(&meta_dir.join("stats.json"), &serde_json::to_vec_pretty(&stats).unwrap()).unwrap();

    let mut features = serde_json::Map::new();
    features.insert("observation.state".into(), json!({"dtype": "float32", "shape": [dim], "names": jnames}));
    features.insert("action".into(), json!({"dtype": "float32", "shape": [dim], "names": jnames}));
    features.insert("timestamp".into(), json!({"dtype": "float64", "shape": [1]}));
    features.insert("frame_index".into(), json!({"dtype": "int64", "shape": [1]}));
    features.insert("episode_index".into(), json!({"dtype": "int64", "shape": [1]}));
    features.insert("index".into(), json!({"dtype": "int64", "shape": [1]}));
    features.insert("task_index".into(), json!({"dtype": "int64", "shape": [1]}));
    for cam in include_cams {
        features.insert(
            format!("observation.images.{cam}"),
            json!({"dtype": "image", "shape": [6, 8, 3], "names": ["height", "width", "channels"]}),
        );
    }
    let info = json!({
        "codebase_version": "v3.0",
        "robot_type": profile_id,
        "total_episodes": episodes,
        "total_frames": prior_frames,
        "total_tasks": total_tasks,
        "chunks_size": 1000,
        "data_files_size_in_mb": 100,
        "video_files_size_in_mb": 500,
        "fps": fps,
        "splits": { "train": format!("0:{episodes}") },
        "data_path": "data/chunk-{chunk_index:03d}/file-{file_index:03d}.parquet",
        "video_path": Value::Null,
        "features": Value::Object(features),
    });
    write_bytes_atomic(&meta_dir.join("info.json"), &serde_json::to_vec_pretty(&info).unwrap()).unwrap();
}

#[test]
fn p0_3_non_destructive_curation_and_materialized_release_integrity() {
    let tmp = tempfile::tempdir().unwrap();
    let data_root = tmp.path().join("data");
    let raw_root = data_root.join("sim-vr-pick-raw");
    let releases_root = data_root.join("releases");
    write_synthetic_v3_dataset(
        &raw_root,
        "unitree_g1_23dof_dex1",
        2,
        20,
        &["head_rgb", "left_wrist_rgb", "right_wrist_rgb"],
        false,
    );

    let raw_before = snapshot_tree_sha256(&raw_root);
    let discovered = discover_local_datasets(&data_root, None);
    assert_eq!(discovered.len(), 1);
    assert!(discovered[0].is_latest);

    let ds = LeRobotDataset::open(&raw_root).unwrap();
    let mut overlay = load_or_init_overlay(&data_root, "sim-vr-pick-raw", &raw_root, &ds).unwrap();
    // Disable episode 0; trim episode 1 to [4, 16) = 12 frames.
    overlay.episodes.get_mut(&0).unwrap().enabled = false;
    overlay.episodes.get_mut(&0).unwrap().quality_tags.push("grasp_slip".into());
    let ep1 = overlay.episodes.get_mut(&1).unwrap();
    ep1.trim_start_frame = 4;
    ep1.trim_end_frame = 16;
    ep1.quality_tags.push("clean".into());
    ep1.note = "trimmed idle edges".into();
    ep1.substep_markers.push(SubstepMarker {
        step_id: "grasp".into(),
        label: "Grasp".into(),
        start_frame: 4,
        end_frame: 12,
        status: SubstepStatus::Ok,
    });
    let ep1_data = ds.load_episode(1).unwrap();
    overlay.sync_trim_timestamps(1, &ep1_data.frames);

    let sidecar = save_overlay_sidecar(&data_root, &overlay).unwrap();
    assert!(sidecar.starts_with(data_root.join("curation_overlays")));
    assert!(!sidecar.starts_with(&raw_root));

    let qa = PreTrainQaInspector::inspect(&raw_root, &overlay, "unitree_g1_23dof_dex1").unwrap();
    assert_ne!(qa.overall, QaSeverity::Fail, "unexpected blockers: {:?}", qa.blockers);
    assert_eq!(qa.enabled_episodes, 1);
    assert_eq!(qa.kept_frames, 12);

    let built = MaterializedReleaseBuilder::build(
        &raw_root,
        &releases_root,
        "curated-g1-v1",
        "unitree_g1_23dof_dex1",
        EnvironmentMode::Sim,
        &overlay,
    )
    .unwrap();
    assert!(
        crate::closed_loop::RecordingReleaseAdapter::verify_release_at(
            &built.manifest,
            &built.release_dir
        )
        .is_ok()
    );

    // Raw dataset bytes MUST remain 100% identical before vs after curation & materialization.
    let raw_after = snapshot_tree_sha256(&raw_root);
    assert_eq!(raw_before, raw_after, "raw dataset was mutated!");

    // Materialized release contains only enabled episode 1 trimmed to [4, 16).
    let rel_ds = LeRobotDataset::open(&built.release_dir).unwrap();
    assert_eq!(rel_ds.info.codebase_version, "v3.0");
    assert_eq!(rel_ds.info.total_episodes, 1);
    assert_eq!(rel_ds.info.total_frames, 12);
    let rel_ep = rel_ds.load_episode(0).unwrap();
    assert_eq!(rel_ep.frames.len(), 12);
    assert_eq!(rel_ep.frames[0].frame_index, 0);
    assert!((rel_ep.frames[0].timestamp - 0.0).abs() < 1e-6);

    let prov: Value = serde_json::from_slice(
        &fs::read(built.release_dir.join("meta/dorobot_curation_provenance.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(prov["overlay_sha256"], built.overlay_sha256);
    assert_eq!(prov["excluded_raw_episodes"], json!([0]));
}

#[test]
fn p0_3_qa_gate_blocks_nan_missing_cam_and_raw_drift() {
    let tmp = tempfile::tempdir().unwrap();
    let data_root = tmp.path().join("data");
    let raw_nan = data_root.join("raw-nan");
    write_synthetic_v3_dataset(
        &raw_nan,
        "unitree_g1_23dof_dex1",
        1,
        10,
        &["head_rgb", "left_wrist_rgb", "right_wrist_rgb"],
        true,
    );
    let ds_nan = LeRobotDataset::open(&raw_nan).unwrap();
    let ov_nan = CurationOverlay::default_for_dataset("raw-nan", &raw_nan, &ds_nan).unwrap();
    let qa_nan = PreTrainQaInspector::inspect(&raw_nan, &ov_nan, "unitree_g1_23dof_dex1").unwrap();
    assert_eq!(qa_nan.overall, QaSeverity::Fail);
    assert!(qa_nan.blockers.iter().any(|b| b.contains("finite_values")));
    assert!(MaterializedReleaseBuilder::build(
        &raw_nan,
        &data_root.join("releases"),
        "rel-nan",
        "unitree_g1_23dof_dex1",
        EnvironmentMode::Sim,
        &ov_nan
    )
    .is_err());

    // Missing required wrist camera -> Fail-Closed.
    let raw_nocam = data_root.join("raw-nocam");
    write_synthetic_v3_dataset(&raw_nocam, "unitree_g1_23dof_dex1", 1, 10, &["head_rgb"], false);
    let ds_nc = LeRobotDataset::open(&raw_nocam).unwrap();
    let ov_nc = CurationOverlay::default_for_dataset("raw-nocam", &raw_nocam, &ds_nc).unwrap();
    let qa_nc = PreTrainQaInspector::inspect(&raw_nocam, &ov_nc, "unitree_g1_23dof_dex1").unwrap();
    assert_eq!(qa_nc.overall, QaSeverity::Fail);
    assert!(qa_nc.blockers.iter().any(|b| b.contains("camera_completeness")));

    // Raw fingerprint drift -> validation blocks materialization.
    let raw_drift = data_root.join("raw-drift");
    write_synthetic_v3_dataset(
        &raw_drift,
        "unitree_g1_23dof_dex1",
        1,
        10,
        &["head_rgb", "left_wrist_rgb", "right_wrist_rgb"],
        false,
    );
    let ds_dr = LeRobotDataset::open(&raw_drift).unwrap();
    let mut ov_dr = CurationOverlay::default_for_dataset("raw-drift", &raw_drift, &ds_dr).unwrap();
    // Invalid trim range rejected.
    ov_dr.episodes.get_mut(&0).unwrap().trim_start_frame = 5;
    ov_dr.episodes.get_mut(&0).unwrap().trim_end_frame = 5;
    assert!(ov_dr.validate_against_dataset(&ds_dr).is_err());
    ov_dr.episodes.get_mut(&0).unwrap().trim_start_frame = 0;
    ov_dr.episodes.get_mut(&0).unwrap().trim_end_frame = 10;
    // Mutate raw info.json to simulate external drift.
    let info_path = raw_drift.join("meta/info.json");
    let mut info_txt = fs::read_to_string(&info_path).unwrap();
    info_txt.push('\n');
    fs::write(&info_path, info_txt).unwrap();
    let err = ov_dr.validate_against_dataset(&ds_dr).unwrap_err();
    assert!(err.iter().any(|e| e.contains("fingerprint drifted")));
}

#[test]
fn p0_3_qa_inspector_validates_all_real_robot_profiles() {
    let snap_raw = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/g1_workbench/dorobot_profiles_snapshot.json"),
    )
    .unwrap();
    let snap: Value = serde_json::from_str(&snap_raw).unwrap();
    let profiles = snap["profiles"].as_object().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut checked = 0usize;
    for (pid, _entry) in profiles {
        let Ok(spec) = profile_control_spec(pid) else {
            continue;
        };
        let ds_dir = tmp.path().join(format!("ds-{pid}"));
        write_synthetic_v3_dataset(&ds_dir, pid, 1, 8, spec.required_cameras, false);
        let ds = LeRobotDataset::open(&ds_dir).unwrap();
        let ov = CurationOverlay::default_for_dataset(pid, &ds_dir, &ds).unwrap();
        let qa = PreTrainQaInspector::inspect(&ds_dir, &ov, pid).unwrap();
        assert_ne!(qa.overall, QaSeverity::Fail, "profile {pid} failed QA: {:?}", qa.blockers);
        checked += 1;
    }
    assert!(checked >= 5, "expected real multi-profile coverage, got {checked}");
}

#[test]
fn p0_3_media_reader_embedded_png_and_overview_render_non_blank() {
    let tmp = tempfile::tempdir().unwrap();
    let raw_root = tmp.path().join("ds-render");
    write_synthetic_v3_dataset(
        &raw_root,
        "unitree_g1_23dof_dex1",
        1,
        12,
        &["head_rgb", "left_wrist_rgb", "right_wrist_rgb"],
        false,
    );
    let reader = UnifiedEpisodeMediaReader::open(&raw_root).unwrap();
    let ep_media = reader.load_episode_media(0).unwrap();
    let head_png = ep_media
        .frame_png_bytes("observation.images.head_rgb", 0)
        .expect("embedded PNG must decode");
    assert!(head_png.starts_with(b"\x89PNG\r\n\x1a\n"));

    let ov = CurationOverlay::default_for_dataset("ds-render", &raw_root, reader.dataset()).unwrap();
    let prev = render_curation_joint_curves_rgb8(&ep_media, &ov.episodes[&0], 3, true);
    assert_eq!(prev.width, 960);
    assert_eq!(prev.height, 156);
    assert_eq!(prev.rgb.len(), 960 * 156 * 3);
    let mean = prev.rgb.iter().map(|&b| b as f64).sum::<f64>() / prev.rgb.len() as f64;
    let var = prev
        .rgb
        .iter()
        .map(|&b| {
            let d = b as f64 - mean;
            d * d
        })
        .sum::<f64>()
        / prev.rgb.len() as f64;
    assert!(var.sqrt() > 3.0, "curves render looks blank: std={}", var.sqrt());
}

#[test]
fn red_green_g38_joint_mapping_handles_real_g1_dex1_names_and_synthetic_fallback() {
    let data_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let (robot, is_proxy) =
        dorobot_studio_core::api::robotics::robot_assets::load_robot_for_profile_or_asset(
            &data_root,
            "unitree_g1_23dof_dex1",
            None,
        )
        .unwrap();
    assert!(!is_proxy, "expected real G1+Dex1 URDF");
    let movable: Vec<_> = robot.joints.iter().filter(|j| j.is_movable()).collect();
    assert!(movable.len() > 20);

    // 1. Named exact/suffix + Dex1 normalized [0,1] gripper remap
    let names = vec![
        "left_shoulder_pitch".to_string(),
        "left_elbow_joint".to_string(),
        "left_dex1_gripper".to_string(),
    ];
    let state = vec![0.42f32, 0.55f32, 1.0f32];
    let mapped = map_observation_state_to_movable_joints(&robot, &names, &state);
    assert_eq!(mapped.len(), movable.len());
    let sp_idx = movable
        .iter()
        .position(|j| j.name.to_ascii_lowercase().contains("left_shoulder_pitch"))
        .unwrap();
    assert!((mapped[sp_idx] - 0.42).abs() < 1e-4);
    let el_idx = movable
        .iter()
        .position(|j| j.name.to_ascii_lowercase().contains("left_elbow"))
        .unwrap();
    assert!((mapped[el_idx] - 0.55).abs() < 1e-4);

    // 2. Synthetic joint_0.. fallback keeps humanoid leg joints strictly at 0.0
    let syn_names: Vec<String> = (0..10).map(|i| format!("joint_{i}")).collect();
    let syn_state = vec![0.3f32; 10];
    let syn_mapped = map_observation_state_to_movable_joints(&robot, &syn_names, &syn_state);
    assert_eq!(syn_mapped.len(), movable.len());
    for (idx, j) in movable.iter().enumerate() {
        let l = j.name.to_ascii_lowercase();
        if l.contains("hip") || l.contains("knee") || l.contains("ankle") {
            assert_eq!(syn_mapped[idx], 0.0, "leg joint {} must stay 0.0", j.name);
        }
    }
    assert!(syn_mapped.iter().any(|&v| v.abs() > 0.01));
}

#[test]
fn red_green_pr155_materialize_video_failure_fails_fast_and_cleans_staging_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let data_root = tmp.path().join("data");
    let raw_root = data_root.join("raw-bad-video");
    let releases_root = data_root.join("releases");
    write_synthetic_v3_dataset(
        &raw_root,
        "unitree_g1_23dof_dex1",
        1,
        6,
        &["head_rgb", "left_wrist_rgb", "right_wrist_rgb"],
        false,
    );
    // Replace embedded parquet image layout with a VideoFile reference pointing to a corrupt MP4
    // so QA passes pre-check (file exists) while materialize frame extraction fails.
    let info_path = raw_root.join("meta/info.json");
    let mut info: Value = serde_json::from_slice(&fs::read(&info_path).unwrap()).unwrap();
    info["video_path"] =
        json!("videos/{video_key}/chunk-{chunk_index:03d}/file-{file_index:03d}.mp4");
    for cam in [
        "observation.images.head_rgb",
        "observation.images.left_wrist_rgb",
        "observation.images.right_wrist_rgb",
    ] {
        info["features"][cam]["dtype"] = json!("video");
        let vdir = raw_root.join(format!("videos/{cam}/chunk-000"));
        fs::create_dir_all(&vdir).unwrap();
        fs::write(vdir.join("file-000.mp4"), b"not-a-valid-mp4-video").unwrap();
    }
    fs::write(&info_path, serde_json::to_vec_pretty(&info).unwrap()).unwrap();
    // Rewrite data parquet without embedded image structs so video source is chosen.
    let pq_path = raw_root.join("data/chunk-000/file-000.parquet");
    let file = fs::File::open(&pq_path).unwrap();
    let reader = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap()
        .build()
        .unwrap();
    let batches: Vec<_> = reader.collect::<Result<_, _>>().unwrap();
    let old_schema = batches[0].schema();
    let keep_idx: Vec<usize> = old_schema
        .fields()
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.name().starts_with("observation.images."))
        .map(|(i, _)| i)
        .collect();
    let new_schema = Arc::new(old_schema.project(&keep_idx).unwrap());
    let new_batch = batches[0].project(&keep_idx).unwrap();
    crate::unified_orchestration::sim_loopback::write_parquet_atomic(
        &pq_path,
        new_schema,
        &new_batch,
    )
    .unwrap();

    // Populate meta/episodes parquet video columns so UnifiedEpisodeMediaReader selects VideoFile.
    let ep_pq_path = raw_root.join("meta/episodes/chunk-000/file-000.parquet");
    let ep_file = fs::File::open(&ep_pq_path).unwrap();
    let ep_reader = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(ep_file)
        .unwrap()
        .build()
        .unwrap();
    let ep_batches: Vec<_> = ep_reader.collect::<Result<_, _>>().unwrap();
    let ep_old_schema = ep_batches[0].schema();
    let ep_rows = ep_batches[0].num_rows();
    let mut ep_fields: Vec<arrow_schema::Field> =
        ep_old_schema.fields().iter().map(|f| f.as_ref().clone()).collect();
    let mut ep_cols: Vec<Arc<dyn arrow_array::Array>> = ep_batches[0].columns().to_vec();
    for cam in [
        "observation.images.head_rgb",
        "observation.images.left_wrist_rgb",
        "observation.images.right_wrist_rgb",
    ] {
        ep_fields.push(arrow_schema::Field::new(
            format!("videos/{cam}/chunk_index"),
            arrow_schema::DataType::Int64,
            false,
        ));
        ep_cols.push(Arc::new(arrow_array::Int64Array::from(vec![0i64; ep_rows])));
        ep_fields.push(arrow_schema::Field::new(
            format!("videos/{cam}/file_index"),
            arrow_schema::DataType::Int64,
            false,
        ));
        ep_cols.push(Arc::new(arrow_array::Int64Array::from(vec![0i64; ep_rows])));
        ep_fields.push(arrow_schema::Field::new(
            format!("videos/{cam}/from_timestamp"),
            arrow_schema::DataType::Float64,
            false,
        ));
        ep_cols.push(Arc::new(arrow_array::Float64Array::from(vec![0.0f64; ep_rows])));
        ep_fields.push(arrow_schema::Field::new(
            format!("videos/{cam}/to_timestamp"),
            arrow_schema::DataType::Float64,
            false,
        ));
        ep_cols.push(Arc::new(arrow_array::Float64Array::from(vec![1.0f64; ep_rows])));
    }
    let ep_new_schema = Arc::new(arrow_schema::Schema::new(ep_fields));
    let ep_new_batch =
        arrow_array::RecordBatch::try_new(ep_new_schema.clone(), ep_cols).unwrap();
    crate::unified_orchestration::sim_loopback::write_parquet_atomic(
        &ep_pq_path,
        ep_new_schema,
        &ep_new_batch,
    )
    .unwrap();

    let ds = LeRobotDataset::open(&raw_root).unwrap();
    let ov = CurationOverlay::default_for_dataset("raw-bad-video", &raw_root, &ds).unwrap();
    let err = MaterializedReleaseBuilder::build_with_video_timeout(
        &raw_root,
        &releases_root,
        "rel-bad-vid",
        "unitree_g1_23dof_dex1",
        EnvironmentMode::Sim,
        &ov,
        std::time::Duration::from_secs(2),
    )
    .unwrap_err();
    assert!(
        err.contains("Video frame extraction failed (episode=0, camera="),
        "expected explicit fail-fast video extraction error, got: {err}"
    );
    assert!(
        !releases_root.join("rel-bad-vid").exists(),
        "failed materialize must NOT leave partial release dir"
    );
    let leftovers: Vec<_> = fs::read_dir(&releases_root)
        .map(|rd| rd.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "failed materialize must clean staging dir, leftovers={leftovers:?}"
    );
}
