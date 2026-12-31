//! Immutable LeRobot v3.0 release materializer applying `CurationOverlay` without touching raw data.

use super::media_reader::UnifiedEpisodeMediaReader;
use super::overlay::{overlay_canonical_sha256, sanitize_dataset_slug, CurationOverlay};
use super::qa_inspector::{PreTrainQaInspector, PreTrainQaReport, QaSeverity};
use crate::closed_loop::{
    EnvironmentMode, RecordingReleaseAdapter, ReleaseManifest, RobotProfileId,
};
use crate::unified_orchestration::sim_loopback::{
    append_v3_episodes_parquet, compute_cumulative_v3_stats, upsert_v3_tasks_parquet,
    write_bytes_atomic, write_parquet_atomic,
};
use arrow_array::{
    builder::{BinaryBuilder, Float32Builder, ListBuilder, StringBuilder, StructBuilder},
    Array, Float64Array, Int64Array, RecordBatch,
};
use arrow_schema::{DataType, Field, Fields, Schema};
use chrono::{SecondsFormat, Utc};
use dorobot_studio_core::data::LeRobotDataset;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub(crate) const MATERIALIZE_VIDEO_FRAME_TIMEOUT: Duration = Duration::from_secs(30);
static NEXT_STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

struct StagingDirGuard(Option<PathBuf>);

impl StagingDirGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("staging dir active")
    }

    fn rebind(&mut self, new_path: PathBuf) {
        self.0 = Some(new_path);
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

fn publish_staged_release_with<F>(
    mut staging_guard: StagingDirGuard,
    release_dir: &Path,
    build_manifest: F,
) -> Result<ReleaseManifest, String>
where
    F: FnOnce(&Path) -> Result<ReleaseManifest, String>,
{
    if release_dir.exists() {
        fs::remove_dir(release_dir).map_err(|_| {
            format!(
                "Refusing to overwrite non-empty release directory: {}",
                release_dir.display()
            )
        })?;
    }
    fs::rename(staging_guard.path(), release_dir)
        .map_err(|e| format!("publish staged release directory: {e}"))?;
    staging_guard.rebind(release_dir.to_path_buf());
    let manifest = build_manifest(release_dir)?;
    staging_guard.disarm();
    Ok(manifest)
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[derive(Clone, Debug)]
pub struct MaterializedReleaseResult {
    pub release_dir: PathBuf,
    pub manifest: ReleaseManifest,
    pub overlay_sha256: String,
    pub qa_report: PreTrainQaReport,
}

pub struct MaterializedReleaseBuilder;

impl MaterializedReleaseBuilder {
    pub fn build(
        raw_root: &Path,
        releases_root: &Path,
        release_id: &str,
        profile_id: &str,
        provenance: EnvironmentMode,
        overlay: &CurationOverlay,
    ) -> Result<MaterializedReleaseResult, String> {
        Self::build_with_video_timeout(
            raw_root,
            releases_root,
            release_id,
            profile_id,
            provenance,
            overlay,
            MATERIALIZE_VIDEO_FRAME_TIMEOUT,
        )
    }

    pub(crate) fn build_with_video_timeout(
        raw_root: &Path,
        releases_root: &Path,
        release_id: &str,
        profile_id: &str,
        provenance: EnvironmentMode,
        overlay: &CurationOverlay,
        video_timeout: Duration,
    ) -> Result<MaterializedReleaseResult, String> {
        let clean_release_id = sanitize_dataset_slug(release_id);
        let release_dir = releases_root.join(&clean_release_id);
        let canon_raw = fs::canonicalize(raw_root).unwrap_or_else(|_| raw_root.to_path_buf());
        if let Ok(canon_rel_parent) = fs::canonicalize(releases_root) {
            let candidate = canon_rel_parent.join(&clean_release_id);
            if candidate.starts_with(&canon_raw) {
                return Err(format!(
                    "Refusing to materialize release inside raw dataset directory: {}",
                    candidate.display()
                ));
            }
        } else if release_dir.starts_with(raw_root) {
            return Err(format!(
                "Refusing to materialize release inside raw dataset directory: {}",
                release_dir.display()
            ));
        }

        if release_dir.exists()
            && fs::read_dir(&release_dir)
                .map(|mut rd| rd.next().is_some())
                .unwrap_or(true)
        {
            return Err(format!(
                "Refusing to overwrite non-empty release directory: {}",
                release_dir.display()
            ));
        }

        let robot = RobotProfileId::from_profile_id(profile_id)
            .ok_or_else(|| format!("Unsupported robot profile_id: {profile_id}"))?;
        let ds = LeRobotDataset::open(raw_root)
            .map_err(|e| format!("Cannot open raw dataset {}: {e}", raw_root.display()))?;
        overlay
            .validate_against_dataset(&ds)
            .map_err(|errs| format!("Overlay validation failed: {}", errs.join("; ")))?;

        let qa_report = PreTrainQaInspector::inspect(raw_root, overlay, profile_id)?;
        if qa_report.overall == QaSeverity::Fail {
            return Err(format!(
                "Pre-train QA gate failed: {}",
                qa_report.blockers.join("; ")
            ));
        }

        fs::create_dir_all(releases_root).map_err(|e| format!("create releases root: {e}"))?;
        let staging_seq = NEXT_STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging_path = releases_root.join(format!(
            ".{clean_release_id}.staging-{}-{staging_seq}",
            std::process::id()
        ));
        if staging_path.exists() {
            let _ = fs::remove_dir_all(&staging_path);
        }
        let staging_guard = StagingDirGuard::new(staging_path);
        let staging_dir = staging_guard.path().to_path_buf();

        let reader = UnifiedEpisodeMediaReader::open(raw_root)?;
        let meta_dir = staging_dir.join("meta");
        fs::create_dir_all(&meta_dir).map_err(|e| format!("create meta dir: {e}"))?;

        let raw_task_label = ds
            .tasks
            .first()
            .map(|t| t.task.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| overlay.dataset_id.clone());

        let mut included_episodes: Vec<Value> = Vec::new();
        let mut excluded_raw_episodes: Vec<u64> = Vec::new();
        let mut prior_total_frames = 0u64;
        let mut new_ep_index = 0u64;
        let mut joint_names: Vec<String> = Vec::new();
        let mut cam_shapes: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut total_tasks = 1usize;

        for meta in &ds.episodes {
            let Some(cur) = overlay.episodes.get(&meta.episode_index) else {
                excluded_raw_episodes.push(meta.episode_index);
                continue;
            };
            if !cur.enabled {
                excluded_raw_episodes.push(meta.episode_index);
                continue;
            }
            let ep_media = reader.load_episode_media(meta.episode_index)?;
            if joint_names.is_empty() {
                joint_names = ep_media.joint_names.clone();
            }
            let start = cur.trim_start_frame as usize;
            let end = (cur.trim_end_frame as usize).min(ep_media.frames.len());
            if end <= start + 1 {
                return Err(format!(
                    "Episode {} kept slice [{start}, {end}) has < 2 frames",
                    meta.episode_index
                ));
            }
            let kept = &ep_media.frames[start..end];
            let chunk_idx = new_ep_index / 1000;
            let file_idx = new_ep_index % 1000;
            let data_dir = staging_dir.join(format!("data/chunk-{chunk_idx:03}"));
            fs::create_dir_all(&data_dir).map_err(|e| format!("create data dir: {e}"))?;

            let (task_index, tt) = upsert_v3_tasks_parquet(&meta_dir, &raw_task_label)?;
            total_tasks = tt;

            let n = kept.len();
            let t0 = kept[0].timestamp;
            let mut ep_ids = Vec::with_capacity(n);
            let mut frame_ids = Vec::with_capacity(n);
            let mut global_ids = Vec::with_capacity(n);
            let mut task_ids = Vec::with_capacity(n);
            let mut timestamps = Vec::with_capacity(n);
            let mut state_builder = ListBuilder::new(Float32Builder::new());
            let mut action_builder = ListBuilder::new(Float32Builder::new());

            for (local_i, f) in kept.iter().enumerate() {
                ep_ids.push(new_ep_index as i64);
                frame_ids.push(local_i as i64);
                global_ids.push((prior_total_frames + local_i as u64) as i64);
                task_ids.push(task_index);
                timestamps.push((f.timestamp - t0).max(0.0));
                for &v in &f.state {
                    state_builder.values().append_value(v);
                }
                state_builder.append(true);
                for &v in &f.action {
                    action_builder.values().append_value(v);
                }
                action_builder.append(true);
            }

            let state_arr = state_builder.finish();
            let action_arr = action_builder.finish();
            let mut schema_fields = vec![
                Field::new("episode_index", DataType::Int64, false),
                Field::new("frame_index", DataType::Int64, false),
                Field::new("index", DataType::Int64, false),
                Field::new("task_index", DataType::Int64, false),
                Field::new("timestamp", DataType::Float64, false),
                Field::new("observation.state", state_arr.data_type().clone(), false),
                Field::new("action", action_arr.data_type().clone(), false),
            ];
            let mut columns: Vec<Arc<dyn Array>> = vec![
                Arc::new(Int64Array::from(ep_ids)),
                Arc::new(Int64Array::from(frame_ids)),
                Arc::new(Int64Array::from(global_ids)),
                Arc::new(Int64Array::from(task_ids)),
                Arc::new(Float64Array::from(timestamps)),
                Arc::new(state_arr),
                Arc::new(action_arr),
            ];

            let mut hf_features = serde_json::Map::new();
            for cam_key in ep_media.camera_sources.keys() {
                let shape = ds
                    .info
                    .features
                    .get(cam_key)
                    .and_then(|f| {
                        if f.shape.len() >= 2 {
                            Some((f.shape[0], f.shape[1]))
                        } else {
                            None
                        }
                    })
                    .unwrap_or((480, 640));
                cam_shapes.entry(cam_key.clone()).or_insert(shape);

                let struct_fields = Fields::from(vec![
                    Field::new("bytes", DataType::Binary, true),
                    Field::new("path", DataType::Utf8, true),
                ]);
                let mut sb = StructBuilder::new(
                    struct_fields.clone(),
                    vec![
                        Box::new(BinaryBuilder::new()),
                        Box::new(StringBuilder::new()),
                    ],
                );
                for local_i in 0..n {
                    let raw_local_idx = start + local_i;
                    if let Some(png) =
                        ep_media.frame_png_bytes_for_materialize(cam_key, raw_local_idx, video_timeout)?
                    {
                        let rel_path = format!(
                            "images/{cam_key}/episode-{new_ep_index:06}/frame-{local_i:06}.png"
                        );
                        sb.field_builder::<BinaryBuilder>(0)
                            .unwrap()
                            .append_value(&png);
                        sb.field_builder::<StringBuilder>(1)
                            .unwrap()
                            .append_value(&rel_path);
                        sb.append(true);
                    } else {
                        sb.field_builder::<BinaryBuilder>(0).unwrap().append_null();
                        sb.field_builder::<StringBuilder>(1).unwrap().append_null();
                        sb.append(false);
                    }
                }
                let img_arr = sb.finish();
                schema_fields.push(Field::new(
                    cam_key,
                    DataType::Struct(struct_fields),
                    true,
                ));
                columns.push(Arc::new(img_arr));
                hf_features.insert(cam_key.clone(), json!({"_type": "Image"}));
            }

            let mut schema_meta = HashMap::new();
            if !hf_features.is_empty() {
                schema_meta.insert(
                    "huggingface".to_string(),
                    json!({"info": {"features": Value::Object(hf_features)}}).to_string(),
                );
            }
            let schema = Arc::new(Schema::new_with_metadata(schema_fields, schema_meta));
            let batch = RecordBatch::try_new(schema.clone(), columns).map_err(|e| e.to_string())?;
            let pq_path = data_dir.join(format!("file-{file_idx:03}.parquet"));
            write_parquet_atomic(&pq_path, schema, &batch)?;

            append_v3_episodes_parquet(
                &meta_dir,
                new_ep_index as i64,
                &raw_task_label,
                n as i64,
                chunk_idx as i64,
                file_idx as i64,
                prior_total_frames as i64,
                (prior_total_frames + n as u64) as i64,
            )?;

            included_episodes.push(json!({
                "raw_episode_index": meta.episode_index,
                "release_episode_index": new_ep_index,
                "trim_start_frame": start,
                "trim_end_frame": end,
                "kept_frames": n,
                "quality_tags": cur.quality_tags,
                "note": cur.note,
            }));

            prior_total_frames += n as u64;
            new_ep_index += 1;
        }

        if new_ep_index == 0 || prior_total_frames == 0 {
            return Err("Materialized release has zero kept episodes/frames".into());
        }

        let stats_json = compute_cumulative_v3_stats(&staging_dir)?;
        write_bytes_atomic(
            &meta_dir.join("stats.json"),
            &serde_json::to_vec_pretty(&stats_json).map_err(|e| e.to_string())?,
        )?;

        let dim = joint_names.len() as u64;
        let mut features = serde_json::Map::new();
        features.insert(
            "observation.state".into(),
            json!({"dtype": "float32", "shape": [dim], "names": joint_names}),
        );
        features.insert(
            "action".into(),
            json!({"dtype": "float32", "shape": [dim], "names": joint_names}),
        );
        features.insert("timestamp".into(), json!({"dtype": "float64", "shape": [1]}));
        features.insert("frame_index".into(), json!({"dtype": "int64", "shape": [1]}));
        features.insert("episode_index".into(), json!({"dtype": "int64", "shape": [1]}));
        features.insert("index".into(), json!({"dtype": "int64", "shape": [1]}));
        features.insert("task_index".into(), json!({"dtype": "int64", "shape": [1]}));
        for (cam_key, (h, w)) in &cam_shapes {
            features.insert(
                cam_key.clone(),
                json!({
                    "dtype": "image",
                    "shape": [h, w, 3],
                    "names": ["height", "width", "channels"]
                }),
            );
        }
        let info = json!({
            "codebase_version": "v3.0",
            "robot_type": profile_id.trim(),
            "total_episodes": new_ep_index,
            "total_frames": prior_total_frames,
            "total_tasks": total_tasks,
            "chunks_size": 1000,
            "data_files_size_in_mb": 100,
            "video_files_size_in_mb": 500,
            "fps": ds.info.fps,
            "splits": { "train": format!("0:{new_ep_index}") },
            "data_path": "data/chunk-{chunk_index:03d}/file-{file_index:03d}.parquet",
            "video_path": Value::Null,
            "features": Value::Object(features),
        });
        write_bytes_atomic(
            &meta_dir.join("info.json"),
            &serde_json::to_vec_pretty(&info).map_err(|e| e.to_string())?,
        )?;

        let overlay_sha256 = overlay_canonical_sha256(overlay);
        let curation_prov = json!({
            "schema_version": "dorobot.curation_provenance/v1",
            "raw_dataset_root": raw_root,
            "raw_fingerprint_sha256": overlay.raw_fingerprint_sha256,
            "overlay_schema_version": overlay.schema_version,
            "overlay_sha256": overlay_sha256,
            "included_episodes": included_episodes,
            "excluded_raw_episodes": excluded_raw_episodes,
            "kept_frames": prior_total_frames,
            "trimmed_frames": qa_report.trimmed_frames,
            "qa_overall": qa_report.overall,
            "materialized_at_utc": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        });
        write_bytes_atomic(
            &meta_dir.join("dorobot_curation_provenance.json"),
            &serde_json::to_vec_pretty(&curation_prov).map_err(|e| e.to_string())?,
        )?;

        let qa = RecordingReleaseAdapter::compute_dataset_qa(&staging_dir, profile_id)
            .map_err(|e| format!("Post-materialize QA failed: {e}"))?;
        qa.validate(RecordingReleaseAdapter::DEFAULT_MAX_DROP_PCT)
            .map_err(|errs| format!("Post-materialize QA failed: {}", errs.join("; ")))?;
        let manifest = publish_staged_release_with(staging_guard, &release_dir, |dir| {
            RecordingReleaseAdapter::build_release_for_profile(
                dir,
                &clean_release_id,
                robot,
                profile_id,
                provenance,
                qa,
            )
            .map_err(|e| format!("Release manifest build failed: {e}"))
        })?;

        Ok(MaterializedReleaseResult {
            release_dir,
            manifest,
            overlay_sha256,
            qa_report,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_green_pr155_publish_cleans_release_dir_when_manifest_build_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let release_dir = tmp.path().join("rel-atomic");
        let staging_1 = tmp.path().join(".staging-1");
        fs::create_dir_all(staging_1.join("meta")).unwrap();
        fs::write(staging_1.join("meta/info.json"), b"{}").unwrap();

        let err = publish_staged_release_with(
            StagingDirGuard::new(staging_1),
            &release_dir,
            |_| Err("simulated manifest build failure".into()),
        )
        .unwrap_err();
        assert!(err.contains("simulated manifest build failure"));
        assert!(
            !release_dir.exists(),
            "release_dir must be cleaned up when manifest build fails"
        );

        // Retry with the same release_dir succeeds because no partial dir remained.
        let staging_2 = tmp.path().join(".staging-2");
        fs::create_dir_all(staging_2.join("meta")).unwrap();
        fs::write(staging_2.join("meta/info.json"), b"{}").unwrap();
        let fake_manifest = ReleaseManifest {
            schema_version: "dorobot.closed_loop.release/v1".into(),
            release_id: "rel-atomic".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            format: crate::closed_loop::DatasetFormat::LeRobotV3,
            cloud_records: vec![],
            dataset_root: release_dir.clone(),
            files: std::collections::BTreeMap::new(),
            bundle_sha256: "0".repeat(64),
            qa: crate::closed_loop::QaMetrics {
                total_frames: 0,
                dropped_frames: 0,
                missing_camera_frames: 0,
                actual_hz: 30.0,
                target_hz: 30.0,
            },
            created_at_utc: "2026-01-01T00:00:00.000Z".into(),
        };
        let built = publish_staged_release_with(
            StagingDirGuard::new(staging_2),
            &release_dir,
            |_| Ok(fake_manifest.clone()),
        )
        .expect("retry publish into same release_dir must succeed");
        assert_eq!(built.release_id, "rel-atomic");
        assert!(release_dir.join("meta/info.json").is_file());
    }
}
