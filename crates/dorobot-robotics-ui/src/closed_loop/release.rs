//! Immutable dataset release adapter (`Stage ② Collect & QA -> Stage ③ Train`).
//!
//! Validates frame-drop/camera integrity metrics, computes full 64-character
//! lowercase SHA-256 digests across dataset files (tamper-evident integrity,
//! not cryptographic authentication), and fails closed on missing files or tampering.

use super::{is_valid_sha256_hex, CloudRecordRef, DatasetFormat, EnvironmentMode, RobotProfileId};
use dorobot_studio_core::collection_task_client::CloudRecord;
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QaMetrics {
    pub total_frames: u64,
    pub dropped_frames: u64,
    pub missing_camera_frames: u64,
    pub actual_hz: f64,
    pub target_hz: f64,
}

impl QaMetrics {
    pub fn drop_rate_pct(&self) -> f64 {
        if self.total_frames == 0 {
            0.0
        } else {
            self.dropped_frames as f64 * 100.0 / self.total_frames as f64
        }
    }

    pub fn validate(&self, max_drop_pct: f64) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.total_frames == 0 {
            errors.push("total_frames must be > 0".to_string());
        }
        if self.dropped_frames > self.total_frames {
            errors.push(format!(
                "dropped_frames ({}) exceeds total_frames ({})",
                self.dropped_frames, self.total_frames
            ));
        }
        let drop_pct = self.drop_rate_pct();
        if !drop_pct.is_finite() || drop_pct > max_drop_pct {
            errors.push(format!(
                "drop_rate_pct ({drop_pct:.2}%) exceeds threshold ({max_drop_pct:.2}%)"
            ));
        }
        if self.missing_camera_frames > 0 {
            errors.push(format!(
                "missing_camera_frames ({}) must be 0",
                self.missing_camera_frames
            ));
        }
        if !self.actual_hz.is_finite() || self.actual_hz <= 0.0 {
            errors.push("actual_hz must be finite and > 0".to_string());
        }
        if !self.target_hz.is_finite() || self.target_hz <= 0.0 {
            errors.push("target_hz must be finite and > 0".to_string());
        } else if self.actual_hz.is_finite()
            && self.actual_hz > 0.0
            && (self.actual_hz < self.target_hz * 0.5 || self.actual_hz > self.target_hz * 2.0)
        {
            errors.push(format!(
                "actual_hz ({:.2}) diverges >2x from target_hz ({:.2})",
                self.actual_hz, self.target_hz
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    #[error("QA gate failed: {0:?}")]
    QaGateFailed(Vec<String>),
    #[error("Dataset directory contains no release files: {0}")]
    EmptyDataset(PathBuf),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Invalid 64-char SHA-256 digest: {0}")]
    InvalidDigest(String),
    #[error("File digest mismatch for {path}: expected {expected}, got {actual}")]
    ManifestMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("Bundle SHA-256 mismatch: expected {expected}, got {actual}")]
    BundleDigestMismatch { expected: String, actual: String },
    #[error("Declared dataset file missing: {0}")]
    MissingFile(String),
    #[error("Invalid relative dataset path in manifest: {0}")]
    InvalidPath(String),
    #[error("Symbolic links are forbidden in dataset releases: {0}")]
    SymlinkRejected(String),
    #[error("Unexpected unlisted dataset file found on disk: {0}")]
    UnexpectedFile(String),
    #[error("File size mismatch for {path}: expected {expected} bytes, got {actual} bytes")]
    FileSizeMismatch {
        path: String,
        expected: u64,
        actual: u64,
    },
    #[error("Duplicate normalized path after case-folding: {0}")]
    DuplicateNormalizedPath(String),
}

impl ReleaseError {
    /// S3 error contract table: `(status_code, error_code, recoverable)`.
    pub fn contract(&self) -> (u16, &'static str, bool) {
        match self {
            Self::QaGateFailed(_) => (422, "E_QA_GATE_FAILED", false),
            Self::EmptyDataset(_) => (400, "E_DATASET_EMPTY", false),
            Self::InvalidDigest(_) => (400, "E_INVALID_DIGEST", false),
            Self::InvalidPath(_) => (400, "E_INVALID_PATH", false),
            Self::SymlinkRejected(_) => (400, "E_SYMLINK_REJECTED", false),
            Self::DuplicateNormalizedPath(_) => (400, "E_DUPLICATE_PATH", false),
            Self::MissingFile(_) => (404, "E_FILE_MISSING", false),
            Self::UnexpectedFile(_) => (409, "E_UNEXPECTED_FILE", false),
            Self::ManifestMismatch { .. }
            | Self::BundleDigestMismatch { .. }
            | Self::FileSizeMismatch { .. } => (409, "E_DIGEST_MISMATCH", false),
            Self::Io(_) => (500, "E_IO", true),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub schema_version: String,
    pub release_id: String,
    pub robot: RobotProfileId,
    #[serde(default)]
    pub profile_id: String,
    pub provenance: EnvironmentMode,
    #[serde(default)]
    pub format: DatasetFormat,
    #[serde(default)]
    pub cloud_records: Vec<CloudRecordRef>,
    pub dataset_root: PathBuf,
    pub files: BTreeMap<String, String>,
    pub bundle_sha256: String,
    pub qa: QaMetrics,
    pub created_at_utc: String,
}

pub struct RecordingReleaseAdapter;

impl RecordingReleaseAdapter {
    pub const DEFAULT_MAX_DROP_PCT: f64 = 5.0;
    pub const MANIFEST_FILENAME: &str = "dorobot_release_manifest.json";

    pub fn detect_dataset_format(dataset_root: &Path) -> DatasetFormat {
        let info_path = dataset_root.join("meta").join("info.json");
        let Ok(bytes) = fs::read(&info_path) else {
            return DatasetFormat::WorkbenchBundle;
        };
        let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return DatasetFormat::WorkbenchBundle;
        };
        if doc
            .get("codebase_version")
            .and_then(|v| v.as_str())
            .is_some_and(|ver| ver.trim().starts_with("v3"))
        {
            DatasetFormat::LeRobotV3
        } else {
            DatasetFormat::WorkbenchBundle
        }
    }

    pub fn verify_cloud_record_files(
        dataset_root: &Path,
        record: &CloudRecord,
        expected_closure_sha256: Option<&str>,
    ) -> Result<(CloudRecordRef, BTreeMap<String, String>), ReleaseError> {
        validate_dataset_root(dataset_root)?;
        if !is_valid_sha256_hex(&record.closure_sha256) {
            return Err(ReleaseError::InvalidDigest(record.closure_sha256.clone()));
        }
        if let Some(exp) = expected_closure_sha256 {
            if !is_valid_sha256_hex(exp) || exp != record.closure_sha256 {
                return Err(ReleaseError::BundleDigestMismatch {
                    expected: exp.to_string(),
                    actual: record.closure_sha256.clone(),
                });
            }
        }
        if record.files.is_empty() {
            return Err(ReleaseError::EmptyDataset(dataset_root.to_path_buf()));
        }

        let mut disk_files = BTreeMap::new();
        let mut disk_seen = HashSet::new();
        collect_and_hash_files(
            dataset_root,
            dataset_root,
            &mut disk_files,
            &mut disk_seen,
        )?;
        if disk_files.is_empty() {
            return Err(ReleaseError::EmptyDataset(dataset_root.to_path_buf()));
        }

        let mut seen_paths = HashSet::new();
        let mut seen_lower = HashSet::new();
        let mut total_bytes = 0u64;
        for file in &record.files {
            validate_relative_manifest_path(&file.path)?;
            if !is_valid_sha256_hex(&file.sha256) {
                return Err(ReleaseError::InvalidDigest(file.sha256.clone()));
            }
            if !seen_lower.insert(file.path.to_lowercase()) {
                return Err(ReleaseError::DuplicateNormalizedPath(file.path.clone()));
            }
            seen_paths.insert(file.path.clone());
            total_bytes = total_bytes
                .checked_add(file.bytes)
                .ok_or_else(|| ReleaseError::InvalidPath("total_bytes overflow".into()))?;
            let Some(actual_sha) = disk_files.get(&file.path) else {
                return Err(ReleaseError::MissingFile(file.path.clone()));
            };
            let full_path = dataset_root.join(&file.path);
            let meta = fs::symlink_metadata(&full_path)?;
            if meta.len() != file.bytes {
                return Err(ReleaseError::FileSizeMismatch {
                    path: file.path.clone(),
                    expected: file.bytes,
                    actual: meta.len(),
                });
            }
            if actual_sha != &file.sha256 {
                return Err(ReleaseError::ManifestMismatch {
                    path: file.path.clone(),
                    expected: file.sha256.clone(),
                    actual: actual_sha.clone(),
                });
            }
        }
        if total_bytes != record.total_bytes {
            return Err(ReleaseError::FileSizeMismatch {
                path: "<cloud_record.total_bytes>".into(),
                expected: record.total_bytes,
                actual: total_bytes,
            });
        }
        for disk_rel in disk_files.keys() {
            if !seen_paths.contains(disk_rel) {
                return Err(ReleaseError::UnexpectedFile(disk_rel.clone()));
            }
        }
        Ok((
            CloudRecordRef {
                record_id: record.record_id.clone(),
                project: record.project.clone(),
                scene: record.scene.clone(),
                device_id: record.device_id.clone(),
                task_id: record.task_id.clone(),
                closure_sha256: record.closure_sha256.clone(),
            },
            disk_files,
        ))
    }

    #[cfg(test)]
    pub fn build_release(
        dataset_root: &Path,
        release_id: impl Into<String>,
        robot: RobotProfileId,
        provenance: EnvironmentMode,
        qa: QaMetrics,
    ) -> Result<ReleaseManifest, ReleaseError> {
        Self::build_release_for_profile(
            dataset_root,
            release_id,
            robot,
            robot.canonical_profile_id(),
            provenance,
            qa,
        )
    }

    pub fn build_release_for_profile(
        dataset_root: &Path,
        release_id: impl Into<String>,
        robot: RobotProfileId,
        profile_id: &str,
        provenance: EnvironmentMode,
        qa: QaMetrics,
    ) -> Result<ReleaseManifest, ReleaseError> {
        Self::build_release_with_cloud_records(
            dataset_root,
            release_id,
            robot,
            profile_id,
            provenance,
            qa,
            Vec::new(),
            None,
        )
    }

    /// Compute real QA metrics directly from dataset Parquet timestamps, features, and camera files.
    pub fn compute_dataset_qa(
        dataset_root: &Path,
        profile_id: &str,
    ) -> Result<QaMetrics, ReleaseError> {
        validate_dataset_root(dataset_root)?;
        let ds = dorobot_studio_core::data::LeRobotDataset::open(dataset_root).map_err(|e| {
            ReleaseError::InvalidPath(format!("Cannot open dataset for QA computation: {e}"))
        })?;
        let target_hz = ds.info.fps;
        if !target_hz.is_finite() || target_hz <= 0.0 {
            return Err(ReleaseError::QaGateFailed(vec![format!(
                "invalid target fps in info.json: {target_hz}"
            )]));
        }
        if !ds.info.robot_type.trim().is_empty() && ds.info.robot_type.trim() != profile_id.trim() {
            return Err(ReleaseError::InvalidPath(format!(
                "dataset robot_type {:?} does not match requested profile_id {:?}",
                ds.info.robot_type, profile_id
            )));
        }

        let mut total_frames = 0u64;
        let mut dropped_frames = 0u64;
        let mut pos_dts = Vec::new();
        // 1 us tolerance absorbs IEEE-754 boundary rounding (e.g. 0.05000000000000002 vs 1.5 / 30.0 = 0.05).
        let drop_threshold_s = (1.5 / target_hz) + 1e-6;
        let mut missing_camera_frames = 0u64;

        let mut check_cams: Vec<String> = ds
            .info
            .features
            .iter()
            .filter(|(k, v)| {
                k.starts_with("observation.images.")
                    || matches!(v.dtype.as_str(), "image" | "video")
            })
            .map(|(k, _)| k.clone())
            .collect();
        let required_cams = required_cameras_for_profile(profile_id);
        for req in required_cams {
            let full_key = format!("observation.images.{req}");
            if !check_cams.contains(&full_key) {
                check_cams.push(full_key);
            }
        }
        check_cams.sort();
        check_cams.dedup();

        const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
        for ep_meta in &ds.episodes {
            let ep = ds.load_episode(ep_meta.episode_index).map_err(|e| {
                ReleaseError::InvalidPath(format!(
                    "Cannot read episode {}: {e}",
                    ep_meta.episode_index
                ))
            })?;
            total_frames += ep.frames.len() as u64;
            for w in ep.frames.windows(2) {
                let dt = w[1].timestamp - w[0].timestamp;
                if dt.is_finite() && dt > 0.0 {
                    pos_dts.push(dt);
                    if dt > drop_threshold_s {
                        let missed = ((dt * target_hz).round() as u64).saturating_sub(1);
                        dropped_frames += missed.max(1);
                    }
                }
            }
            if !check_cams.is_empty() {
                use arrow_array::{Array, BinaryArray, Int64Array, StructArray};
                use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

                let chunk_idx = ep_meta.episode_index / ds.info.chunks_size.max(1);
                let data_pq_v3 = dataset_root
                    .join(format!("data/chunk-{chunk_idx:03}/file-{:03}.parquet", ep_meta.episode_index % 1000));
                let data_pq_shared = dataset_root
                    .join(format!("data/chunk-{chunk_idx:03}/file-000.parquet"));
                let pq_path = if data_pq_v3.is_file() {
                    Some(data_pq_v3)
                } else if data_pq_shared.is_file() {
                    Some(data_pq_shared)
                } else {
                    None
                };

                let mut embedded_counts: BTreeMap<String, u64> = BTreeMap::new();
                let mut embedded_present: HashSet<String> = HashSet::new();
                if let Some(ref p) = pq_path {
                    if let Ok(file) = File::open(p) {
                        if let Ok(builder) = ParquetRecordBatchReaderBuilder::try_new(file) {
                            if let Ok(reader) = builder.build() {
                                for batch in reader.flatten() {
                                    let ep_col = batch
                                        .column_by_name("episode_index")
                                        .and_then(|c| c.as_any().downcast_ref::<Int64Array>());
                                    for cam_key in &check_cams {
                                        let Some(st_col) = batch
                                            .column_by_name(cam_key)
                                            .and_then(|c| c.as_any().downcast_ref::<StructArray>())
                                        else {
                                            continue;
                                        };
                                        embedded_present.insert(cam_key.clone());
                                        let bytes_col = st_col
                                            .column_by_name("bytes")
                                            .and_then(|c| c.as_any().downcast_ref::<BinaryArray>());
                                        let entry = embedded_counts.entry(cam_key.clone()).or_insert(0);
                                        for row_i in 0..batch.num_rows() {
                                            if let Some(ec) = ep_col {
                                                if ec.value(row_i) as u64 != ep_meta.episode_index {
                                                    continue;
                                                }
                                            }
                                            let valid_png = !st_col.is_null(row_i)
                                                && bytes_col.is_some_and(|bc| {
                                                    !bc.is_null(row_i) && bc.value(row_i).starts_with(PNG_MAGIC)
                                                });
                                            if valid_png {
                                                *entry += 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                for cam_key in &check_cams {
                    if embedded_present.contains(cam_key) {
                        let ok_cnt = embedded_counts.get(cam_key).copied().unwrap_or(0);
                        missing_camera_frames = missing_camera_frames
                            .saturating_add((ep.frames.len() as u64).saturating_sub(ok_cnt));
                        continue;
                    }
                    let img_dir_hyphen = dataset_root
                        .join("images")
                        .join(cam_key)
                        .join(format!("episode-{:06}", ep_meta.episode_index));
                    let img_dir_under = dataset_root
                        .join("images")
                        .join(cam_key)
                        .join(format!("episode_{:06}", ep_meta.episode_index));
                    if img_dir_hyphen.is_dir() || img_dir_under.is_dir() {
                        let img_dir = if img_dir_hyphen.is_dir() { img_dir_hyphen } else { img_dir_under };
                        for frame in &ep.frames {
                            let p_h = img_dir.join(format!("frame-{:06}.png", frame.frame_index));
                            let p_u = img_dir.join(format!("frame_{:06}.png", frame.frame_index));
                            if !p_h.is_file() && !p_u.is_file() {
                                missing_camera_frames += 1;
                            }
                        }
                    } else if ep.video_paths.contains_key(cam_key) {
                        // Video-backed episode has a real file present.
                    } else {
                        missing_camera_frames += ep.frames.len() as u64;
                    }
                }
            }
        }

        let actual_hz = if !pos_dts.is_empty() {
            pos_dts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median_dt = pos_dts[pos_dts.len() / 2];
            if median_dt > 0.0 {
                1.0 / median_dt
            } else {
                0.0
            }
        } else {
            0.0
        };

        Ok(QaMetrics {
            total_frames,
            dropped_frames,
            missing_camera_frames,
            actual_hz,
            target_hz,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_release_with_cloud_records(
        dataset_root: &Path,
        release_id: impl Into<String>,
        robot: RobotProfileId,
        profile_id: &str,
        provenance: EnvironmentMode,
        qa: QaMetrics,
        cloud_records: Vec<CloudRecordRef>,
        preverified_files: Option<BTreeMap<String, String>>,
    ) -> Result<ReleaseManifest, ReleaseError> {
        qa.validate(Self::DEFAULT_MAX_DROP_PCT)
            .map_err(ReleaseError::QaGateFailed)?;
        let exact_profile_id = profile_id.trim();
        if RobotProfileId::from_profile_id(exact_profile_id) != Some(robot) {
            return Err(ReleaseError::InvalidPath(format!(
                "profile_id {exact_profile_id:?} does not match robot {robot:?}"
            )));
        }
        // Fail closed if meta/info.json records a different robot_type than exact_profile_id.
        let info_path = dataset_root.join("meta").join("info.json");
        if let Ok(bytes) = fs::read(&info_path) {
            if let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(rt) = doc
                    .get("robot_type")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if rt != exact_profile_id
                        && !(exact_profile_id == RobotProfileId::UnitreeG1Dex1.canonical_profile_id()
                            && rt == "unitree_g1_23dof_dex1")
                    {
                        return Err(ReleaseError::InvalidPath(format!(
                            "dataset info.json robot_type {rt:?} does not match release profile_id {exact_profile_id:?}"
                        )));
                    }
                }
            }
        }
        validate_dataset_root(dataset_root)?;
        for rec in &cloud_records {
            if !is_valid_sha256_hex(&rec.closure_sha256) {
                return Err(ReleaseError::InvalidDigest(rec.closure_sha256.clone()));
            }
        }

        let files = match preverified_files {
            Some(map) => map,
            None => {
                let mut collected = BTreeMap::new();
                let mut seen_lower = HashSet::new();
                collect_and_hash_files(
                    dataset_root,
                    dataset_root,
                    &mut collected,
                    &mut seen_lower,
                )?;
                collected
            }
        };
        if files.is_empty() {
            return Err(ReleaseError::EmptyDataset(dataset_root.to_path_buf()));
        }

        let schema_version = "dorobot.closed_loop.release/v1".to_string();
        let release_id = release_id.into();
        let format = Self::detect_dataset_format(dataset_root);
        let bundle_sha256 = compute_bundle_sha256(
            &schema_version,
            &release_id,
            exact_profile_id,
            provenance,
            format,
            &cloud_records,
            &qa,
            &files,
        );
        let manifest = ReleaseManifest {
            schema_version,
            release_id,
            robot,
            profile_id: exact_profile_id.to_string(),
            provenance,
            format,
            cloud_records,
            dataset_root: dataset_root.to_path_buf(),
            files,
            bundle_sha256,
            qa,
            created_at_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        };

        let serialized = serde_json::to_vec_pretty(&manifest)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        write_manifest_atomically(dataset_root, &serialized)?;
        Ok(manifest)
    }

    #[cfg(test)]
    pub fn verify_release(manifest: &ReleaseManifest) -> Result<(), ReleaseError> {
        Self::verify_release_at(manifest, &manifest.dataset_root)
    }

    pub fn verify_release_at(
        manifest: &ReleaseManifest,
        expected_root: &Path,
    ) -> Result<(), ReleaseError> {
        if !is_valid_sha256_hex(&manifest.bundle_sha256) {
            return Err(ReleaseError::InvalidDigest(manifest.bundle_sha256.clone()));
        }
        if RobotProfileId::from_profile_id(&manifest.profile_id) != Some(manifest.robot) {
            return Err(ReleaseError::InvalidPath(format!(
                "manifest profile_id {:?} does not match robot {:?}",
                manifest.profile_id, manifest.robot
            )));
        }
        manifest
            .qa
            .validate(Self::DEFAULT_MAX_DROP_PCT)
            .map_err(ReleaseError::QaGateFailed)?;
        if manifest.files.is_empty() {
            return Err(ReleaseError::EmptyDataset(expected_root.to_path_buf()));
        }
        validate_dataset_root(expected_root)?;

        let mut disk_files = BTreeMap::new();
        let mut disk_seen = HashSet::new();
        collect_and_hash_files(
            expected_root,
            expected_root,
            &mut disk_files,
            &mut disk_seen,
        )?;

        let mut seen_lower = HashSet::new();
        for (rel, expected) in &manifest.files {
            if !is_valid_sha256_hex(expected) {
                return Err(ReleaseError::InvalidDigest(expected.clone()));
            }
            validate_relative_manifest_path(rel)?;
            if !seen_lower.insert(rel.to_lowercase()) {
                return Err(ReleaseError::DuplicateNormalizedPath(rel.clone()));
            }
            let Some(actual) = disk_files.get(rel) else {
                let mut cur = expected_root.to_path_buf();
                for comp in Path::new(rel).components() {
                    cur.push(comp);
                    let comp_meta = match fs::symlink_metadata(&cur) {
                        Ok(m) => m,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            return Err(ReleaseError::MissingFile(rel.clone()));
                        }
                        Err(err) => return Err(ReleaseError::Io(err)),
                    };
                    if is_symlink_or_reparse(&comp_meta) {
                        return Err(ReleaseError::SymlinkRejected(rel.clone()));
                    }
                }
                return Err(ReleaseError::MissingFile(rel.clone()));
            };
            if actual != expected {
                return Err(ReleaseError::ManifestMismatch {
                    path: rel.clone(),
                    expected: expected.clone(),
                    actual: actual.clone(),
                });
            }
        }
        for disk_rel in disk_files.keys() {
            if !manifest.files.contains_key(disk_rel) {
                return Err(ReleaseError::UnexpectedFile(disk_rel.clone()));
            }
        }

        let actual_bundle = compute_bundle_sha256(
            &manifest.schema_version,
            &manifest.release_id,
            &manifest.profile_id,
            manifest.provenance,
            manifest.format,
            &manifest.cloud_records,
            &manifest.qa,
            &disk_files,
        );
        if actual_bundle != manifest.bundle_sha256 {
            return Err(ReleaseError::BundleDigestMismatch {
                expected: manifest.bundle_sha256.clone(),
                actual: actual_bundle,
            });
        }
        Ok(())
    }
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn validate_dataset_root(root: &Path) -> Result<(), ReleaseError> {
    let mut prefix = PathBuf::new();
    for comp in root.components() {
        prefix.push(comp);
        if matches!(
            comp,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        ) {
            continue;
        }
        let meta = fs::symlink_metadata(&prefix).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ReleaseError::EmptyDataset(root.to_path_buf())
            } else {
                ReleaseError::Io(err)
            }
        })?;
        if is_symlink_or_reparse(&meta) {
            return Err(ReleaseError::SymlinkRejected(prefix.display().to_string()));
        }
    }
    let meta = fs::symlink_metadata(root).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ReleaseError::EmptyDataset(root.to_path_buf())
        } else {
            ReleaseError::Io(err)
        }
    })?;
    if is_symlink_or_reparse(&meta) {
        return Err(ReleaseError::SymlinkRejected(root.display().to_string()));
    }
    if !meta.is_dir() {
        return Err(ReleaseError::EmptyDataset(root.to_path_buf()));
    }
    Ok(())
}

fn write_manifest_atomically(dataset_root: &Path, serialized: &[u8]) -> Result<(), ReleaseError> {
    validate_dataset_root(dataset_root)?;
    let manifest_path = dataset_root.join(RecordingReleaseAdapter::MANIFEST_FILENAME);
    match fs::symlink_metadata(&manifest_path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(ReleaseError::SymlinkRejected(
                manifest_path.display().to_string(),
            ));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(ReleaseError::InvalidPath(
                manifest_path.display().to_string(),
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(ReleaseError::Io(err)),
    }

    let mut tmp_path_opt = None;
    let mut tmp_file_opt = None;
    for _ in 0..16 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dataset_root.join(format!(
            ".{}.{}.{}.tmp",
            RecordingReleaseAdapter::MANIFEST_FILENAME,
            std::process::id(),
            seq
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                tmp_path_opt = Some(candidate);
                tmp_file_opt = Some(f);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(ReleaseError::Io(err)),
        }
    }
    let tmp_path = tmp_path_opt
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AlreadyExists, "manifest temp"))?;
    let mut tmp_file = tmp_file_opt.expect("tmp_file set with tmp_path");

    let write_res = (|| -> Result<(), ReleaseError> {
        tmp_file.write_all(serialized)?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        match fs::symlink_metadata(&manifest_path) {
            Ok(meta) if is_symlink_or_reparse(&meta) => {
                return Err(ReleaseError::SymlinkRejected(
                    manifest_path.display().to_string(),
                ));
            }
            Ok(meta) if !meta.is_file() => {
                return Err(ReleaseError::InvalidPath(
                    manifest_path.display().to_string(),
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(ReleaseError::Io(err)),
        }
        fs::rename(&tmp_path, &manifest_path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn collect_and_hash_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, String>,
    seen_lower: &mut HashSet<String>,
) -> Result<(), ReleaseError> {
    let dir_meta = fs::symlink_metadata(dir)?;
    if is_symlink_or_reparse(&dir_meta) {
        return Err(ReleaseError::SymlinkRejected(dir.display().to_string()));
    }
    if !dir_meta.is_dir() {
        return Err(ReleaseError::EmptyDataset(root.to_path_buf()));
    }
    let mut entries = Vec::new();
    for entry_res in fs::read_dir(dir)? {
        let entry = entry_res?;
        entries.push(entry.path());
    }
    entries.sort();

    let is_root_dir = dir == root;
    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return Err(ReleaseError::InvalidPath(
                path.to_string_lossy().into_owned(),
            ));
        };
        if name.starts_with('.')
            || (is_root_dir && name == RecordingReleaseAdapter::MANIFEST_FILENAME)
        {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(ReleaseError::SymlinkRejected(path.display().to_string()));
        }
        if meta.is_dir() {
            collect_and_hash_files(root, &path, out, seen_lower)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
            let normalized = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            validate_relative_manifest_path(&normalized)?;
            if !seen_lower.insert(normalized.to_lowercase()) {
                return Err(ReleaseError::DuplicateNormalizedPath(normalized));
            }
            let digest = hash_file_sha256(&path)?;
            out.insert(normalized, digest);
        }
    }
    Ok(())
}

fn validate_relative_manifest_path(rel: &str) -> Result<(), ReleaseError> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.contains('\0')
        || rel.chars().any(|c| c.is_control())
    {
        return Err(ReleaseError::InvalidPath(rel.to_string()));
    }
    for seg in rel.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.starts_with('.')
            || seg.ends_with('.')
            || seg.ends_with(' ')
        {
            return Err(ReleaseError::InvalidPath(rel.to_string()));
        }
    }
    let mut has_normal = false;
    for comp in Path::new(rel).components() {
        match comp {
            std::path::Component::Normal(_) => has_normal = true,
            _ => return Err(ReleaseError::InvalidPath(rel.to_string())),
        }
    }
    if !has_normal {
        return Err(ReleaseError::InvalidPath(rel.to_string()));
    }
    Ok(())
}

fn hash_file_sha256(path: &Path) -> Result<String, std::io::Error> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn update_length_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn required_cameras_for_profile(profile_id: &str) -> &'static [&'static str] {
    match profile_id.trim() {
        "rebot_b601_rs" => &["camera_front_rgb", "camera_wrist_rgb"],
        "agibot_a3_vlm_nav" => &["head"],
        "unitree_g1_23dof_dex1"
        | "unitree_g1_23dof_dex1_real"
        | "unitree_g1_23dof_dex1_real_r0"
        | "unitree_g1_23dof_dex1_real_bringup"
        | "unitree_g1_23dof_dex1_isaac_controllers" => {
            &["head_rgb", "left_wrist_rgb", "right_wrist_rgb"]
        }
        "g1_23dof" | "g1_23dof_u1" | "g1_29dof" | "dora_max" | "agibot_a3" | "agibot_a2" => {
            &["head", "left_wrist", "right_wrist"]
        }
        _ => &[],
    }
}

fn compute_bundle_sha256(
    schema_version: &str,
    release_id: &str,
    profile_id: &str,
    provenance: EnvironmentMode,
    format: DatasetFormat,
    cloud_records: &[CloudRecordRef],
    qa: &QaMetrics,
    files: &BTreeMap<String, String>,
) -> String {
    let mut hasher = Sha256::new();
    update_length_prefixed(&mut hasher, b"dorobot.closed_loop.release.bundle/v5");
    update_length_prefixed(&mut hasher, schema_version.as_bytes());
    update_length_prefixed(&mut hasher, release_id.as_bytes());
    update_length_prefixed(&mut hasher, profile_id.as_bytes());
    update_length_prefixed(&mut hasher, provenance.label().as_bytes());
    update_length_prefixed(&mut hasher, format.label().as_bytes());
    hasher.update((cloud_records.len() as u64).to_le_bytes());
    for rec in cloud_records {
        update_length_prefixed(&mut hasher, rec.record_id.as_bytes());
        update_length_prefixed(&mut hasher, rec.project.as_bytes());
        update_length_prefixed(&mut hasher, rec.scene.as_bytes());
        update_length_prefixed(&mut hasher, rec.device_id.as_bytes());
        update_length_prefixed(&mut hasher, rec.task_id.as_bytes());
        update_length_prefixed(&mut hasher, rec.closure_sha256.as_bytes());
    }
    hasher.update(qa.total_frames.to_le_bytes());
    hasher.update(qa.dropped_frames.to_le_bytes());
    hasher.update(qa.missing_camera_frames.to_le_bytes());
    hasher.update(qa.actual_hz.to_bits().to_le_bytes());
    hasher.update(qa.target_hz.to_bits().to_le_bytes());
    hasher.update((files.len() as u64).to_le_bytes());
    for (rel, sha) in files {
        update_length_prefixed(&mut hasher, rel.as_bytes());
        update_length_prefixed(&mut hasher, sha.as_bytes());
    }
    hex_lower(&hasher.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s2_real_robot_profile_mapping_lerobot_v3_and_cloud_record_verification() {
        use dorobot_studio_core::collection_task_client::CloudRecordFile;

        let cases = [
            ("unitree_g1_23dof_dex1", Some(RobotProfileId::UnitreeG1Dex1), true),
            ("unitree_g1_23dof_dex1_real", Some(RobotProfileId::UnitreeG1Dex1), true),
            ("unitree_g1_23dof_dex1_isaac_controllers", Some(RobotProfileId::UnitreeG1Dex1), true),
            ("g1_23dof", Some(RobotProfileId::UnitreeG1Dex1), true),
            ("g1_23dof_u1", Some(RobotProfileId::UnitreeG1Dex1), true),
            ("g1_29dof", Some(RobotProfileId::UnitreeG1Dex1), true),
            ("rebot_b601_rs", Some(RobotProfileId::RebotB601Rs), true),
            ("dora_max", Some(RobotProfileId::DoraMax), true),
            ("agibot_a3", Some(RobotProfileId::AgiBotA3), false),
            ("agibot_a3_vlm_nav", Some(RobotProfileId::AgiBotA3), false),
            ("deeprobotics_dog", Some(RobotProfileId::DeepRoboticsDog), false),
            ("q1", Some(RobotProfileId::Q1), false),
            ("agibot_a2", Some(RobotProfileId::AgiBotA2), true),
            ("unknown_robot", None, false),
        ];
        for (raw, expected, has_hands) in cases {
            let mapped = RobotProfileId::from_profile_id(raw);
            assert_eq!(mapped, expected, "profile mapping mismatch for {raw}");
            if let Some(id) = mapped {
                assert_eq!(id.has_real_hands(), has_hands, "has_real_hands mismatch for {raw}");
            }
        }

        // Verify real profile calibration JSON files checked into dorobot-studio/data.
        let cal_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/robot_profiles/physics_calibration");
        let mut cal_count = 0usize;
        for entry in fs::read_dir(&cal_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let doc: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let rt = doc["robot_type"].as_str().unwrap();
            assert!(
                RobotProfileId::from_profile_id(rt).is_some(),
                "unmapped real calibration profile {rt} in {}",
                path.display()
            );
            cal_count += 1;
        }
        assert!(cal_count >= 2, "expected >=2 physics calibration JSON files");

        let dir = tempfile::tempdir().unwrap();
        let meta_dir = dir.path().join("meta");
        fs::create_dir_all(&meta_dir).unwrap();
        let info_bytes =
            br#"{"robot_type":"g1_23dof_u1","codebase_version":"v3.0","fps":30}"#;
        let info_path = meta_dir.join("info.json");
        fs::write(&info_path, info_bytes).unwrap();
        let info_sha = hash_file_sha256(&info_path).unwrap();

        assert_eq!(
            RecordingReleaseAdapter::detect_dataset_format(dir.path()),
            DatasetFormat::LeRobotV3
        );
        // Unknown prefix wildcard must be rejected; exact IDs preserved.
        assert_eq!(RobotProfileId::from_profile_id("unitree_g1_23dof_dex1_bogus"), None);
        let cloud_rec = CloudRecord {
            record_id: "rec-001".into(),
            status: "UPLOADED".into(),
            manifest_schema: "dorobot-record/1".into(),
            project: "pilot1".into(),
            scene: "lab".into(),
            device_id: "g1-u1".into(),
            task_id: "pick-cube".into(),
            repo_id: None,
            episode_index: Some(0),
            num_frames: 100,
            captured_at_ms: 1.0,
            uploaded_at_ms: 2.0,
            uploaded_by: "op".into(),
            closure_sha256: "a".repeat(64),
            total_bytes: info_bytes.len() as u64,
            files: vec![CloudRecordFile {
                path: "meta/info.json".into(),
                bytes: info_bytes.len() as u64,
                sha256: info_sha,
            }],
        };
        let (verified_ref, preverified) =
            RecordingReleaseAdapter::verify_cloud_record_files(dir.path(), &cloud_rec, None)
                .unwrap();
        assert_eq!(verified_ref.record_id, "rec-001");

        let qa = QaMetrics {
            total_frames: 100,
            dropped_frames: 0,
            missing_camera_frames: 0,
            actual_hz: 30.0,
            target_hz: 30.0,
        };
        let mut manifest = RecordingReleaseAdapter::build_release_with_cloud_records(
            dir.path(),
            "rel-cloud-01",
            RobotProfileId::UnitreeG1Dex1,
            "g1_23dof_u1",
            EnvironmentMode::Real,
            qa,
            vec![verified_ref],
            Some(preverified),
        )
        .unwrap();
        assert_eq!(manifest.profile_id, "g1_23dof_u1");
        assert_eq!(manifest.format, DatasetFormat::LeRobotV3);
        assert!(RecordingReleaseAdapter::verify_release_at(&manifest, dir.path()).is_ok());

        // Swapping profile_id within the same enum group must invalidate bundle_sha256!
        let mut swapped_profile = manifest.clone();
        swapped_profile.profile_id = "g1_29dof".into();
        assert!(matches!(
            RecordingReleaseAdapter::verify_release_at(&swapped_profile, dir.path()),
            Err(ReleaseError::BundleDigestMismatch { .. })
        ));

        // Tampering with cloud record refs breaks bundle_sha256 verification.
        manifest.cloud_records[0].task_id = "tampered".into();
        assert!(matches!(
            RecordingReleaseAdapter::verify_release_at(&manifest, dir.path()),
            Err(ReleaseError::BundleDigestMismatch { .. })
        ));

        // Tampered file size/digest rejected by verify_cloud_record_files
        let mut bad_rec = cloud_rec.clone();
        bad_rec.files[0].bytes += 1;
        assert!(matches!(
            RecordingReleaseAdapter::verify_cloud_record_files(dir.path(), &bad_rec, None),
            Err(ReleaseError::FileSizeMismatch { .. })
        ));

        // Unlisted extra file alongside CloudRecord is rejected as UnexpectedFile
        fs::write(dir.path().join("unlisted.parquet"), b"rogue").unwrap();
        assert!(matches!(
            RecordingReleaseAdapter::verify_cloud_record_files(dir.path(), &cloud_rec, None),
            Err(ReleaseError::UnexpectedFile(ref p)) if p == "unlisted.parquet"
        ));
        fs::remove_file(dir.path().join("unlisted.parquet")).unwrap();

        // LeRobot v2.1 info.json must NOT be mislabelled LeRobotV3
        fs::write(
            &info_path,
            br#"{"robot_type":"unitree_g1_23dof_dex1","codebase_version":"v2.1"}"#,
        )
        .unwrap();
        assert_eq!(
            RecordingReleaseAdapter::detect_dataset_format(dir.path()),
            DatasetFormat::WorkbenchBundle
        );
    }

    #[test]
    fn wt05_qa_drop_gate_blocks_excessive_frame_drop_and_missing_cameras() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("episode_000.parquet"), b"stub-frames").unwrap();

        let bad_qa = QaMetrics {
            total_frames: 100,
            dropped_frames: 12,
            missing_camera_frames: 1,
            actual_hz: 29.8,
            target_hz: 30.0,
        };
        let err = RecordingReleaseAdapter::build_release(
            dir.path(),
            "rel-bad-01",
            RobotProfileId::UnitreeG1Dex1,
            EnvironmentMode::Real,
            bad_qa,
        )
        .unwrap_err();
        match err {
            ReleaseError::QaGateFailed(reasons) => {
                assert!(reasons.iter().any(|r| r.contains("drop_rate_pct")));
                assert!(reasons.iter().any(|r| r.contains("missing_camera_frames")));
            }
            other => panic!("unexpected error variant: {other:?}"),
        }
    }

    #[test]
    fn wt06_build_and_verify_release_computes_full_64_hex_sha256_and_detects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("meta")).unwrap();
        fs::create_dir_all(dir.path().join("data")).unwrap();
        fs::write(dir.path().join("meta/info.json"), br#"{"fps":30}"#).unwrap();
        fs::write(dir.path().join("data/ep_000.parquet"), b"parquet-bytes-v1").unwrap();
        // Hidden staging dir must be excluded from immutable manifest.
        fs::create_dir_all(dir.path().join(".staging")).unwrap();
        fs::write(dir.path().join(".staging/tmp.part"), b"ignored").unwrap();

        let qa = QaMetrics {
            total_frames: 150,
            dropped_frames: 1,
            missing_camera_frames: 0,
            actual_hz: 30.0,
            target_hz: 30.0,
        };
        let manifest = RecordingReleaseAdapter::build_release(
            dir.path(),
            "rel-good-01",
            RobotProfileId::UnitreeG1Dex1,
            EnvironmentMode::Sim,
            qa,
        )
        .unwrap();

        assert!(is_valid_sha256_hex(&manifest.bundle_sha256));
        assert_eq!(manifest.files.len(), 2);
        for sha in manifest.files.values() {
            assert!(is_valid_sha256_hex(sha));
        }
        assert!(dir
            .path()
            .join(RecordingReleaseAdapter::MANIFEST_FILENAME)
            .is_file());
        RecordingReleaseAdapter::verify_release(&manifest).unwrap();

        // Tamper 1 byte -> verify fails closed
        fs::write(dir.path().join("data/ep_000.parquet"), b"parquet-bytes-v2").unwrap();
        let err = RecordingReleaseAdapter::verify_release(&manifest).unwrap_err();
        assert!(matches!(err, ReleaseError::ManifestMismatch { .. }));
    }

    #[test]
    fn release_verify_rejects_path_traversal_and_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("ep.parquet"), b"ok").unwrap();
        let qa = QaMetrics {
            total_frames: 10,
            dropped_frames: 0,
            missing_camera_frames: 0,
            actual_hz: 30.0,
            target_hz: 30.0,
        };
        let manifest = RecordingReleaseAdapter::build_release(
            dir.path(),
            "rel-path-01",
            RobotProfileId::UnitreeG1Dex1,
            EnvironmentMode::Sim,
            qa,
        )
        .unwrap();

        for bad_path in [
            "../escape.txt",
            "/abs/path",
            "foo\\bar.bin",
            "foo.txt:ads",
            "dir/file.",
            "dir/file ",
            "bad\0name",
        ] {
            let mut tampered = manifest.clone();
            let sha = manifest.files["ep.parquet"].clone();
            tampered.files.insert(bad_path.to_string(), sha);
            let err = RecordingReleaseAdapter::verify_release(&tampered).unwrap_err();
            assert!(
                matches!(err, ReleaseError::InvalidPath(_)),
                "expected InvalidPath for {bad_path}, got {err:?}"
            );
        }
    }

    #[test]
    fn release_verify_rejects_extra_files_and_metadata_or_qa_tampering() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("ep_000.parquet"), b"ep0").unwrap();
        // A nested file named like the root manifest must still be hashed, not skipped.
        fs::write(
            dir.path()
                .join("sub")
                .join(RecordingReleaseAdapter::MANIFEST_FILENAME),
            b"nested-payload",
        )
        .unwrap();
        let qa = QaMetrics {
            total_frames: 100,
            dropped_frames: 1,
            missing_camera_frames: 0,
            actual_hz: 30.0,
            target_hz: 30.0,
        };
        let manifest = RecordingReleaseAdapter::build_release(
            dir.path(),
            "rel-meta-01",
            RobotProfileId::UnitreeG1Dex1,
            EnvironmentMode::Sim,
            qa.clone(),
        )
        .unwrap();
        assert!(manifest
            .files
            .contains_key("sub/dorobot_release_manifest.json"));
        RecordingReleaseAdapter::verify_release(&manifest).unwrap();

        // Provenance tamper (Sim -> Real) must invalidate bundle digest
        let mut fake_real = manifest.clone();
        fake_real.provenance = EnvironmentMode::Real;
        assert!(matches!(
            RecordingReleaseAdapter::verify_release(&fake_real).unwrap_err(),
            ReleaseError::BundleDigestMismatch { .. }
        ));

        // QA tamper must fail closed on verify_release
        let mut fake_qa = manifest.clone();
        fake_qa.qa.dropped_frames = 50;
        assert!(matches!(
            RecordingReleaseAdapter::verify_release(&fake_qa).unwrap_err(),
            ReleaseError::QaGateFailed(_)
        ));

        // Re-building a second release atomically replaces existing manifest in place
        let manifest_v2 = RecordingReleaseAdapter::build_release(
            dir.path(),
            "rel-meta-02",
            RobotProfileId::UnitreeG1Dex1,
            EnvironmentMode::Sim,
            qa,
        )
        .unwrap();
        RecordingReleaseAdapter::verify_release(&manifest_v2).unwrap();

        // Unlisted extra file dropped into dataset root after release -> UnexpectedFile
        fs::write(dir.path().join("rogue.parquet"), b"extra").unwrap();
        assert!(matches!(
            RecordingReleaseAdapter::verify_release(&manifest_v2).unwrap_err(),
            ReleaseError::UnexpectedFile(ref p) if p == "rogue.parquet"
        ));
    }

    #[test]
    fn compute_dataset_qa_tolerates_ieee754_fps_boundary_and_catches_real_drops() {
        use arrow_array::{Float64Array, Int64Array, RecordBatch};
        use arrow_schema::{DataType, Field, Schema};
        use parquet::arrow::ArrowWriter;
        use std::sync::Arc;

        fn write_ep_dataset(root: &Path, timestamps: &[f64], target_fps: f64) {
            use arrow_array::builder::{BinaryBuilder, StringBuilder, StructBuilder};
            use arrow_schema::Fields;

            let meta = root.join("meta");
            let data = root.join("data/chunk-000");
            let ep_dir = meta.join("episodes/chunk-000");
            fs::create_dir_all(&data).unwrap();
            fs::create_dir_all(&ep_dir).unwrap();
            let n = timestamps.len();
            let info = serde_json::json!({
                "codebase_version": "v3.0",
                "robot_type": "unitree_g1_23dof_dex1",
                "total_episodes": 1,
                "total_frames": n,
                "total_tasks": 1,
                "chunks_size": 1000,
                "fps": target_fps,
                "data_path": "data/chunk-{chunk_index:03d}/file-{file_index:03d}.parquet",
                "features": {
                    "timestamp": {"dtype": "float64", "shape": [1]},
                    "frame_index": {"dtype": "int64", "shape": [1]},
                    "episode_index": {"dtype": "int64", "shape": [1]},
                    "index": {"dtype": "int64", "shape": [1]},
                    "task_index": {"dtype": "int64", "shape": [1]},
                    "observation.images.head_rgb": {"dtype": "image", "shape": [1, 1, 3]},
                    "observation.images.left_wrist_rgb": {"dtype": "image", "shape": [1, 1, 3]},
                    "observation.images.right_wrist_rgb": {"dtype": "image", "shape": [1, 1, 3]}
                }
            });
            fs::write(meta.join("info.json"), serde_json::to_vec_pretty(&info).unwrap()).unwrap();

            let img_fields = Fields::from(vec![
                Field::new("bytes", DataType::Binary, true),
                Field::new("path", DataType::Utf8, true),
            ]);
            let mut fields = vec![
                Field::new("episode_index", DataType::Int64, false),
                Field::new("frame_index", DataType::Int64, false),
                Field::new("index", DataType::Int64, false),
                Field::new("task_index", DataType::Int64, false),
                Field::new("timestamp", DataType::Float64, false),
            ];
            let mut cols: Vec<arrow_array::ArrayRef> = vec![
                Arc::new(Int64Array::from(vec![0i64; n])),
                Arc::new(Int64Array::from((0..n as i64).collect::<Vec<_>>())),
                Arc::new(Int64Array::from((0..n as i64).collect::<Vec<_>>())),
                Arc::new(Int64Array::from(vec![0i64; n])),
                Arc::new(Float64Array::from(timestamps.to_vec())),
            ];
            const MIN_PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
            for cam in ["head_rgb", "left_wrist_rgb", "right_wrist_rgb"] {
                let col_name = format!("observation.images.{cam}");
                fields.push(Field::new(
                    col_name,
                    DataType::Struct(img_fields.clone()),
                    true,
                ));
                let mut sb = StructBuilder::new(
                    img_fields.clone(),
                    vec![Box::new(BinaryBuilder::new()), Box::new(StringBuilder::new())],
                );
                for fi in 0..n {
                    sb.field_builder::<BinaryBuilder>(0)
                        .unwrap()
                        .append_value(MIN_PNG);
                    sb.field_builder::<StringBuilder>(1)
                        .unwrap()
                        .append_value(format!("images/{cam}/episode-000000/frame-{fi:06}.png"));
                    sb.append(true);
                }
                cols.push(Arc::new(sb.finish()));
            }
            let schema = Arc::new(Schema::new(fields));
            let batch = RecordBatch::try_new(schema.clone(), cols).unwrap();
            let f = File::create(data.join("file-000.parquet")).unwrap();
            let mut w = ArrowWriter::try_new(f, schema, None).unwrap();
            w.write(&batch).unwrap();
            w.close().unwrap();

            let ep_schema = Arc::new(Schema::new(vec![
                Field::new("episode_index", DataType::Int64, false),
                Field::new("length", DataType::Int64, false),
                Field::new("data/chunk_index", DataType::Int64, false),
                Field::new("data/file_index", DataType::Int64, false),
                Field::new("dataset_from_index", DataType::Int64, false),
                Field::new("dataset_to_index", DataType::Int64, false),
            ]));
            let ep_batch = RecordBatch::try_new(
                ep_schema.clone(),
                vec![
                    Arc::new(Int64Array::from(vec![0i64])),
                    Arc::new(Int64Array::from(vec![n as i64])),
                    Arc::new(Int64Array::from(vec![0i64])),
                    Arc::new(Int64Array::from(vec![0i64])),
                    Arc::new(Int64Array::from(vec![0i64])),
                    Arc::new(Int64Array::from(vec![n as i64])),
                ],
            )
            .unwrap();
            let ef = File::create(ep_dir.join("file-000.parquet")).unwrap();
            let mut ew = ArrowWriter::try_new(ef, ep_schema, None).unwrap();
            ew.write(&ep_batch).unwrap();
            ew.close().unwrap();
        }

        // Exact 4070 boundary repro: 70 frames at 0.05s steps vs target_hz=30.0 (1.5/30.0 == 0.05 exact),
        // where IEEE-754 subtraction produces 0.05000000000000002 on >50% of steps.
        let boundary_dir = tempfile::tempdir().unwrap();
        let boundary_ts: Vec<f64> = (0..70).map(|i| i as f64 * 0.05).collect();
        write_ep_dataset(boundary_dir.path(), &boundary_ts, 30.0);
        let qa_ok = RecordingReleaseAdapter::compute_dataset_qa(
            boundary_dir.path(),
            "unitree_g1_23dof_dex1",
        )
        .unwrap();
        assert_eq!(qa_ok.dropped_frames, 0);
        assert!(qa_ok.validate(RecordingReleaseAdapter::DEFAULT_MAX_DROP_PCT).is_ok());

        // Real 20 Hz timestamps with matching 20 Hz info.json pass cleanly.
        let hz20_dir = tempfile::tempdir().unwrap();
        write_ep_dataset(hz20_dir.path(), &boundary_ts, 20.0);
        let qa_20 = RecordingReleaseAdapter::compute_dataset_qa(
            hz20_dir.path(),
            "unitree_g1_23dof_dex1",
        )
        .unwrap();
        assert_eq!(qa_20.dropped_frames, 0);
        assert!(qa_20.validate(RecordingReleaseAdapter::DEFAULT_MAX_DROP_PCT).is_ok());

        // >2x actual_hz vs target_hz divergence (2.0 Hz vs 20.0 Hz) MUST fail QA validation.
        let divergent = QaMetrics {
            total_frames: 40,
            dropped_frames: 0,
            missing_camera_frames: 0,
            actual_hz: 2.0,
            target_hz: 20.0,
        };
        assert!(divergent.validate(RecordingReleaseAdapter::DEFAULT_MAX_DROP_PCT).is_err());

        // Real dropped frame (0.08s gap at 30 Hz) must still be detected.
        let drop_dir = tempfile::tempdir().unwrap();
        let mut drop_ts: Vec<f64> = (0..10).map(|i| i as f64 * (1.0 / 30.0)).collect();
        drop_ts.push(drop_ts.last().unwrap() + 0.08);
        write_ep_dataset(drop_dir.path(), &drop_ts, 30.0);
        let qa_drop =
            RecordingReleaseAdapter::compute_dataset_qa(drop_dir.path(), "unitree_g1_23dof_dex1")
                .unwrap();
        assert!(qa_drop.dropped_frames >= 1);
    }
}
