//! Track C Pt.2 — Local Episode Manual Upload Queue (Sim & Real parity),
//! 4-state Cloud Dataset Sync Badge, TTL Edit Lease Heartbeat, and Optimistic Conflict Resolver.

use dorobot_studio_core::collection_task_client::{
    CloudTaskClient, CloudTaskError, CommitEditsRequest, EditConflictPayload, EpisodeEditPatch,
    UploadEpisodeReceipt,
};
use dorobot_studio_core::data::LeRobotDataset;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const LEASE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
pub const LEASE_TTL_MS: u64 = 60_000;
/// Default maximum allowed uncompressed tar size for a single-episode cloud upload (512 MiB),
/// aligned with `local_cloud_demo_server::MAX_EPISODE_UPLOAD_BYTES`.
pub const MAX_EPISODE_TAR_BYTES: u64 = 512 * 1024 * 1024;
pub const MIN_CONFIGURABLE_EPISODE_TAR_BYTES: u64 = 1024 * 1024;
pub const MAX_CONFIGURABLE_EPISODE_TAR_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Resolve the active single-episode tar byte cap from an explicit caller override,
/// `DOROBOT_MAX_EPISODE_TAR_BYTES`, or the default `MAX_EPISODE_TAR_BYTES` (512 MiB),
/// clamped to `[1 MiB, 4 GiB]`.
pub fn resolve_episode_tar_limit_bytes(override_bytes: Option<u64>) -> u64 {
    let raw = override_bytes
        .or_else(|| {
            std::env::var("DOROBOT_MAX_EPISODE_TAR_BYTES")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
        })
        .unwrap_or(MAX_EPISODE_TAR_BYTES);
    raw.clamp(
        MIN_CONFIGURABLE_EPISODE_TAR_BYTES,
        MAX_CONFIGURABLE_EPISODE_TAR_BYTES,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadItemStatus {
    PendingManualUpload,
    Uploading,
    Uploaded {
        record_id: String,
        dataset_revision: u64,
    },
    Failed(String),
}

impl UploadItemStatus {
    pub fn label(&self, en: bool) -> String {
        match (self, en) {
            (Self::PendingManualUpload, false) => "↑ 待上传".into(),
            (Self::PendingManualUpload, true) => "↑ Pending Upload".into(),
            (Self::Uploading, false) => "上传中…".into(),
            (Self::Uploading, true) => "Uploading…".into(),
            (Self::Uploaded { dataset_revision, .. }, false) => format!("已同步 (rev-{dataset_revision})"),
            (Self::Uploaded { dataset_revision, .. }, true) => format!("Synced (rev-{dataset_revision})"),
            (Self::Failed(err), false) => format!("失败: {err}"),
            (Self::Failed(err), true) => format!("Failed: {err}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadQueueItem {
    pub local_dataset_root: PathBuf,
    pub dataset_id: String,
    pub episode_index: u64,
    pub environment_mode: String,
    pub robot_profile: String,
    pub status: UploadItemStatus,
}

#[derive(Clone, Debug, Default)]
pub struct UploadQueueState {
    pub items: Vec<UploadQueueItem>,
}

impl UploadQueueState {
    pub fn enqueue(&mut self, item: UploadQueueItem) -> bool {
        let dup = self.items.iter().any(|existing| {
            existing.local_dataset_root == item.local_dataset_root
                && existing.dataset_id == item.dataset_id
                && existing.episode_index == item.episode_index
        });
        if dup {
            return false;
        }
        self.items.push(item);
        true
    }

    pub fn pending_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| {
                matches!(
                    i.status,
                    UploadItemStatus::PendingManualUpload
                        | UploadItemStatus::Uploading
                        | UploadItemStatus::Failed(_)
                )
            })
            .count()
    }

    pub fn mark_uploading(&mut self, idx: usize) {
        if let Some(item) = self.items.get_mut(idx) {
            item.status = UploadItemStatus::Uploading;
        }
    }

    pub fn mark_uploaded(&mut self, idx: usize, receipt: &UploadEpisodeReceipt) {
        if let Some(item) = self.items.get_mut(idx) {
            item.status = UploadItemStatus::Uploaded {
                record_id: receipt.record_id.clone(),
                dataset_revision: receipt.dataset_revision,
            };
        }
    }

    pub fn mark_failed(&mut self, idx: usize, err: impl Into<String>) {
        if let Some(item) = self.items.get_mut(idx) {
            item.status = UploadItemStatus::Failed(err.into());
        }
    }

    pub fn upload_one(
        client: &CloudTaskClient,
        item: &UploadQueueItem,
    ) -> Result<UploadEpisodeReceipt, CloudTaskError> {
        Self::upload_one_with_limits(client, item, None, None)
    }

    pub fn upload_one_with_limits(
        client: &CloudTaskClient,
        item: &UploadQueueItem,
        max_tar_bytes: Option<u64>,
        timeout_override: Option<Duration>,
    ) -> Result<UploadEpisodeReceipt, CloudTaskError> {
        struct TempArchiveGuard(PathBuf);
        impl Drop for TempArchiveGuard {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let tmp_path = std::env::temp_dir().join(format!(
            "dorobot-ep-{}-{}.tar",
            item.episode_index,
            uuid::Uuid::new_v4().simple()
        ));
        let guard = TempArchiveGuard(tmp_path);
        let mut limit = resolve_episode_tar_limit_bytes(max_tar_bytes);
        if max_tar_bytes.is_none() {
            if let Some(server_limit) = client.health().ok().and_then(|h| h.max_episode_upload_bytes)
            {
                limit = limit.min(resolve_episode_tar_limit_bytes(Some(server_limit)));
            }
        }
        let (written, idem_key) = pack_single_episode_tar_to_file(
            &item.local_dataset_root,
            item.episode_index,
            &item.environment_mode,
            &item.robot_profile,
            limit,
            &guard.0,
        )
        .map_err(CloudTaskError::ValidationFailed)?;
        let filename = format!("ep-{:06}.tar", item.episode_index);
        let timeout = timeout_override.unwrap_or_else(|| {
            dorobot_studio_core::collection_task_client::compute_episode_upload_timeout(written)
        });
        client.upload_episode_file_with_timeout(&item.dataset_id, &guard.0, &filename, &idem_key, timeout)
    }

    pub fn summary_lines(&self, en: bool) -> String {
        if self.items.is_empty() {
            return if en {
                "Upload queue empty".into()
            } else {
                "待传队列为空".into()
            };
        }
        self.items
            .iter()
            .map(|item| {
                format!(
                    "• {} ep#{} [{} · {}] — {}",
                    item.dataset_id,
                    item.episode_index,
                    item.environment_mode,
                    item.robot_profile,
                    item.status.label(en)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

const MAX_DIR_FILES: usize = 10_000;

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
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

fn ensure_no_symlink_or_reparse_chain(root: &Path, path: &Path) -> Result<(), String> {
    let root_meta =
        fs::symlink_metadata(root).map_err(|e| format!("stat {}: {e}", root.display()))?;
    if is_reparse_or_symlink(&root_meta) {
        return Err(format!(
            "refusing symlink or reparse point in episode archive: {}",
            root.display()
        ));
    }
    if path == root {
        return Ok(());
    }
    let rel = path
        .strip_prefix(root)
        .map_err(|e| format!("strip_prefix {}: {e}", path.display()))?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(seg) => {
                cur.push(seg);
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|e| format!("stat {}: {e}", cur.display()))?;
                if is_reparse_or_symlink(&meta) {
                    return Err(format!(
                        "refusing symlink or reparse point in episode archive: {}",
                        cur.display()
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "unsafe path component in episode archive: {}",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

fn collect_dir_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let dir_meta =
        fs::symlink_metadata(dir).map_err(|e| format!("stat {}: {e}", dir.display()))?;
    if is_reparse_or_symlink(&dir_meta) || !dir_meta.is_dir() {
        return Ok(());
    }
    let rd = fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        if meta.is_dir() {
            collect_dir_files(&path, out)?;
        } else if meta.is_file() {
            if out.len() >= MAX_DIR_FILES {
                return Err(format!(
                    "directory traversal limit exceeded ({MAX_DIR_FILES} files) under {}",
                    dir.display()
                ));
            }
            out.push(path);
        }
    }
    Ok(())
}

struct LimitedHashingWriter<W: Write> {
    inner: W,
    written: u64,
    max_bytes: u64,
    hasher: Sha256,
}

impl<W: Write> LimitedHashingWriter<W> {
    fn new(inner: W, max_bytes: u64) -> Self {
        Self {
            inner,
            written: 0,
            max_bytes,
            hasher: Sha256::new(),
        }
    }

    fn finish(mut self) -> io::Result<(W, u64, String)> {
        self.inner.flush()?;
        let sha = format!("{:x}", self.hasher.finalize());
        Ok((self.inner, self.written, sha))
    }
}

impl<W: Write> Write for LimitedHashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let next = self
            .written
            .checked_add(buf.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "tar archive size overflow"))?;
        if next > self.max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("episode tar exceeds maximum allowed size ({} bytes)", self.max_bytes),
            ));
        }
        self.inner.write_all(buf)?;
        self.hasher.update(buf);
        self.written = next;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn open_verified_regular_file(
    root: &Path,
    root_canon: &Path,
    path: &Path,
) -> Result<(File, u64), String> {
    ensure_no_symlink_or_reparse_chain(root, path)?;
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if is_reparse_or_symlink(&meta) {
        return Err(format!(
            "refusing symlink or reparse point in episode archive: {}",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "expected regular file in episode archive: {}",
            path.display()
        ));
    }
    let file_canon =
        fs::canonicalize(path).map_err(|e| format!("canonicalize {}: {e}", path.display()))?;
    if !file_canon.starts_with(root_canon) {
        return Err(format!(
            "refusing path escaping dataset root: {}",
            path.display()
        ));
    }
    let file = File::open(&file_canon).map_err(|e| format!("open {}: {e}", path.display()))?;
    let opened_meta = file
        .metadata()
        .map_err(|e| format!("fstat {}: {e}", path.display()))?;
    if is_reparse_or_symlink(&opened_meta) || !opened_meta.is_file() {
        return Err(format!(
            "expected regular file handle in episode archive: {}",
            path.display()
        ));
    }
    Ok((file, opened_meta.len()))
}

struct CollectedEpisodeSlice {
    verified_handles: Vec<(PathBuf, File, u64)>,
    cropped_parquet: Option<(TempFileGuard, u64)>,
    data_file: String,
    shared_data_bucket: bool,
    episode_frame_count: u64,
    video_slices: BTreeMap<String, serde_json::Value>,
}

struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn is_real_parquet_file(file: &mut File, len: u64) -> Result<bool, String> {
    use std::io::{Read, Seek, SeekFrom};
    if len < 12 {
        return Ok(false);
    }
    let mut head = [0u8; 4];
    let mut tail = [0u8; 4];
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("seek parquet header: {e}"))?;
    file.read_exact(&mut head)
        .map_err(|e| format!("read parquet header: {e}"))?;
    file.seek(SeekFrom::End(-4))
        .map_err(|e| format!("seek parquet footer: {e}"))?;
    file.read_exact(&mut tail)
        .map_err(|e| format!("read parquet footer: {e}"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("rewind parquet: {e}"))?;
    Ok(head == *b"PAR1" && tail == *b"PAR1")
}

/// Inspect an already-opened parquet handle for `episode_index`, failing closed on missing /
/// non-Int64 / NULL / negative `episode_index` values or row-count mismatch against
/// `declared_length`. When rows from any other episode are present, returns a `0o600` cropped
/// temp file containing only `episode_index` rows; otherwise returns `(None, false)` and leaves
/// the caller to stream the original verified handle with zero second open.
fn inspect_and_crop_parquet_handle(
    file: &File,
    src_display: &Path,
    episode_index: u64,
    declared_length: u64,
) -> Result<(Option<(TempFileGuard, u64)>, bool), String> {
    use arrow_array::{Array, Int64Array};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use parquet::arrow::ArrowWriter;
    use std::io::{Seek, SeekFrom};

    let mut reader_file = file
        .try_clone()
        .map_err(|e| format!("clone parquet handle {}: {e}", src_display.display()))?;
    reader_file
        .seek(SeekFrom::Start(0))
        .map_err(|e| format!("seek parquet handle {}: {e}", src_display.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(reader_file)
        .map_err(|e| format!("parse shared parquet {}: {e}", src_display.display()))?;
    let parquet_meta = std::sync::Arc::clone(builder.metadata());
    let file_meta = parquet_meta.file_metadata();
    let schema = std::sync::Arc::clone(builder.schema());
    let target_compression = parquet_meta
        .row_groups()
        .iter()
        .flat_map(|rg| rg.columns().iter())
        .map(|col| col.compression())
        .find(|c| *c != parquet::basic::Compression::UNCOMPRESSED)
        .unwrap_or(parquet::basic::Compression::SNAPPY);
    let writer_props = parquet::file::properties::WriterProperties::builder()
        .set_compression(target_compression)
        .build();
    let reader = builder
        .build()
        .map_err(|e| format!("build shared parquet reader {}: {e}", src_display.display()))?;
    let Some(ep_col_idx) = schema
        .fields()
        .iter()
        .position(|f| f.name() == "episode_index")
    else {
        return Err(format!(
            "parquet {} is missing episode_index column",
            src_display.display()
        ));
    };

    let tmp_path = std::env::temp_dir().join(format!(
        "dorobot-ep-crop-{}-{}.parquet",
        episode_index,
        uuid::Uuid::new_v4().simple()
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let out_file = opts
        .open(&tmp_path)
        .map_err(|e| format!("create cropped parquet {}: {e}", tmp_path.display()))?;
    let guard = TempFileGuard(tmp_path);

    let mut writer = ArrowWriter::try_new(out_file, schema, Some(writer_props))
        .map_err(|e| format!("init cropped parquet writer: {e}"))?;
    if let Some(kvs) = file_meta.key_value_metadata() {
        for kv in kvs {
            if kv.key != "ARROW:schema" {
                writer.append_key_value_metadata(kv.clone());
            }
        }
    }
    let mut matched_rows = 0u64;
    let mut has_other_episodes = false;
    for batch_res in reader {
        let batch = batch_res.map_err(|e| format!("read parquet batch: {e}"))?;
        let Some(ep_col) = batch.column(ep_col_idx).as_any().downcast_ref::<Int64Array>() else {
            return Err("parquet episode_index column must be Int64".into());
        };
        let n = batch.num_rows();
        let mut i = 0usize;
        while i < n {
            if ep_col.is_null(i) {
                return Err(format!(
                    "parquet {} contains null episode_index at row {i}",
                    src_display.display()
                ));
            }
            let v = ep_col.value(i);
            if v < 0 {
                return Err(format!(
                    "parquet {} contains negative episode_index {v}",
                    src_display.display()
                ));
            }
            if v as u64 == episode_index {
                let start = i;
                while i < n {
                    if ep_col.is_null(i) {
                        return Err(format!(
                            "parquet {} contains null episode_index at row {i}",
                            src_display.display()
                        ));
                    }
                    let nv = ep_col.value(i);
                    if nv < 0 {
                        return Err(format!(
                            "parquet {} contains negative episode_index {nv}",
                            src_display.display()
                        ));
                    }
                    if nv as u64 != episode_index {
                        break;
                    }
                    i += 1;
                }
                let len = i - start;
                let sliced = batch.slice(start, len);
                writer
                    .write(&sliced)
                    .map_err(|e| format!("write cropped parquet batch: {e}"))?;
                matched_rows = matched_rows.saturating_add(len as u64);
            } else {
                has_other_episodes = true;
                i += 1;
            }
        }
    }
    if matched_rows == 0 {
        return Err(format!(
            "episode {episode_index} has zero rows in parquet {}",
            src_display.display()
        ));
    }
    if matched_rows != declared_length {
        return Err(format!(
            "episode {episode_index} row count mismatch in {}: found {matched_rows}, metadata declares {declared_length}",
            src_display.display()
        ));
    }
    if !has_other_episodes {
        drop(writer);
        drop(guard);
        return Ok((None, false));
    }
    writer
        .close()
        .map_err(|e| format!("finalize cropped parquet: {e}"))?;
    let cropped_len = fs::metadata(&guard.0)
        .map_err(|e| format!("stat cropped parquet: {e}"))?
        .len();
    Ok((Some((guard, cropped_len)), true))
}

fn collect_single_episode_files(
    dataset_root: &Path,
    episode_index: u64,
) -> Result<CollectedEpisodeSlice, String> {
    ensure_no_symlink_or_reparse_chain(dataset_root, dataset_root)?;
    let root_canon = fs::canonicalize(dataset_root)
        .map_err(|e| format!("canonicalize {}: {e}", dataset_root.display()))?;
    let dataset = LeRobotDataset::open(dataset_root)
        .map_err(|e| format!("open dataset {}: {e}", dataset_root.display()))?;
    let ep = dataset
        .get_episode_metadata(episode_index)
        .ok_or_else(|| format!("episode {episode_index} not found in dataset metadata"))?;

    for (feat_name, feat) in &dataset.info.features {
        if (feat_name.starts_with("observation.images.")
            || matches!(feat.dtype.as_str(), "image" | "video")
            || feat.dtype.contains("video"))
            && !LeRobotDataset::is_safe_path_component(feat_name)
        {
            return Err(format!(
                "unsafe declared media feature name in dataset info.json: {feat_name:?}"
            ));
        }
    }

    let mut selected = BTreeSet::<PathBuf>::new();
    let mut opened_handles = BTreeMap::<PathBuf, (File, u64)>::new();

    // 1. Metadata tree (non-symlink regular files, bounded traversal).
    let meta_dir = dataset_root.join("meta");
    if meta_dir.exists() {
        ensure_no_symlink_or_reparse_chain(dataset_root, &meta_dir)?;
        if meta_dir.is_dir() {
            let mut meta_files = Vec::new();
            collect_dir_files(&meta_dir, &mut meta_files)?;
            selected.extend(meta_files);
        }
    }

    // 2. Exact parquet data file resolved from LeRobot metadata (never fall back to whole dir).
    // Inspect and crop via the SAME verified handle whenever the dataset declares v3 or the file
    // is a real Parquet file, even when legacy v3 omits `data/chunk_index` / `data/file_index`.
    let parquet_path = dataset
        .episode_parquet_path(episode_index)
        .map_err(|e| format!("resolve parquet for episode {episode_index}: {e}"))?;
    let (mut pq_fh, pq_len) = open_verified_regular_file(dataset_root, &root_canon, &parquet_path)?;
    let data_file = parquet_path
        .strip_prefix(dataset_root)
        .map_err(|e| format!("strip_prefix parquet: {e}"))?
        .to_string_lossy()
        .replace('\\', "/");
    let is_v3_declared = {
        let ver = dataset.info.codebase_version.trim();
        let ver_num = ver
            .strip_prefix('v')
            .or_else(|| ver.strip_prefix('V'))
            .unwrap_or(ver);
        ver_num.starts_with("3.") || ver_num == "3"
    };
    let meta_shared_data_bucket = ep.data_file.is_some()
        && dataset
            .episodes
            .iter()
            .any(|other| other.episode_index != episode_index && other.data_file == ep.data_file);
    let must_inspect_parquet = is_v3_declared || is_real_parquet_file(&mut pq_fh, pq_len)?;
    let (cropped_parquet, shared_data_bucket) = if must_inspect_parquet {
        let (cropped, has_other) = inspect_and_crop_parquet_handle(
            &pq_fh,
            &parquet_path,
            episode_index,
            ep.length as u64,
        )?;
        (cropped, meta_shared_data_bucket || has_other)
    } else {
        (None, meta_shared_data_bucket)
    };
    if cropped_parquet.is_none() {
        opened_handles.insert(parquet_path.clone(), (pq_fh, pq_len));
        selected.insert(parquet_path);
    }

    // 3. Exact video files resolved from LeRobot metadata (never fall back to whole dir).
    let video_paths = dataset
        .episode_video_paths(episode_index)
        .map_err(|e| format!("resolve videos for episode {episode_index}: {e}"))?;
    let mut video_slices = BTreeMap::new();
    for (cam_key, path) in video_paths {
        if !LeRobotDataset::is_safe_path_component(&cam_key) {
            return Err(format!("unsafe video camera key in episode archive: {cam_key:?}"));
        }
        let (vh, vlen) = open_verified_regular_file(dataset_root, &root_canon, &path)?;
        let rel_vid = path
            .strip_prefix(dataset_root)
            .map_err(|e| format!("strip_prefix video: {e}"))?
            .to_string_lossy()
            .replace('\\', "/");
        let (from_ts, shared_video_bucket) = match ep.video_files.get(&cam_key) {
            Some((chunk, file, start)) => {
                let shared = dataset.episodes.iter().any(|other| {
                    other.episode_index != episode_index
                        && other
                            .video_files
                            .get(&cam_key)
                            .is_some_and(|(oc, of, _)| oc == chunk && of == file)
                });
                (*start, shared)
            }
            None => (0.0, false),
        };
        let to_ts = ep
            .video_to_timestamps
            .get(&cam_key)
            .copied()
            .unwrap_or_else(|| from_ts + (ep.length as f64 / dataset.info.fps));
        video_slices.insert(
            cam_key,
            serde_json::json!({
                "path": rel_vid,
                "shared_video_bucket": shared_video_bucket,
                "from_timestamp_s": from_ts,
                "to_timestamp_s": to_ts,
            }),
        );
        opened_handles.insert(path.clone(), (vh, vlen));
        selected.insert(path);
    }

    // 4. External PNG frame directories: images/<cam>/episode-NNNNNN or episode_NNNNNN only.
    // Declared feature names were validated above; ignore undeclared stray invalid directory names
    // so one unrelated entry under images/ cannot block all episode uploads.
    let images_dir = dataset_root.join("images");
    if images_dir.exists() {
        ensure_no_symlink_or_reparse_chain(dataset_root, &images_dir)?;
        if images_dir.is_dir() {
            let rd = fs::read_dir(&images_dir)
                .map_err(|e| format!("read_dir {}: {e}", images_dir.display()))?;
            let mut cam_dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            cam_dirs.sort();
            for cam_dir in cam_dirs {
                let Some(cam_name) = cam_dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !LeRobotDataset::is_safe_path_component(cam_name) {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(&cam_dir) else {
                    continue;
                };
                if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                    continue;
                }
                for ep_dir_name in [
                    format!("episode-{episode_index:06}"),
                    format!("episode_{episode_index:06}"),
                ] {
                    let ep_dir = cam_dir.join(ep_dir_name);
                    if let Ok(ep_meta) = fs::symlink_metadata(&ep_dir) {
                        if !is_reparse_or_symlink(&ep_meta) && ep_meta.is_dir() {
                            let mut img_files = Vec::new();
                            collect_dir_files(&ep_dir, &mut img_files)?;
                            selected.extend(img_files);
                        }
                    }
                }
            }
        }
    }

    let mut verified_handles = Vec::with_capacity(selected.len());
    for path in selected {
        let (fh, len) = match opened_handles.remove(&path) {
            Some(pair) => pair,
            None => open_verified_regular_file(dataset_root, &root_canon, &path)?,
        };
        verified_handles.push((path, fh, len));
    }

    Ok(CollectedEpisodeSlice {
        verified_handles,
        cropped_parquet,
        data_file,
        shared_data_bucket,
        episode_frame_count: ep.length as u64,
        video_slices,
    })
}

fn build_episode_idempotency_key(dataset_root: &Path, episode_index: u64, sha_hex: &str) -> String {
    let ds_slug = dataset_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dataset")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect::<String>();
    format!("ep-{ds_slug}-ep{episode_index}-{}", &sha_hex[..16])
}

/// Stream a single-episode LeRobot v3 USTAR `.tar` archive into `writer` with a hard byte cap,
/// returning `(bytes_written, idempotency_key)`.
///
/// **v3 Bucketed Slice Contract**: LeRobot v3 datasets may pack multiple episodes into shared
/// `data/chunk-XXX/file-YYY.parquet` and `videos/<cam>/chunk-XXX/file-YYY.mp4` bucket files.
/// This packer always includes the exact metadata-referenced bucket file(s) without falling back
/// to unrelated chunks or sibling directories, and records `data_file`, `shared_data_bucket`, and
/// `video_slices` (`path` + `from_timestamp_s`) in `dorobot_episode_provenance.json` so receivers
/// slice the exact episode rows and video range.
pub fn pack_single_episode_tar_to_writer<W: Write>(
    dataset_root: &Path,
    episode_index: u64,
    environment_mode: &str,
    robot_profile: &str,
    max_bytes: u64,
    writer: W,
) -> Result<(u64, String), String> {
    use std::io::{Seek, SeekFrom};

    let slice = collect_single_episode_files(dataset_root, episode_index)?;
    let data_cropped = slice.cropped_parquet.is_some();
    let prov = serde_json::json!({
        "schema_version": 2,
        "episode_index": episode_index,
        "environment_mode": environment_mode,
        "robot_profile": robot_profile,
        "meta_scope": "dataset_snapshot",
        "episode_frame_count": slice.episode_frame_count,
        "data_file": slice.data_file,
        "shared_data_bucket": slice.shared_data_bucket,
        "data_cropped_to_episode": data_cropped,
        "video_slices": slice.video_slices,
    });
    let prov_bytes = serde_json::to_vec(&prov).map_err(|e| e.to_string())?;

    // Fast pre-flight byte estimate including 512-byte headers, block padding, and EOF trailer.
    let pad512 = |len: u64| -> Option<u64> {
        let rem = len % 512;
        if rem == 0 {
            Some(len)
        } else {
            len.checked_add(512 - rem)
        }
    };
    let mut est_bytes = 1024u64;
    for (_, _, len) in &slice.verified_handles {
        let padded = pad512(*len).ok_or_else(|| "tar archive size overflow".to_string())?;
        est_bytes = est_bytes
            .checked_add(512)
            .and_then(|n| n.checked_add(padded))
            .ok_or_else(|| "tar archive size overflow".to_string())?;
        if est_bytes > max_bytes {
            return Err(format!(
                "episode tar exceeds maximum allowed size ({max_bytes} bytes)"
            ));
        }
    }
    if let Some((_, len)) = &slice.cropped_parquet {
        let padded = pad512(*len).ok_or_else(|| "tar archive size overflow".to_string())?;
        est_bytes = est_bytes
            .checked_add(512)
            .and_then(|n| n.checked_add(padded))
            .ok_or_else(|| "tar archive size overflow".to_string())?;
        if est_bytes > max_bytes {
            return Err(format!(
                "episode tar exceeds maximum allowed size ({max_bytes} bytes)"
            ));
        }
    }
    let prov_padded = pad512(prov_bytes.len() as u64)
        .ok_or_else(|| "tar archive size overflow".to_string())?;
    est_bytes = est_bytes
        .checked_add(512)
        .and_then(|n| n.checked_add(prov_padded))
        .ok_or_else(|| "tar archive size overflow".to_string())?;
    if est_bytes > max_bytes {
        return Err(format!(
            "episode tar exceeds maximum allowed size ({max_bytes} bytes)"
        ));
    }

    let limited = LimitedHashingWriter::new(writer, max_bytes);
    let mut builder = tar::Builder::new(limited);
    for (path, mut fh, expected_len) in slice.verified_handles {
        let rel = path
            .strip_prefix(dataset_root)
            .map_err(|e| format!("strip_prefix: {e}"))?;
        let actual_len = fh
            .metadata()
            .map_err(|e| format!("fstat {}: {e}", rel.display()))?
            .len();
        if actual_len != expected_len {
            return Err(format!(
                "file size changed during episode archive build: {}",
                rel.display()
            ));
        }
        fh.seek(SeekFrom::Start(0))
            .map_err(|e| format!("rewind {}: {e}", rel.display()))?;
        let mut fh_hdr = tar::Header::new_ustar();
        fh_hdr.set_size(actual_len);
        fh_hdr.set_mode(0o644);
        fh_hdr.set_mtime(0);
        fh_hdr.set_uid(0);
        fh_hdr.set_gid(0);
        fh_hdr.set_cksum();
        builder
            .append_data(&mut fh_hdr, rel, &mut fh)
            .map_err(|e| format!("tar append {}: {e}", rel.display()))?;
    }
    if let Some((guard, expected_len)) = &slice.cropped_parquet {
        let mut fh =
            File::open(&guard.0).map_err(|e| format!("open cropped parquet: {e}"))?;
        let actual_len = fh
            .metadata()
            .map_err(|e| format!("fstat cropped parquet: {e}"))?
            .len();
        if actual_len != *expected_len {
            return Err("cropped parquet size changed during episode archive build".into());
        }
        let mut pq_hdr = tar::Header::new_ustar();
        pq_hdr.set_size(actual_len);
        pq_hdr.set_mode(0o644);
        pq_hdr.set_mtime(0);
        pq_hdr.set_uid(0);
        pq_hdr.set_gid(0);
        pq_hdr.set_cksum();
        builder
            .append_data(&mut pq_hdr, &slice.data_file, &mut fh)
            .map_err(|e| format!("tar append {}: {e}", slice.data_file))?;
    }
    let mut hdr = tar::Header::new_ustar();
    hdr.set_size(prov_bytes.len() as u64);
    hdr.set_mode(0o644);
    hdr.set_mtime(0);
    hdr.set_uid(0);
    hdr.set_gid(0);
    hdr.set_cksum();
    builder
        .append_data(&mut hdr, "dorobot_episode_provenance.json", &prov_bytes[..])
        .map_err(|e| format!("append provenance: {e}"))?;
    builder.finish().map_err(|e| format!("tar finish: {e}"))?;
    let limited = builder.into_inner().map_err(|e| format!("tar finalize: {e}"))?;
    let (_inner, written, sha) = limited.finish().map_err(|e| format!("tar flush: {e}"))?;
    Ok((written, build_episode_idempotency_key(dataset_root, episode_index, &sha)))
}

/// Stream a single-episode tar archive directly to a newly created `dest_path` (mode `0o600` on
/// unix) with a hard byte cap.
pub fn pack_single_episode_tar_to_file(
    dataset_root: &Path,
    episode_index: u64,
    environment_mode: &str,
    robot_profile: &str,
    max_bytes: u64,
    dest_path: &Path,
) -> Result<(u64, String), String> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(dest_path)
        .map_err(|e| format!("create archive {}: {e}", dest_path.display()))?;
    let writer = BufWriter::new(file);
    let res = pack_single_episode_tar_to_writer(
        dataset_root,
        episode_index,
        environment_mode,
        robot_profile,
        max_bytes,
        writer,
    );
    if res.is_err() {
        let _ = fs::remove_file(dest_path);
    }
    res
}

/// Pack a local LeRobot v3 episode into an in-memory USTAR `.tar` archive bounded by `max_bytes`.
fn pack_single_episode_tar_with_limit(
    dataset_root: &Path,
    episode_index: u64,
    environment_mode: &str,
    robot_profile: &str,
    max_bytes: u64,
) -> Result<(Vec<u8>, String), String> {
    let mut out = Vec::new();
    let (_written, idem_key) = pack_single_episode_tar_to_writer(
        dataset_root,
        episode_index,
        environment_mode,
        robot_profile,
        max_bytes,
        &mut out,
    )?;
    Ok((out, idem_key))
}

/// Pack a local LeRobot v3 episode directory slice into an uncompressed USTAR `.tar` archive
/// plus provenance metadata (`environment_mode`, `robot_profile`, `episode_index`), bounded by
/// `MAX_EPISODE_TAR_BYTES`.
pub fn pack_single_episode_tar(
    dataset_root: &Path,
    episode_index: u64,
    environment_mode: &str,
    robot_profile: &str,
) -> Result<(Vec<u8>, String), String> {
    pack_single_episode_tar_with_limit(
        dataset_root,
        episode_index,
        environment_mode,
        robot_profile,
        MAX_EPISODE_TAR_BYTES,
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DatasetSyncState {
    #[default]
    Synced,
    PendingUpload,
    RemoteAhead,
    Conflict,
}

impl DatasetSyncState {
    /// Human label and WCAG 2.2 4-tone index matching `style::set_banner_tone`:
    /// `1` = green (Synced), `2` = amber (PendingUpload), `0` = neutral/info (RemoteAhead), `3` = danger (Conflict).
    pub const fn label_and_tone(self, en: bool) -> (&'static str, u8) {
        match (self, en) {
            (Self::Synced, false) => ("已同步", 1),
            (Self::Synced, true) => ("Synced", 1),
            (Self::PendingUpload, false) => ("↑ 待上传", 2),
            (Self::PendingUpload, true) => ("↑ Pending Upload", 2),
            (Self::RemoteAhead, false) => ("↓ 云端更新", 0),
            (Self::RemoteAhead, true) => ("↓ Remote Ahead", 0),
            (Self::Conflict, false) => ("⇅ 版本冲突", 3),
            (Self::Conflict, true) => ("⇅ Conflict", 3),
        }
    }
}

pub fn compute_sync_state(
    local_base_rev: u64,
    remote_rev: u64,
    dirty_episode_indices: &[u64],
    server_bumped_episodes: &[u64],
    pending_uploads: usize,
    has_conflict: bool,
) -> DatasetSyncState {
    if has_conflict {
        return DatasetSyncState::Conflict;
    }
    if remote_rev > local_base_rev && !dirty_episode_indices.is_empty() {
        let bumped: BTreeSet<u64> = server_bumped_episodes.iter().copied().collect();
        if dirty_episode_indices.iter().any(|idx| bumped.contains(idx)) {
            return DatasetSyncState::Conflict;
        }
    }
    if !dirty_episode_indices.is_empty() || pending_uploads > 0 {
        return DatasetSyncState::PendingUpload;
    }
    if remote_rev > local_base_rev {
        return DatasetSyncState::RemoteAhead;
    }
    DatasetSyncState::Synced
}

#[derive(Clone, Debug)]
pub struct ActiveLeaseHandle {
    pub dataset_id: String,
    pub lease_id: String,
    pub holder_subject: String,
    pub expires_at_ms: f64,
    pub last_heartbeat: Instant,
}

impl ActiveLeaseHandle {
    pub fn should_renew(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_heartbeat) >= LEASE_HEARTBEAT_INTERVAL
    }
}

pub fn format_lease_locked_banner(holder_subject: &str, en: bool) -> String {
    if en {
        format!("🔒 Currently edited by {holder_subject} (read-only)")
    } else {
        format!("🔒 正由 {holder_subject} 编辑中（只读）")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    KeepLocal,
    AcceptCloud,
}

#[derive(Clone, Debug)]
pub struct PendingEditConflict {
    pub dataset_id: String,
    pub payload: EditConflictPayload,
    pub non_conflicting_patches: Vec<EpisodeEditPatch>,
    pub resolutions: BTreeMap<u64, ConflictChoice>,
}

impl PendingEditConflict {
    pub fn new(
        dataset_id: String,
        payload: EditConflictPayload,
        non_conflicting_patches: Vec<EpisodeEditPatch>,
    ) -> Self {
        let mut resolutions = BTreeMap::new();
        for item in &payload.conflicting_episodes {
            resolutions.insert(item.episode_index, ConflictChoice::KeepLocal);
        }
        Self {
            dataset_id,
            payload,
            non_conflicting_patches,
            resolutions,
        }
    }

    pub fn set_choice(&mut self, episode_index: u64, choice: ConflictChoice) {
        self.resolutions.insert(episode_index, choice);
    }

    pub fn build_resolved_commit_request(&self, lease_id: Option<&str>) -> CommitEditsRequest {
        let mut edits = self.non_conflicting_patches.clone();
        for item in &self.payload.conflicting_episodes {
            match self
                .resolutions
                .get(&item.episode_index)
                .copied()
                .unwrap_or(ConflictChoice::KeepLocal)
            {
                ConflictChoice::KeepLocal => edits.push(item.client_edit.clone()),
                ConflictChoice::AcceptCloud => {
                    edits.push(EpisodeEditPatch {
                        episode_index: item.episode_index,
                        deleted: Some(item.server_state.deleted),
                        task: Some(item.server_state.task.clone()),
                        trim_start_frame: Some(item.server_state.trim_start_frame),
                        trim_end_frame: Some(item.server_state.trim_end_frame),
                        quality_tags: Some(item.server_state.quality_tags.clone()),
                        note: Some(item.server_state.note.clone()),
                    });
                }
            }
        }
        CommitEditsRequest {
            base_revision: self.payload.server_revision,
            lease_id: lease_id.map(String::from),
            episode_edits: edits,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_studio_core::collection_task_client::{
        CloudEndpointPolicy, CreateCollectionTaskRequest,
    };
    use dorobot_studio_core::local_cloud_demo_server::LocalCloudDemoServer;

    fn make_minimal_dataset_dir_for_ep(name: &str, ep_idx: i64) -> PathBuf {
        use crate::unified_orchestration::sim_loopback::{
            append_v3_episodes_parquet, upsert_v3_tasks_parquet,
        };
        let dir = std::env::temp_dir().join(format!("{name}_{}", uuid::Uuid::new_v4()));
        let meta_dir = dir.join("meta");
        fs::create_dir_all(&meta_dir).unwrap();
        fs::create_dir_all(dir.join("data").join("chunk-000")).unwrap();
        upsert_v3_tasks_parquet(&meta_dir, "demo_task").unwrap();
        append_v3_episodes_parquet(&meta_dir, ep_idx, "demo_task", 10, 0, 0, 0, 10).unwrap();
        fs::write(
            meta_dir.join("info.json"),
            r#"{"robot_type":"unitree_g1_23dof_dex1","fps":30.0,"chunks_size":1000,"total_episodes":1,"total_frames":10}"#,
        )
        .unwrap();
        fs::write(dir.join("data").join("chunk-000").join("file-000.parquet"), b"PAR1fake").unwrap();
        dir
    }

    fn make_minimal_dataset_dir(name: &str) -> PathBuf {
        make_minimal_dataset_dir_for_ep(name, 0)
    }

    #[test]
    fn dataset_sync_badge_transitions_all_four_states_and_lease_lock() {
        assert_eq!(
            compute_sync_state(3, 3, &[], &[], 0, false),
            DatasetSyncState::Synced
        );
        assert_eq!(
            DatasetSyncState::Synced.label_and_tone(false),
            ("已同步", 1)
        );
        assert_eq!(
            compute_sync_state(3, 3, &[1], &[], 0, false),
            DatasetSyncState::PendingUpload
        );
        assert_eq!(
            compute_sync_state(3, 3, &[], &[], 2, false),
            DatasetSyncState::PendingUpload
        );
        assert_eq!(
            DatasetSyncState::PendingUpload.label_and_tone(false),
            ("↑ 待上传", 2)
        );
        assert_eq!(
            compute_sync_state(3, 5, &[], &[0], 0, false),
            DatasetSyncState::RemoteAhead
        );
        assert_eq!(
            DatasetSyncState::RemoteAhead.label_and_tone(false),
            ("↓ 云端更新", 0)
        );
        assert_eq!(
            compute_sync_state(3, 5, &[1], &[1], 0, false),
            DatasetSyncState::Conflict
        );
        assert_eq!(
            compute_sync_state(3, 3, &[], &[], 0, true),
            DatasetSyncState::Conflict
        );
        assert_eq!(
            DatasetSyncState::Conflict.label_and_tone(false),
            ("⇅ 版本冲突", 3)
        );
        assert_eq!(
            format_lease_locked_banner("bob", false),
            "🔒 正由 bob 编辑中（只读）"
        );

        let now = Instant::now();
        let h = ActiveLeaseHandle {
            dataset_id: "ds".into(),
            lease_id: "l1".into(),
            holder_subject: "dora".into(),
            expires_at_ms: 0.0,
            last_heartbeat: now - Duration::from_secs(21),
        };
        assert!(h.should_renew(now));
    }

    #[test]
    fn sim_keep_and_save_queues_real_multipart_archive_upload_and_resolves_conflict() {
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        let (dora, _) =
            CloudTaskClient::login_password(&url, "dora", "dora123", CloudEndpointPolicy::default())
                .unwrap();
        let (bob, _) =
            CloudTaskClient::login_password(&url, "bob", "bob123", CloudEndpointPolicy::default())
                .unwrap();

        let task = dora
            .create_task_meta(
                &CreateCollectionTaskRequest {
                    project: "g1-tabletop".into(),
                    scene: "g1-dex1-tabletop-sim-scene@1".into(),
                    robot_type: "unitree_g1_23dof_dex1".into(),
                    device_id: Some("g1-sim-01".into()),
                    dataflow_template: "g1_sim_vr_collect.yml".into(),
                    target_episodes: 5,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "pick".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec!["head_rgb".into()],
                    atomic_steps: vec![],
                    assignee: None,
                },
                Some("sim"),
                "idem-m6-task",
            )
            .unwrap();

        let ds_dir = make_minimal_dataset_dir("m6_sim_upload");
        let mut queue = UploadQueueState::default();
        assert!(queue.enqueue(UploadQueueItem {
            local_dataset_root: ds_dir.clone(),
            dataset_id: task.dataset_id.clone(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert_eq!(
            compute_sync_state(0, 0, &[], &[], queue.pending_count(), false),
            DatasetSyncState::PendingUpload
        );

        let receipt = UploadQueueState::upload_one(&dora, &queue.items[0]).unwrap();
        queue.mark_uploaded(0, &receipt);
        assert_eq!(queue.pending_count(), 0);
        let base_rev = receipt.dataset_revision;
        assert_eq!(
            compute_sync_state(base_rev, base_rev, &[], &[], queue.pending_count(), false),
            DatasetSyncState::Synced
        );

        // Verify service.rs contains no hardcoded "local://" cloud URL on KeepAndSave
        let service_src = include_str!("../unified_orchestration/service.rs");
        assert!(
            !service_src.contains("format!(\"local://{}\""),
            "KeepAndSave must not fabricate local:// cloud URLs"
        );

        // Concurrent edit conflict: bob edits ep 0 while dora also edits ep 0 from base_rev
        let bob_lease = bob
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let bob_commit = bob
            .commit_dataset_edits(
                &task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: Some(bob_lease.lease_id.clone()),
                    episode_edits: vec![EpisodeEditPatch {
                        episode_index: 0,
                        note: Some("bob-note".into()),
                        ..Default::default()
                    }],
                },
            )
            .unwrap();
        let _ = bob.release_dataset_lease(&task.dataset_id, &bob_lease.lease_id);

        // Verify lease lock check against active holder
        let dora_lease = dora
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let conflict_err = dora
            .commit_dataset_edits(
                &task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: Some(dora_lease.lease_id.clone()),
                    episode_edits: vec![EpisodeEditPatch {
                        episode_index: 0,
                        note: Some("dora-note".into()),
                        ..Default::default()
                    }],
                },
            )
            .unwrap_err();
        let payload = match conflict_err {
            CloudTaskError::EditConflict(p) => *p,
            other => panic!("expected EditConflict, got {other:?}"),
        };
        assert_eq!(payload.server_revision, bob_commit.revision);
        assert_eq!(
            compute_sync_state(base_rev, payload.server_revision, &[0], &[0], 0, true),
            DatasetSyncState::Conflict
        );

        let mut conflict = PendingEditConflict::new(task.dataset_id.clone(), payload, Vec::new());
        conflict.set_choice(0, ConflictChoice::KeepLocal);
        let req = conflict.build_resolved_commit_request(Some(&dora_lease.lease_id));
        let resolved = dora.commit_dataset_edits(&task.dataset_id, &req).unwrap();
        assert_eq!(resolved.revision, bob_commit.revision + 1);
        let _ = dora.release_dataset_lease(&task.dataset_id, &dora_lease.lease_id);

        let _ = fs::remove_dir_all(&ds_dir);
        srv.stop();
    }

    #[test]
    fn g19_multi_episode_upload_queue_ttl_lease_and_mixed_409_conflict_e2e() {
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        let (dora, _) =
            CloudTaskClient::login_password(&url, "dora", "dora123", CloudEndpointPolicy::default())
                .unwrap();
        let (bob, _) =
            CloudTaskClient::login_password(&url, "bob", "bob123", CloudEndpointPolicy::default())
                .unwrap();

        let task = dora
            .create_task_meta(
                &CreateCollectionTaskRequest {
                    project: "g1-tabletop".into(),
                    scene: "g1-dex1-tabletop-sim-scene@1".into(),
                    robot_type: "unitree_g1_23dof_dex1".into(),
                    device_id: Some("g1-sim-01".into()),
                    dataflow_template: "g1_sim_vr_collect.yml".into(),
                    target_episodes: 5,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "pick-place-g19".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec!["head_rgb".into()],
                    atomic_steps: vec![],
                    assignee: None,
                },
                Some("sim"),
                "idem-g19-task",
            )
            .unwrap();

        // Two distinct local episode directories (ep0 & ep1).
        let ep0_dir = make_minimal_dataset_dir_for_ep("g19_ep0", 0);
        let ep1_dir = make_minimal_dataset_dir_for_ep("g19_ep1", 1);
        fs::write(
            ep1_dir.join("data").join("chunk-000").join("file-000.parquet"),
            b"PAR1episode-one-distinct-bytes",
        )
        .unwrap();

        let mut queue = UploadQueueState::default();
        assert!(queue.enqueue(UploadQueueItem {
            local_dataset_root: ep0_dir.clone(),
            dataset_id: task.dataset_id.clone(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        // Duplicate enqueue for identical (root, dataset_id, episode_index) is rejected.
        assert!(!queue.enqueue(UploadQueueItem {
            local_dataset_root: ep0_dir.clone(),
            dataset_id: task.dataset_id.clone(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert!(queue.enqueue(UploadQueueItem {
            local_dataset_root: ep1_dir.clone(),
            dataset_id: task.dataset_id.clone(),
            episode_index: 1,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert_eq!(queue.pending_count(), 2);

        // Upload ep0 + verify idempotent replay returns identical record_id without double counting.
        queue.mark_uploading(0);
        let r0 = UploadQueueState::upload_one(&dora, &queue.items[0]).unwrap();
        let r0_replay = UploadQueueState::upload_one(&dora, &queue.items[0]).unwrap();
        assert_eq!(r0.record_id, r0_replay.record_id);
        queue.mark_uploaded(0, &r0);
        assert_eq!(queue.pending_count(), 1);

        // Simulate transient failure on ep1 -> remains retryable -> retry succeeds.
        queue.mark_failed(1, "transient network reset");
        assert_eq!(queue.pending_count(), 1);
        assert!(queue.items[1].status.label(false).contains("失败"));
        let r1 = UploadQueueState::upload_one(&dora, &queue.items[1]).unwrap();
        queue.mark_uploaded(1, &r1);
        assert_eq!(queue.pending_count(), 0);

        let task_after = dora.get_task_meta(&task.task_id).unwrap();
        assert_eq!(task_after.completed_episodes, 2);
        let ep_list = dora.list_dataset_episodes(&task.dataset_id).unwrap();
        assert_eq!(ep_list.episodes.len(), 2);
        let base_rev = ep_list.revision;

        // TTL lease exclusivity, 423 EditLocked, renewal, and release handoff.
        let dora_lease = dora
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let bob_err = bob
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap_err();
        assert!(
            matches!(bob_err, CloudTaskError::EditLocked { ref holder_subject, .. } if holder_subject == "dora"),
            "expected EditLocked held by dora, got {bob_err:?}"
        );
        let renewed = dora
            .acquire_dataset_lease(&task.dataset_id, Some(&dora_lease.lease_id), LEASE_TTL_MS)
            .unwrap();
        assert_eq!(renewed.lease_id, dora_lease.lease_id);
        assert!(renewed.expires_at_ms >= dora_lease.expires_at_ms);
        dora.release_dataset_lease(&task.dataset_id, &dora_lease.lease_id)
            .unwrap();

        // Mixed multi-episode 409 conflict: bob updates ep0 & ep1, then dora conflicts on both.
        let bob_lease = bob
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let bob_commit = bob
            .commit_dataset_edits(
                &task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: Some(bob_lease.lease_id.clone()),
                    episode_edits: vec![
                        EpisodeEditPatch {
                            episode_index: 0,
                            note: Some("bob-ep0".into()),
                            ..Default::default()
                        },
                        EpisodeEditPatch {
                            episode_index: 1,
                            note: Some("bob-ep1".into()),
                            ..Default::default()
                        },
                    ],
                },
            )
            .unwrap();
        bob.release_dataset_lease(&task.dataset_id, &bob_lease.lease_id)
            .unwrap();

        let dora_lease2 = dora
            .acquire_dataset_lease(&task.dataset_id, None, LEASE_TTL_MS)
            .unwrap();
        let conflict_err = dora
            .commit_dataset_edits(
                &task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: Some(dora_lease2.lease_id.clone()),
                    episode_edits: vec![
                        EpisodeEditPatch {
                            episode_index: 0,
                            note: Some("dora-ep0".into()),
                            ..Default::default()
                        },
                        EpisodeEditPatch {
                            episode_index: 1,
                            note: Some("dora-ep1".into()),
                            ..Default::default()
                        },
                    ],
                },
            )
            .unwrap_err();
        let payload = match conflict_err {
            CloudTaskError::EditConflict(p) => *p,
            other => panic!("expected EditConflict, got {other:?}"),
        };
        assert_eq!(payload.server_revision, bob_commit.revision);
        assert_eq!(payload.conflicting_episodes.len(), 2);

        // Arbitrate ep0 -> KeepLocal, ep1 -> AcceptCloud.
        let mut pending = PendingEditConflict::new(task.dataset_id.clone(), payload, Vec::new());
        pending.set_choice(0, ConflictChoice::KeepLocal);
        pending.set_choice(1, ConflictChoice::AcceptCloud);
        let req = pending.build_resolved_commit_request(Some(&dora_lease2.lease_id));
        let resolved = dora.commit_dataset_edits(&task.dataset_id, &req).unwrap();
        assert_eq!(resolved.revision, bob_commit.revision + 1);
        dora.release_dataset_lease(&task.dataset_id, &dora_lease2.lease_id)
            .unwrap();

        let final_eps = dora.list_dataset_episodes(&task.dataset_id).unwrap();
        let ep0 = final_eps
            .episodes
            .iter()
            .find(|e| e.episode_index == 0)
            .unwrap();
        let ep1 = final_eps
            .episodes
            .iter()
            .find(|e| e.episode_index == 1)
            .unwrap();
        assert_eq!(ep0.note, "dora-ep0");
        assert_eq!(ep1.note, "bob-ep1");

        let _ = fs::remove_dir_all(&ep0_dir);
        let _ = fs::remove_dir_all(&ep1_dir);
        srv.stop();
    }

    #[test]
    fn red_green_g35_pack_single_episode_tar_slices_per_episode_parquet() {
        use crate::unified_orchestration::sim_loopback::{
            append_v3_episodes_parquet, upsert_v3_tasks_parquet,
        };
        let dir = std::env::temp_dir().join(format!("dorobot_g35_slice_{}", uuid::Uuid::new_v4()));
        let meta_dir = dir.join("meta");
        fs::create_dir_all(&meta_dir).unwrap();
        fs::create_dir_all(dir.join("data").join("chunk-000")).unwrap();
        upsert_v3_tasks_parquet(&meta_dir, "demo_task").unwrap();
        append_v3_episodes_parquet(&meta_dir, 0, "demo_task", 80, 0, 0, 0, 80).unwrap();
        append_v3_episodes_parquet(&meta_dir, 1, "demo_task", 79, 0, 1, 80, 159).unwrap();
        fs::write(
            meta_dir.join("info.json"),
            r#"{"robot_type":"unitree_g1_23dof_dex1","fps":20.0,"chunks_size":1000,"total_episodes":2,"total_frames":159}"#,
        )
        .unwrap();
        fs::write(dir.join("data").join("chunk-000").join("file-000.parquet"), b"EP0DATA").unwrap();
        fs::write(dir.join("data").join("chunk-000").join("file-001.parquet"), b"EP1DATA").unwrap();

        let tar_paths = |bytes: &[u8]| -> Vec<String> {
            let mut ar = tar::Archive::new(bytes);
            ar.entries()
                .unwrap()
                .map(|e| e.unwrap().path().unwrap().to_string_lossy().replace('\\', "/"))
                .collect()
        };

        let (ep0_tar, _) = pack_single_episode_tar(&dir, 0, "sim", "unitree_g1_23dof_dex1").unwrap();
        let p0 = tar_paths(&ep0_tar);
        assert!(p0.iter().any(|p| p == "data/chunk-000/file-000.parquet"), "ep0 tar missing file-000: {p0:?}");
        assert!(!p0.iter().any(|p| p == "data/chunk-000/file-001.parquet"), "ep0 tar must exclude file-001: {p0:?}");
        assert!(p0.iter().any(|p| p == "meta/info.json"));

        let (ep1_tar, _) = pack_single_episode_tar(&dir, 1, "sim", "unitree_g1_23dof_dex1").unwrap();
        let p1 = tar_paths(&ep1_tar);
        assert!(p1.iter().any(|p| p == "data/chunk-000/file-001.parquet"), "ep1 tar missing file-001: {p1:?}");
        assert!(!p1.iter().any(|p| p == "data/chunk-000/file-000.parquet"), "ep1 tar must exclude file-000: {p1:?}");
        assert!(p1.iter().any(|p| p == "meta/info.json"));

        let _ = fs::remove_dir_all(&dir);
    }

    fn make_shared_bucket_v3_dataset(
        tag: &str,
    ) -> (PathBuf, PathBuf) {
        use crate::unified_orchestration::sim_loopback::{
            encode_rgb8_png, upsert_v3_tasks_parquet, write_parquet_atomic,
        };
        use arrow_array::{
            builder::{BinaryBuilder, Float32Builder, ListBuilder, StringBuilder, StructBuilder},
            Float64Array, Int64Array, RecordBatch,
        };
        use arrow_schema::{DataType, Field, Fields, Schema};
        use std::sync::Arc;

        let dir = std::env::temp_dir().join(format!("dorobot_145_{tag}_{}", uuid::Uuid::new_v4()));
        let meta_dir = dir.join("meta");
        let ep_meta_dir = meta_dir.join("episodes").join("chunk-000");
        let data_dir = dir.join("data").join("chunk-000");
        let vid_dir = dir.join("videos").join("observation.images.head").join("chunk-000");
        let img_ep0 = dir.join("images").join("observation.images.head").join("episode-000000");
        let img_ep3 = dir.join("images").join("observation.images.head").join("episode-000003");
        for d in [&ep_meta_dir, &data_dir, &vid_dir, &img_ep0, &img_ep3] {
            fs::create_dir_all(d).unwrap();
        }
        upsert_v3_tasks_parquet(&meta_dir, "shared_bucket_task").unwrap();
        fs::write(img_ep0.join("frame-000000.png"), encode_rgb8_png(2, 2, &[200u8; 12]).unwrap()).unwrap();
        fs::write(img_ep3.join("frame-000000.png"), encode_rgb8_png(2, 2, &[42u8; 12]).unwrap()).unwrap();
        fs::write(vid_dir.join("file-000.mp4"), b"MP4_BUCKET_0").unwrap();
        fs::write(vid_dir.join("file-007.mp4"), b"MP4_BUCKET_7").unwrap();

        let write_bucket_parquet = |path: &Path, eps: &[(i64, u8)]| {
            let (mut ep_col, mut fr_col, mut idx_col, mut task_col, mut ts_col) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
            let mut sb_state = ListBuilder::new(Float32Builder::new());
            let mut sb_action = ListBuilder::new(Float32Builder::new());
            let sfields = Fields::from(vec![
                Field::new("bytes", DataType::Binary, true),
                Field::new("path", DataType::Utf8, true),
            ]);
            let mut img_b = StructBuilder::new(
                sfields.clone(),
                vec![Box::new(BinaryBuilder::new()), Box::new(StringBuilder::new())],
            );
            for (ep, val) in eps {
                for f in 0..3i64 {
                    ep_col.push(*ep);
                    fr_col.push(f);
                    idx_col.push(ep * 3 + f);
                    task_col.push(0i64);
                    ts_col.push(f as f64 / 20.0);
                    sb_state.values().append_value(*ep as f32 + f as f32 * 0.1);
                    sb_state.append(true);
                    sb_action.values().append_value(*ep as f32);
                    sb_action.append(true);
                    let png = encode_rgb8_png(2, 2, &[*val; 12]).unwrap();
                    img_b.field_builder::<BinaryBuilder>(0).unwrap().append_value(&png);
                    img_b
                        .field_builder::<StringBuilder>(1)
                        .unwrap()
                        .append_value(format!("images/observation.images.head/episode-{ep:06}/frame-{f:06}.png"));
                    img_b.append(true);
                }
            }
            let st_arr = sb_state.finish();
            let ac_arr = sb_action.finish();
            let schema = Arc::new(Schema::new(vec![
                Field::new("episode_index", DataType::Int64, false),
                Field::new("frame_index", DataType::Int64, false),
                Field::new("index", DataType::Int64, false),
                Field::new("task_index", DataType::Int64, false),
                Field::new("timestamp", DataType::Float64, false),
                Field::new("observation.state", arrow_array::Array::data_type(&st_arr).clone(), false),
                Field::new("action", arrow_array::Array::data_type(&ac_arr).clone(), false),
                Field::new("observation.images.head", DataType::Struct(sfields), true),
            ]));
            let batch = RecordBatch::try_new(
                schema.clone(),
                vec![
                    Arc::new(Int64Array::from(ep_col)),
                    Arc::new(Int64Array::from(fr_col)),
                    Arc::new(Int64Array::from(idx_col)),
                    Arc::new(Int64Array::from(task_col)),
                    Arc::new(Float64Array::from(ts_col)),
                    Arc::new(st_arr),
                    Arc::new(ac_arr),
                    Arc::new(img_b.finish()),
                ],
            )
            .unwrap();
            write_parquet_atomic(path, schema, &batch).unwrap();
        };
        write_bucket_parquet(&data_dir.join("file-000.parquet"), &[(0, 10), (1, 20)]);
        write_bucket_parquet(&data_dir.join("file-007.parquet"), &[(2, 30), (3, 40)]);

        let ep_schema = Arc::new(Schema::new(vec![
            Field::new("episode_index", DataType::Int64, false),
            Field::new("length", DataType::Int64, false),
            Field::new("data/chunk_index", DataType::Int64, false),
            Field::new("data/file_index", DataType::Int64, false),
            Field::new("videos/observation.images.head/chunk_index", DataType::Int64, false),
            Field::new("videos/observation.images.head/file_index", DataType::Int64, false),
            Field::new("videos/observation.images.head/from_timestamp", DataType::Float64, false),
        ]));
        let ep_batch = RecordBatch::try_new(
            ep_schema.clone(),
            vec![
                Arc::new(Int64Array::from(vec![0, 1, 2, 3])),
                Arc::new(Int64Array::from(vec![3, 3, 3, 3])),
                Arc::new(Int64Array::from(vec![0, 0, 0, 0])),
                Arc::new(Int64Array::from(vec![0, 0, 7, 7])),
                Arc::new(Int64Array::from(vec![0, 0, 0, 0])),
                Arc::new(Int64Array::from(vec![0, 0, 7, 7])),
                Arc::new(Float64Array::from(vec![0.0, 0.15, 0.0, 0.15])),
            ],
        )
        .unwrap();
        write_parquet_atomic(&ep_meta_dir.join("file-000.parquet"), ep_schema, &ep_batch).unwrap();
        fs::write(
            meta_dir.join("info.json"),
            serde_json::json!({
                "codebase_version": "v3.0",
                "robot_type": "unitree_g1_23dof_dex1",
                "fps": 20.0,
                "chunks_size": 1000,
                "total_episodes": 4,
                "total_frames": 12,
                "features": {
                    "observation.state": {"dtype": "float32", "shape": [1], "names": ["j0"]},
                    "action": {"dtype": "float32", "shape": [1], "names": ["j0"]},
                    "observation.images.head": {"dtype": "video", "shape": [2, 2, 3]}
                }
            })
            .to_string(),
        )
        .unwrap();
        (dir, data_dir)
    }

    #[test]
    fn red_green_issue145_shared_bucket_media_lookup_and_tar_provenance() {
        use crate::curation::media_reader::{CameraMediaSource, UnifiedEpisodeMediaReader};
        let (dir, data_dir) = make_shared_bucket_v3_dataset("bucket_tar");
        fs::write(data_dir.join("episode_000003.parquet"), b"DECOY_V2").unwrap();

        let reader = UnifiedEpisodeMediaReader::open(&dir).unwrap();
        let m1 = reader.load_episode_media(1).unwrap();
        assert_eq!(m1.frames.len(), 3);
        assert!(matches!(
            m1.camera_sources.get("observation.images.head"),
            Some(CameraMediaSource::EmbeddedParquetPng { parquet_path, .. })
                if parquet_path.ends_with("file-000.parquet")
        ));
        let m3 = reader.load_episode_media(3).unwrap();
        assert_eq!(m3.frames.len(), 3);
        assert!((m3.frames[0].state[0] - 3.0).abs() < 1e-4);
        assert!(
            reader.video_meta_range(3, "observation.images.head")
                .is_some_and(|(from_ts, to_ts)| to_ts > from_ts && (to_ts - 0.30).abs() < 1e-6)
        );

        let (ep3_tar, _) = pack_single_episode_tar(&dir, 3, "sim", "unitree_g1_23dof_dex1").unwrap();
        let mut ar = tar::Archive::new(ep3_tar.as_slice());
        let mut entries = Vec::new();
        let mut prov_json = serde_json::Value::Null;
        let mut cropped_pq_bytes = Vec::new();
        for entry in ar.entries().unwrap() {
            let mut e = entry.unwrap();
            let p = e.path().unwrap().to_string_lossy().replace('\\', "/");
            if p == "dorobot_episode_provenance.json" {
                let mut buf = Vec::new();
                std::io::Read::read_to_end(&mut e, &mut buf).unwrap();
                prov_json = serde_json::from_slice(&buf).unwrap();
            } else if p == "data/chunk-000/file-007.parquet" {
                std::io::Read::read_to_end(&mut e, &mut cropped_pq_bytes).unwrap();
            }
            entries.push(p);
        }
        assert!(entries.iter().any(|p| p == "data/chunk-000/file-007.parquet"), "{entries:?}");
        assert!(entries.iter().any(|p| p == "videos/observation.images.head/chunk-000/file-007.mp4"), "{entries:?}");
        assert!(entries.iter().any(|p| p == "images/observation.images.head/episode-000003/frame-000000.png"), "{entries:?}");
        assert!(!entries.iter().any(|p| p.contains("episode_000003.parquet")), "{entries:?}");
        assert!(!entries.iter().any(|p| p.contains("data/chunk-000/file-000.parquet")), "{entries:?}");
        assert!(!entries.iter().any(|p| p.contains("file-000.mp4")), "{entries:?}");
        assert!(!entries.iter().any(|p| p.contains("episode-000000")), "{entries:?}");
        assert_eq!(prov_json["schema_version"], 2);
        assert_eq!(prov_json["meta_scope"], "dataset_snapshot");
        assert_eq!(prov_json["episode_frame_count"], 3);
        assert_eq!(prov_json["data_file"], "data/chunk-000/file-007.parquet");
        assert_eq!(prov_json["shared_data_bucket"], true);
        assert_eq!(prov_json["data_cropped_to_episode"], true);
        assert_eq!(
            prov_json["video_slices"]["observation.images.head"]["path"],
            "videos/observation.images.head/chunk-000/file-007.mp4"
        );
        assert_eq!(
            prov_json["video_slices"]["observation.images.head"]["shared_video_bucket"],
            true
        );
        assert!(
            (prov_json["video_slices"]["observation.images.head"]["from_timestamp_s"]
                .as_f64()
                .unwrap_or(-1.0)
                - 0.15)
                .abs()
                < 1e-6
        );
        assert!(
            (prov_json["video_slices"]["observation.images.head"]["to_timestamp_s"]
                .as_f64()
                .unwrap_or(-1.0)
                - 0.30)
                .abs()
                < 1e-6
        );

        // Verify the archived parquet was actually cropped to episode 3 (zero rows from ep 2).
        let crop_tmp = tempfile::NamedTempFile::new().unwrap();
        fs::write(crop_tmp.path(), &cropped_pq_bytes).unwrap();
        let pq_reader = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(
            File::open(crop_tmp.path()).unwrap(),
        )
        .unwrap()
        .build()
        .unwrap();
        let mut seen_eps = Vec::new();
        for b in pq_reader {
            let batch = b.unwrap();
            let ep_col = batch
                .column_by_name("episode_index")
                .unwrap()
                .as_any()
                .downcast_ref::<arrow_array::Int64Array>()
                .unwrap();
            for i in 0..batch.num_rows() {
                seen_eps.push(ep_col.value(i));
            }
        }
        assert_eq!(seen_eps, vec![3, 3, 3], "shared parquet bucket must crop out ep2 rows: {seen_eps:?}");

        // Verify stray directory entries under images/ (including unsafe Unix names like `bad:dir`
        // where allowed by the filesystem) do not abort upload, and upload_one_with_limits succeeds
        // against LocalCloudDemoServer with validated provenance.
        #[cfg(unix)]
        fs::create_dir_all(dir.join("images").join("bad:dir")).unwrap();
        let stray_dir = dir.join("images").join("stray_unrelated_dir");
        fs::create_dir_all(&stray_dir).unwrap();
        fs::write(stray_dir.join("notes.txt"), b"ignore").unwrap();
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let (dora, _) = CloudTaskClient::login_password(
            srv.base_url(),
            "dora",
            "dora123",
            CloudEndpointPolicy::default(),
        )
        .unwrap();
        let item = UploadQueueItem {
            local_dataset_root: dir.clone(),
            dataset_id: "ds-150-e2e".into(),
            episode_index: 3,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        };
        let receipt = UploadQueueState::upload_one_with_limits(
            &dora,
            &item,
            Some(resolve_episode_tar_limit_bytes(Some(16 * 1024 * 1024))),
            Some(Duration::from_secs(90)),
        )
        .unwrap();
        assert_eq!(receipt.dataset_id, "ds-150-e2e");
        srv.stop();

        // Configurable tar limit clamping bounds.
        assert_eq!(resolve_episode_tar_limit_bytes(Some(100)), MIN_CONFIGURABLE_EPISODE_TAR_BYTES);
        assert_eq!(resolve_episode_tar_limit_bytes(Some(u64::MAX)), MAX_CONFIGURABLE_EPISODE_TAR_BYTES);
        assert_eq!(MAX_EPISODE_TAR_BYTES, dorobot_studio_core::local_cloud_demo_server::MAX_EPISODE_UPLOAD_BYTES as u64);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn red_green_issue145_episode_upload_fail_closed_and_partial_metadata() {
        use crate::unified_orchestration::sim_loopback::{upsert_v3_tasks_parquet, write_parquet_atomic};
        use arrow_array::{Int64Array, RecordBatch};
        use arrow_schema::{DataType, Field, Schema};
        use std::sync::Arc;

        let (dir, data_dir) = make_shared_bucket_v3_dataset("fail_closed");
        assert!(pack_single_episode_tar(&dir, 99, "sim", "unitree_g1_23dof_dex1").is_err());
        assert!(pack_single_episode_tar_with_limit(&dir, 3, "sim", "unitree_g1_23dof_dex1", 1024).is_err());
        assert!(!LeRobotDataset::is_safe_path_component("../escape"));
        assert!(!LeRobotDataset::is_safe_path_component("a/b"));
        assert!(LeRobotDataset::is_safe_path_component("observation.images.head"));
        fs::remove_file(data_dir.join("file-007.parquet")).unwrap();
        assert!(pack_single_episode_tar(&dir, 3, "sim", "unitree_g1_23dof_dex1").is_err());
        let _ = fs::remove_dir_all(&dir);

        // Partial video metadata and partial data/chunk_index rows both fail closed.
        for (tag, schema_fields, cols) in [
            (
                "partial_vid",
                vec![
                    Field::new("episode_index", DataType::Int64, false),
                    Field::new("length", DataType::Int64, false),
                    Field::new("videos/observation.images.head/chunk_index", DataType::Int64, false),
                    Field::new("videos/observation.images.head/file_index", DataType::Int64, false),
                ],
                vec![
                    Arc::new(Int64Array::from(vec![0])) as arrow_array::ArrayRef,
                    Arc::new(Int64Array::from(vec![3])),
                    Arc::new(Int64Array::from(vec![0])),
                    Arc::new(Int64Array::from(vec![0])),
                ],
            ),
            (
                "partial_data",
                vec![
                    Field::new("episode_index", DataType::Int64, false),
                    Field::new("length", DataType::Int64, false),
                    Field::new("data/chunk_index", DataType::Int64, false),
                ],
                vec![
                    Arc::new(Int64Array::from(vec![0])) as arrow_array::ArrayRef,
                    Arc::new(Int64Array::from(vec![3])),
                    Arc::new(Int64Array::from(vec![0])),
                ],
            ),
        ] {
            let p_dir = std::env::temp_dir().join(format!("dorobot_145_{tag}_{}", uuid::Uuid::new_v4()));
            let p_meta = p_dir.join("meta");
            let p_ep = p_meta.join("episodes").join("chunk-000");
            fs::create_dir_all(&p_ep).unwrap();
            upsert_v3_tasks_parquet(&p_meta, tag).unwrap();
            fs::write(
                p_meta.join("info.json"),
                serde_json::json!({
                    "codebase_version": "v3.0",
                    "robot_type": "unitree_g1_23dof_dex1",
                    "fps": 20.0,
                    "chunks_size": 1000,
                    "total_episodes": 1,
                    "total_frames": 3,
                    "features": { "observation.images.head": {"dtype": "video", "shape": [2, 2, 3]} }
                })
                .to_string(),
            )
            .unwrap();
            let schema = Arc::new(Schema::new(schema_fields));
            let batch = RecordBatch::try_new(schema.clone(), cols).unwrap();
            write_parquet_atomic(&p_ep.join("file-000.parquet"), schema, &batch).unwrap();
            assert!(LeRobotDataset::open(&p_dir).is_err(), "{tag} must fail closed");
            let _ = fs::remove_dir_all(&p_dir);
        }
    }

    #[test]
    fn red_green_issue145_streaming_upload_byte_parity_and_temp_cleanup() {
        use std::io::Read;
        let (dir, _) = make_shared_bucket_v3_dataset("stream_upload");
        let (ep3_tar, _) = pack_single_episode_tar(&dir, 3, "sim", "unitree_g1_23dof_dex1").unwrap();
        let run_upload_mock = |status_line: &'static str, body: &'static str| -> Vec<u8> {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
            let got_c = std::sync::Arc::clone(&got);
            let srv = std::thread::spawn(move || {
                for _ in 0..2 {
                    if let Ok((mut s, _)) = listener.accept() {
                        let mut raw = Vec::new();
                        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let mut header_end = None;
                        let mut content_len = 0usize;
                        let mut is_health = false;
                        while let Ok(n) = s.read(&mut buf) {
                            if n == 0 {
                                break;
                            }
                            raw.extend_from_slice(&buf[..n]);
                            if header_end.is_none() {
                                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                    header_end = Some(pos + 4);
                                    let hdr = String::from_utf8_lossy(&raw[..pos]);
                                    is_health = hdr.lines().next().is_some_and(|l| l.starts_with("GET /health "));
                                    content_len = hdr
                                        .lines()
                                        .find_map(|l| {
                                            let (k, v) = l.split_once(':')?;
                                            k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok()).flatten()
                                        })
                                        .unwrap_or(0);
                                }
                            }
                            if let Some(he) = header_end {
                                if raw.len() >= he + content_len {
                                    if !is_health {
                                        *got_c.lock().unwrap() = raw[he..he + content_len].to_vec();
                                    }
                                    break;
                                }
                            }
                        }
                        if is_health {
                            let hbody = r#"{"error_code":"E_CLOUD_NOT_FOUND"}"#;
                            let resp = format!(
                                "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{hbody}",
                                hbody.len()
                            );
                            let _ = s.write_all(resp.as_bytes());
                            continue;
                        }
                        let resp = format!(
                            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = s.write_all(resp.as_bytes());
                        break;
                    }
                }
            });
            let client = CloudTaskClient::new(&format!("http://127.0.0.1:{port}"), "tok").unwrap();
            let item = UploadQueueItem {
                local_dataset_root: dir.clone(),
                dataset_id: "ds-stream".into(),
                episode_index: 3,
                environment_mode: "sim".into(),
                robot_profile: "unitree_g1_23dof_dex1".into(),
                status: UploadItemStatus::PendingManualUpload,
            };
            let res = UploadQueueState::upload_one(&client, &item);
            let _ = srv.join();
            assert_eq!(res.is_ok(), status_line.starts_with("200"), "{res:?}");
            let out = got.lock().unwrap().clone();
            out
        };
        let count_ep_tars = || {
            fs::read_dir(std::env::temp_dir())
                .unwrap()
                .flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.starts_with("dorobot-ep-3-") && n.ends_with(".tar")
                })
                .count()
        };
        let before_tmp = count_ep_tars();
        let uploaded_ok = run_upload_mock(
            "200 OK",
            r#"{"record_id":"r1","dataset_id":"ds-stream","episode_index":3,"sha256":"0000000000000000000000000000000000000000000000000000000000000000","dataset_revision":1}"#,
        );
        assert_eq!(count_ep_tars(), before_tmp, "temp tar leaked after upload success");
        assert!(uploaded_ok.windows(ep3_tar.len()).any(|w| w == ep3_tar.as_slice()));
        let _ = run_upload_mock("500 Internal Server Error", r#"{"error":"boom"}"#);
        assert_eq!(count_ep_tars(), before_tmp, "temp tar leaked after upload failure");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn red_green_g49_uploading_counts_pending_and_uploaded_clears_dirty() {
        let mut q = UploadQueueState::default();
        assert!(q.enqueue(UploadQueueItem {
            local_dataset_root: PathBuf::from("/tmp/ds"),
            dataset_id: "ds-1".into(),
            episode_index: 0,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert!(q.enqueue(UploadQueueItem {
            local_dataset_root: PathBuf::from("/tmp/ds"),
            dataset_id: "ds-1".into(),
            episode_index: 1,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        }));
        assert_eq!(q.pending_count(), 2);
        q.mark_uploading(0);
        assert_eq!(
            q.pending_count(),
            2,
            "in-flight Uploading episode must remain counted as pending"
        );
        q.mark_uploaded(
            0,
            &UploadEpisodeReceipt {
                record_id: "r0".into(),
                dataset_id: "ds-1".into(),
                episode_index: 0,
                sha256: "a".repeat(64),
                dataset_revision: 2,
            },
        );
        assert_eq!(q.pending_count(), 1);
        assert_eq!(
            compute_sync_state(1, 2, &[1], &[], q.pending_count(), false),
            DatasetSyncState::PendingUpload
        );
        q.mark_uploaded(
            1,
            &UploadEpisodeReceipt {
                record_id: "r1".into(),
                dataset_id: "ds-1".into(),
                episode_index: 1,
                sha256: "b".repeat(64),
                dataset_revision: 3,
            },
        );
        assert_eq!(q.pending_count(), 0);
        assert_eq!(
            compute_sync_state(3, 3, &[], &[], q.pending_count(), false),
            DatasetSyncState::Synced
        );
    }

    #[test]
    fn red_green_issue150_legacy_v3_crop_null_length_deterministic_tar_and_health_limit() {
        use crate::unified_orchestration::sim_loopback::{upsert_v3_tasks_parquet, write_parquet_atomic};
        use arrow_array::{Int64Array, RecordBatch};
        use arrow_schema::{DataType, Field, Schema};
        use std::io::Read;
        use std::sync::Arc;

        // 1. Cross-second deterministic tar & idempotency_key on shared v3 bucket.
        let (dir, data_dir) = make_shared_bucket_v3_dataset("det_tar");
        let (tar1, key1) = pack_single_episode_tar(&dir, 3, "sim", "unitree_g1_23dof_dex1").unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        let (tar2, key2) = pack_single_episode_tar(&dir, 3, "sim", "unitree_g1_23dof_dex1").unwrap();
        assert_eq!(key1, key2, "cross-second retry must produce identical idempotency_key");
        assert_eq!(tar1, tar2, "cross-second retry must produce byte-identical tar");

        // 2. Legacy v3 without data/chunk_index or data/file_index still inspects and crops.
        let leg_dir = std::env::temp_dir().join(format!("dorobot_150_leg_{}", uuid::Uuid::new_v4()));
        let leg_meta = leg_dir.join("meta");
        let leg_ep = leg_meta.join("episodes").join("chunk-000");
        let leg_data = leg_dir.join("data").join("chunk-000");
        fs::create_dir_all(&leg_ep).unwrap();
        fs::create_dir_all(&leg_data).unwrap();
        upsert_v3_tasks_parquet(&leg_meta, "legacy").unwrap();
        fs::write(
            leg_meta.join("info.json"),
            serde_json::json!({
                "codebase_version": "v3.0",
                "robot_type": "unitree_g1_23dof_dex1",
                "fps": 20.0,
                "chunks_size": 1000,
                "total_episodes": 2,
                "total_frames": 4,
                "features": {}
            })
            .to_string(),
        )
        .unwrap();
        let ep_schema = Arc::new(Schema::new(vec![
            Field::new("episode_index", DataType::Int64, false),
            Field::new("length", DataType::Int64, false),
        ]));
        let ep_batch = RecordBatch::try_new(
            ep_schema.clone(),
            vec![
                Arc::new(Int64Array::from(vec![0, 1])),
                Arc::new(Int64Array::from(vec![2, 2])),
            ],
        )
        .unwrap();
        write_parquet_atomic(&leg_ep.join("file-000.parquet"), ep_schema, &ep_batch).unwrap();
        let d_schema = Arc::new(Schema::new(vec![
            Field::new("episode_index", DataType::Int64, true),
        ]));
        let d_batch = RecordBatch::try_new(
            d_schema.clone(),
            vec![Arc::new(Int64Array::from(vec![Some(0), Some(0), Some(1), Some(1)]))],
        )
        .unwrap();
        write_parquet_atomic(&leg_data.join("file-000.parquet"), d_schema.clone(), &d_batch).unwrap();
        let (leg_tar, _) = pack_single_episode_tar(&leg_dir, 1, "sim", "unitree_g1_23dof_dex1").unwrap();
        let mut ar = tar::Archive::new(leg_tar.as_slice());
        let mut cropped_bytes = Vec::new();
        let mut leg_prov = serde_json::Value::Null;
        for entry in ar.entries().unwrap() {
            let mut e = entry.unwrap();
            let p = e.path().unwrap().to_string_lossy().replace('\\', "/");
            if p == "data/chunk-000/file-000.parquet" {
                e.read_to_end(&mut cropped_bytes).unwrap();
            } else if p == "dorobot_episode_provenance.json" {
                let mut b = Vec::new();
                e.read_to_end(&mut b).unwrap();
                leg_prov = serde_json::from_slice(&b).unwrap();
            }
        }
        assert_eq!(leg_prov["shared_data_bucket"], true);
        assert_eq!(leg_prov["data_cropped_to_episode"], true);
        let tmp_pq = tempfile::NamedTempFile::new().unwrap();
        fs::write(tmp_pq.path(), &cropped_bytes).unwrap();
        let rdr = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(
            File::open(tmp_pq.path()).unwrap(),
        )
        .unwrap()
        .build()
        .unwrap();
        let mut eps = Vec::new();
        for b in rdr {
            let batch = b.unwrap();
            let col = batch.column(0).as_any().downcast_ref::<Int64Array>().unwrap();
            for i in 0..batch.num_rows() {
                eps.push(col.value(i));
            }
        }
        assert_eq!(eps, vec![1, 1], "legacy v3 shared parquet must crop to target episode");

        // 3. Declared length mismatch fails closed.
        let mismatch_batch = RecordBatch::try_new(
            d_schema.clone(),
            vec![Arc::new(Int64Array::from(vec![Some(0), Some(0), Some(1)]))],
        )
        .unwrap();
        write_parquet_atomic(&leg_data.join("file-000.parquet"), d_schema.clone(), &mismatch_batch).unwrap();
        let err_len = pack_single_episode_tar(&leg_dir, 1, "sim", "unitree_g1_23dof_dex1").unwrap_err();
        assert!(err_len.contains("row count mismatch"), "unexpected err: {err_len}");

        // 4. NULL episode_index fails closed.
        let null_batch = RecordBatch::try_new(
            d_schema.clone(),
            vec![Arc::new(Int64Array::from(vec![Some(0), None, Some(1), Some(1)]))],
        )
        .unwrap();
        write_parquet_atomic(&leg_data.join("file-000.parquet"), d_schema, &null_batch).unwrap();
        let err_null = pack_single_episode_tar(&leg_dir, 1, "sim", "unitree_g1_23dof_dex1").unwrap_err();
        assert!(err_null.contains("null episode_index"), "unexpected err: {err_null}");
        let _ = fs::remove_dir_all(&leg_dir);

        // 5. upload_one honors lower /health max_episode_upload_bytes (clamped >= 1 MiB).
        let big_vid = dir.join("videos").join("observation.images.head").join("chunk-000").join("file-007.mp4");
        fs::write(&big_vid, vec![0xABu8; 1200 * 1024]).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let upload_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let upload_hits_c = std::sync::Arc::clone(&upload_hits);
        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                if !head.starts_with("GET /health ") {
                    upload_hits_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                let body = r#"{"ok":true,"local_test_server":true,"version":"0.1.0","capabilities":[],"max_episode_upload_bytes":1048576}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        let client = CloudTaskClient::new(&format!("http://127.0.0.1:{port}"), "tok").unwrap();
        let item = UploadQueueItem {
            local_dataset_root: dir.clone(),
            dataset_id: "ds-cap".into(),
            episode_index: 3,
            environment_mode: "sim".into(),
            robot_profile: "unitree_g1_23dof_dex1".into(),
            status: UploadItemStatus::PendingManualUpload,
        };
        let cap_err = UploadQueueState::upload_one(&client, &item).unwrap_err();
        let _ = srv.join();
        assert_eq!(cap_err.contract().status_code, 422);
        assert_eq!(upload_hits.load(std::sync::atomic::Ordering::SeqCst), 0);
        let _ = data_dir;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn red_green_pr153_crop_preserves_arrow_and_parquet_metadata_and_snappy_compression() {
        use arrow_array::{Int64Array, RecordBatch};
        use arrow_schema::{DataType, Field, Schema};
        use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
        use parquet::arrow::ArrowWriter;
        use parquet::basic::Compression;
        use parquet::file::metadata::KeyValue;
        use std::collections::HashMap;
        use std::sync::Arc;

        let tmp = tempfile::tempdir().unwrap();
        let src_path = tmp.path().join("shared.parquet");
        let mut arrow_meta = HashMap::new();
        arrow_meta.insert("huggingface".into(), r#"{"info":{"features":{}}}"#.into());
        let schema = Arc::new(
            Schema::new(vec![Field::new("episode_index", DataType::Int64, false)])
                .with_metadata(arrow_meta),
        );
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![Arc::new(Int64Array::from(vec![0, 0, 1, 1, 1]))],
        )
        .unwrap();
        let out = File::create(&src_path).unwrap();
        let mut writer = ArrowWriter::try_new(out, schema, None).unwrap();
        writer.append_key_value_metadata(KeyValue::new(
            "huggingface_dataset_card".into(),
            Some("card-v3".into()),
        ));
        writer.write(&batch).unwrap();
        writer.close().unwrap();

        let src_file = File::open(&src_path).unwrap();
        let (cropped, shared) = inspect_and_crop_parquet_handle(&src_file, &src_path, 1, 3).unwrap();
        assert!(shared);
        let (guard, _) = cropped.expect("shared bucket must emit cropped parquet");

        let rdr_builder =
            ParquetRecordBatchReaderBuilder::try_new(File::open(&guard.0).unwrap()).unwrap();
        assert_eq!(
            rdr_builder.schema().metadata().get("huggingface").map(String::as_str),
            Some(r#"{"info":{"features":{}}}"#),
            "Arrow schema huggingface metadata must be preserved"
        );
        let pmeta = rdr_builder.metadata();
        let kvs = pmeta
            .file_metadata()
            .key_value_metadata()
            .expect("parquet file KV metadata must be preserved");
        assert!(
            kvs.iter().any(|kv| kv.key == "huggingface_dataset_card" && kv.value.as_deref() == Some("card-v3")),
            "parquet KV metadata must contain huggingface_dataset_card: {kvs:?}"
        );
        assert!(!pmeta.row_groups().is_empty());
        for rg in pmeta.row_groups() {
            for col in rg.columns() {
                assert_eq!(
                    col.compression(),
                    Compression::SNAPPY,
                    "UNCOMPRESSED source should upgrade to SNAPPY"
                );
            }
        }
    }
}
