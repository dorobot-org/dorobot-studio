//! Unified multi-modal episode media reader (embedded Parquet PNG, external PNG, spliced MP4)
//! + 3D URDF joint mapping & pure-Rust real-timestamp joint curve strip renderer.

use super::overlay::EpisodeCuration;
use crate::unified_orchestration::profile_control_spec;
use arrow_array::{Array, BinaryArray, Int64Array, StructArray};
use dorobot_studio_core::api::nexus::NexusPreview;
use dorobot_studio_core::api::robotics::robot_assets::robot::{JointType, Robot};
use dorobot_studio_core::data::{EpisodeFrame, LeRobotDataset};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::file::reader::{FileReader, SerializedFileReader};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
pub(crate) const MAX_PREVIEW_FRAME_PNG_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FrameExtractError {
    InvalidInput(String),
    Cancelled,
    SpawnFailed(String),
    Timeout(Duration),
    NonZeroExit(Option<i32>),
    OutputTooLarge(usize),
    InvalidPng,
}

impl std::fmt::Display for FrameExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::Cancelled => write!(f, "cancelled"),
            Self::SpawnFailed(msg) => write!(f, "spawn failed: {msg}"),
            Self::Timeout(d) => write!(f, "timed out after {:.1}s", d.as_secs_f64()),
            Self::NonZeroExit(code) => write!(f, "decoder exited with status {code:?}"),
            Self::OutputTooLarge(limit) => write!(f, "decoded frame exceeded {limit} bytes"),
            Self::InvalidPng => write!(f, "decoder output was not a valid PNG"),
        }
    }
}

#[derive(Clone, Debug)]
pub enum CameraMediaSource {
    EmbeddedParquetPng {
        parquet_path: PathBuf,
        column: String,
    },
    ExternalPngDir {
        dir: PathBuf,
    },
    VideoFile {
        path: PathBuf,
        from_timestamp_s: f64,
        to_timestamp_s: f64,
    },
}

#[derive(Clone, Debug)]
struct VideoMetaEntry {
    path: PathBuf,
    from_ts: f64,
    to_ts: f64,
}

#[derive(Clone, Debug)]
pub struct EpisodeMedia {
    pub episode_index: u64,
    pub profile_id: String,
    pub fps: f64,
    pub joint_names: Vec<String>,
    pub frames: Vec<EpisodeFrame>,
    pub camera_sources: BTreeMap<String, CameraMediaSource>,
    embedded_pngs: BTreeMap<String, Vec<Option<Vec<u8>>>>,
}

impl EpisodeMedia {
    #[cfg(test)]
    pub(crate) fn new_for_test(
        episode_index: u64,
        profile_id: String,
        fps: f64,
        joint_names: Vec<String>,
        frames: Vec<EpisodeFrame>,
        camera_sources: BTreeMap<String, CameraMediaSource>,
    ) -> Self {
        Self {
            episode_index,
            profile_id,
            fps,
            joint_names,
            frames,
            camera_sources,
            embedded_pngs: BTreeMap::new(),
        }
    }

    pub fn has_valid_frame_png(&self, cam_key: &str, local_frame: usize) -> bool {
        match self.camera_sources.get(cam_key) {
            Some(CameraMediaSource::EmbeddedParquetPng { .. }) => self
                .embedded_pngs
                .get(cam_key)
                .and_then(|v| v.get(local_frame))
                .and_then(|o| o.as_deref())
                .is_some_and(|b| b.starts_with(PNG_MAGIC)),
            Some(CameraMediaSource::ExternalPngDir { dir }) => {
                let Some(f) = self.frames.get(local_frame) else {
                    return false;
                };
                let p_h = dir.join(format!("frame-{:06}.png", f.frame_index));
                let p_u = dir.join(format!("frame_{:06}.png", f.frame_index));
                let path = if p_h.is_file() { p_h } else { p_u };
                let mut file = match File::open(path) {
                    Ok(f) => f,
                    Err(_) => return false,
                };
                if !file.metadata().ok().is_some_and(|m| m.is_file()) {
                    return false;
                }
                let mut magic = [0u8; 8];
                file.read_exact(&mut magic).is_ok() && &magic == PNG_MAGIC
            }
            Some(CameraMediaSource::VideoFile { path, .. }) => path.is_file(),
            None => false,
        }
    }

    pub fn video_seek_spec(&self, cam_key: &str, local_frame: usize) -> Option<(PathBuf, f64)> {
        let CameraMediaSource::VideoFile {
            path,
            from_timestamp_s,
            to_timestamp_s,
        } = self.camera_sources.get(cam_key)?
        else {
            return None;
        };
        let f = self.frames.get(local_frame)?;
        let t0 = self.frames.first().map(|fr| fr.timestamp).unwrap_or(0.0);
        let rel_s = (f.timestamp - t0).max(0.0);
        let seek_s = (from_timestamp_s + rel_s).min(*to_timestamp_s);
        Some((path.clone(), seek_s))
    }

    pub fn embedded_frame_png_bytes(&self, cam_key: &str, local_frame: usize) -> Option<Vec<u8>> {
        match self.camera_sources.get(cam_key)? {
            CameraMediaSource::EmbeddedParquetPng { .. } => self
                .embedded_pngs
                .get(cam_key)?
                .get(local_frame)?
                .clone(),
            _ => None,
        }
    }

    pub fn external_png_candidates(&self, cam_key: &str, local_frame: usize) -> Option<(PathBuf, PathBuf)> {
        let CameraMediaSource::ExternalPngDir { dir } = self.camera_sources.get(cam_key)? else {
            return None;
        };
        let f = self.frames.get(local_frame)?;
        Some((
            dir.join(format!("frame-{:06}.png", f.frame_index)),
            dir.join(format!("frame_{:06}.png", f.frame_index)),
        ))
    }

    pub fn non_video_frame_png_bytes(&self, cam_key: &str, local_frame: usize) -> Option<Vec<u8>> {
        match self.camera_sources.get(cam_key)? {
            CameraMediaSource::EmbeddedParquetPng { .. } => {
                self.embedded_frame_png_bytes(cam_key, local_frame)
            }
            CameraMediaSource::ExternalPngDir { .. } => {
                let (p_h, p_u) = self.external_png_candidates(cam_key, local_frame)?;
                read_external_png_bounded(
                    &p_h,
                    &p_u,
                    MAX_PREVIEW_FRAME_PNG_BYTES,
                    &AtomicBool::new(false),
                )
            }
            CameraMediaSource::VideoFile { .. } => None,
        }
    }

    pub(crate) fn frame_png_bytes_for_materialize(
        &self,
        cam_key: &str,
        local_frame: usize,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, String> {
        let ep = self.episode_index;
        match self.camera_sources.get(cam_key) {
            Some(CameraMediaSource::VideoFile { .. }) => {
                let Some((path, seek_s)) = self.video_seek_spec(cam_key, local_frame) else {
                    return Err(format!(
                        "Video frame extraction failed (episode={ep}, camera={cam_key}, frame={local_frame}): seek spec out of bounds"
                    ));
                };
                extract_mp4_frame_png_detailed(
                    &path,
                    seek_s,
                    timeout,
                    &AtomicBool::new(false),
                    None,
                )
                .map(Some)
                .map_err(|e| {
                    format!(
                        "Video frame extraction failed (episode={ep}, camera={cam_key}, frame={local_frame}): {e}"
                    )
                })
            }
            Some(CameraMediaSource::ExternalPngDir { .. }) => {
                let Some((p_h, p_u)) = self.external_png_candidates(cam_key, local_frame) else {
                    return Err(format!(
                        "External PNG frame read failed (episode={ep}, camera={cam_key}, frame={local_frame}): frame index out of bounds"
                    ));
                };
                let path = if p_h.is_file() {
                    p_h
                } else if p_u.is_file() {
                    p_u
                } else {
                    return Err(format!(
                        "External PNG frame read failed (episode={ep}, camera={cam_key}, frame={local_frame}): missing file ({})",
                        p_h.display()
                    ));
                };
                let meta = fs::metadata(&path).map_err(|e| {
                    format!(
                        "External PNG frame read failed (episode={ep}, camera={cam_key}, frame={local_frame}): {e}"
                    )
                })?;
                if !meta.is_file() {
                    return Err(format!(
                        "External PNG frame read failed (episode={ep}, camera={cam_key}, frame={local_frame}): not a regular file"
                    ));
                }
                let bytes = fs::read(&path).map_err(|e| {
                    format!(
                        "External PNG frame read failed (episode={ep}, camera={cam_key}, frame={local_frame}): {e}"
                    )
                })?;
                if !bytes.starts_with(PNG_MAGIC) {
                    return Err(format!(
                        "External PNG frame read failed (episode={ep}, camera={cam_key}, frame={local_frame}): invalid PNG header"
                    ));
                }
                Ok(Some(bytes))
            }
            Some(CameraMediaSource::EmbeddedParquetPng { .. }) => {
                let Some(bytes) = self.embedded_frame_png_bytes(cam_key, local_frame) else {
                    return Err(format!(
                        "Embedded PNG frame read failed (episode={ep}, camera={cam_key}, frame={local_frame}): missing frame bytes"
                    ));
                };
                if !bytes.starts_with(PNG_MAGIC) {
                    return Err(format!(
                        "Embedded PNG frame read failed (episode={ep}, camera={cam_key}, frame={local_frame}): invalid PNG header"
                    ));
                }
                Ok(Some(bytes))
            }
            None => Ok(None),
        }
    }

    pub fn frame_png_bytes(&self, cam_key: &str, local_frame: usize) -> Option<Vec<u8>> {
        if let Some((path, seek_s)) = self.video_seek_spec(cam_key, local_frame) {
            return extract_mp4_frame_png(&path, seek_s);
        }
        self.non_video_frame_png_bytes(cam_key, local_frame)
    }
}

pub(crate) fn read_external_png_bounded(
    primary: &Path,
    fallback: &Path,
    max_bytes: usize,
    cancel: &AtomicBool,
) -> Option<Vec<u8>> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let path = if primary.is_file() {
        primary
    } else if fallback.is_file() {
        fallback
    } else {
        return None;
    };
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    file.take(limit).read_to_end(&mut bytes).ok()?;
    if cancel.load(Ordering::Acquire) || bytes.len() > max_bytes || !bytes.starts_with(PNG_MAGIC) {
        return None;
    }
    Some(bytes)
}

fn build_ffmpeg_extract_args(path: &Path, seek_s: f64) -> Vec<std::ffi::OsString> {
    vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ss".into(),
        format!("{seek_s:.4}").into(),
        "-i".into(),
        path.as_os_str().to_os_string(),
        "-frames:v".into(),
        "1".into(),
        "-f".into(),
        "image2pipe".into(),
        "-vcodec".into(),
        "png".into(),
        "-".into(),
    ]
}

fn run_png_extract_child(
    child: &mut std::process::Child,
    timeout: Duration,
    cancel: &AtomicBool,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, FrameExtractError> {
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(FrameExtractError::SpawnFailed("missing stdout pipe".into()));
    };
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(cap) = max_bytes {
            let _ = stdout.take((cap as u64).saturating_add(1)).read_to_end(&mut buf);
        } else {
            let mut out = stdout;
            let _ = out.read_to_end(&mut buf);
        }
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if cancel.load(Ordering::Acquire) {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(FrameExtractError::Cancelled);
                }
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(FrameExtractError::Timeout(timeout));
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(FrameExtractError::SpawnFailed(e.to_string()));
            }
        }
    };
    let bytes = reader
        .join()
        .map_err(|_| FrameExtractError::SpawnFailed("stdout reader thread panicked".into()))?;
    let status = status?;
    if let Some(cap) = max_bytes {
        if bytes.len() > cap {
            return Err(FrameExtractError::OutputTooLarge(cap));
        }
    }
    if !status.success() {
        return Err(FrameExtractError::NonZeroExit(status.code()));
    }
    if !bytes.starts_with(PNG_MAGIC) {
        return Err(FrameExtractError::InvalidPng);
    }
    Ok(bytes)
}

fn run_png_extract_command(
    cmd: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, FrameExtractError> {
    if cancel.load(Ordering::Acquire) {
        return Err(FrameExtractError::Cancelled);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| FrameExtractError::SpawnFailed(e.to_string()))?;
    run_png_extract_child(&mut child, timeout, cancel, max_bytes)
}

pub(crate) fn extract_mp4_frame_png_detailed(
    path: &Path,
    seek_s: f64,
    timeout: Duration,
    cancel: &AtomicBool,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, FrameExtractError> {
    if cancel.load(Ordering::Acquire) {
        return Err(FrameExtractError::Cancelled);
    }
    if !path.is_file() {
        return Err(FrameExtractError::InvalidInput(format!(
            "video file not found: {}",
            path.display()
        )));
    }
    if !seek_s.is_finite() || seek_s < 0.0 {
        return Err(FrameExtractError::InvalidInput(format!(
            "invalid seek timestamp: {seek_s}"
        )));
    }
    let mut cmd = Command::new("ffmpeg");
    cmd.args(build_ffmpeg_extract_args(path, seek_s));
    run_png_extract_command(&mut cmd, timeout, cancel, max_bytes)
}

pub fn extract_mp4_frame_png_cancellable(
    path: &Path,
    seek_s: f64,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<Vec<u8>> {
    extract_mp4_frame_png_detailed(
        path,
        seek_s,
        timeout,
        cancel,
        Some(MAX_PREVIEW_FRAME_PNG_BYTES),
    )
    .ok()
}

pub fn extract_mp4_frame_png(path: &Path, seek_s: f64) -> Option<Vec<u8>> {
    extract_mp4_frame_png_cancellable(path, seek_s, Duration::from_secs(4), &AtomicBool::new(false))
}

pub struct UnifiedEpisodeMediaReader {
    root: PathBuf,
    dataset: LeRobotDataset,
    video_meta: BTreeMap<(u64, String), VideoMetaEntry>,
}

impl UnifiedEpisodeMediaReader {
    pub fn open(raw_root: &Path) -> Result<Self, String> {
        let dataset = LeRobotDataset::open(raw_root)
            .map_err(|e| format!("Cannot open dataset {}: {e}", raw_root.display()))?;
        let video_meta = parse_episode_video_metadata(raw_root, &dataset);
        Ok(Self {
            root: raw_root.to_path_buf(),
            dataset,
            video_meta,
        })
    }

    pub fn dataset(&self) -> &LeRobotDataset {
        &self.dataset
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve_joint_names(&self) -> Vec<String> {
        if let Some(names) = self
            .dataset
            .info
            .features
            .get("observation.state")
            .and_then(|f| f.names.clone())
        {
            if !names.is_empty() {
                return names;
            }
        }
        if let Ok(spec) = profile_control_spec(&self.dataset.info.robot_type) {
            return spec.joint_names.iter().map(|s| s.to_string()).collect();
        }
        Vec::new()
    }

    #[cfg(test)]
    pub(crate) fn video_meta_range(&self, ep: u64, cam: &str) -> Option<(f64, f64)> {
        self.video_meta
            .get(&(ep, cam.to_string()))
            .map(|vm| (vm.from_ts, vm.to_ts))
    }

    fn find_episode_parquet(&self, episode_index: u64) -> Option<PathBuf> {
        self.dataset.episode_parquet_path(episode_index).ok()
    }

    pub fn load_episode_media(&self, episode_index: u64) -> Result<EpisodeMedia, String> {
        let ep = self
            .dataset
            .load_episode(episode_index)
            .map_err(|e| format!("load_episode({episode_index}): {e}"))?;
        let mut cam_keys: Vec<String> = self
            .dataset
            .info
            .features
            .iter()
            .filter(|(k, v)| {
                k.starts_with("observation.images.")
                    || matches!(v.dtype.as_str(), "image" | "video")
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in ep.video_paths.keys() {
            if !cam_keys.contains(k) {
                cam_keys.push(k.clone());
            }
        }
        cam_keys.sort();
        cam_keys.dedup();

        let mut camera_sources: BTreeMap<String, CameraMediaSource> = BTreeMap::new();
        let mut embedded_pngs: BTreeMap<String, Vec<Option<Vec<u8>>>> = BTreeMap::new();

        if let Some(pq_path) = self.find_episode_parquet(episode_index) {
            if let Ok(file) = File::open(&pq_path) {
                if let Ok(builder) = ParquetRecordBatchReaderBuilder::try_new(file) {
                    if let Ok(reader) = builder.build() {
                        for batch in reader.flatten() {
                            let ep_col = batch
                                .column_by_name("episode_index")
                                .and_then(|c| c.as_any().downcast_ref::<Int64Array>());
                            for cam_key in &cam_keys {
                                let Some(st_col) = batch
                                    .column_by_name(cam_key)
                                    .and_then(|c| c.as_any().downcast_ref::<StructArray>())
                                else {
                                    continue;
                                };
                                camera_sources.entry(cam_key.clone()).or_insert_with(|| {
                                    CameraMediaSource::EmbeddedParquetPng {
                                        parquet_path: pq_path.clone(),
                                        column: cam_key.clone(),
                                    }
                                });
                                let bytes_col = st_col
                                    .column_by_name("bytes")
                                    .and_then(|c| c.as_any().downcast_ref::<BinaryArray>());
                                let slot = embedded_pngs.entry(cam_key.clone()).or_default();
                                for row_i in 0..batch.num_rows() {
                                    if let Some(ec) = ep_col {
                                        if ec.value(row_i) as u64 != episode_index {
                                            continue;
                                        }
                                    }
                                    let png_opt = if !st_col.is_null(row_i) {
                                        bytes_col.and_then(|bc| {
                                            if bc.is_null(row_i) {
                                                None
                                            } else {
                                                let raw = bc.value(row_i);
                                                raw.starts_with(PNG_MAGIC).then(|| raw.to_vec())
                                            }
                                        })
                                    } else {
                                        None
                                    };
                                    slot.push(png_opt);
                                }
                            }
                        }
                    }
                }
            }
        }

        for cam_key in &cam_keys {
            if camera_sources.contains_key(cam_key)
                || !LeRobotDataset::is_safe_path_component(cam_key)
            {
                continue;
            }
            let d_h = self
                .root
                .join("images")
                .join(cam_key)
                .join(format!("episode-{episode_index:06}"));
            let d_u = self
                .root
                .join("images")
                .join(cam_key)
                .join(format!("episode_{episode_index:06}"));
            if d_h.is_dir() {
                camera_sources.insert(
                    cam_key.clone(),
                    CameraMediaSource::ExternalPngDir { dir: d_h },
                );
            } else if d_u.is_dir() {
                camera_sources.insert(
                    cam_key.clone(),
                    CameraMediaSource::ExternalPngDir { dir: d_u },
                );
            } else if let Some(vm) = self.video_meta.get(&(episode_index, cam_key.clone())) {
                camera_sources.insert(
                    cam_key.clone(),
                    CameraMediaSource::VideoFile {
                        path: vm.path.clone(),
                        from_timestamp_s: vm.from_ts,
                        to_timestamp_s: vm.to_ts,
                    },
                );
            } else if let Some(vp) = ep.video_paths.get(cam_key) {
                let dur = if self.dataset.info.fps > 0.0 {
                    ep.frames.len() as f64 / self.dataset.info.fps
                } else {
                    0.0
                };
                camera_sources.insert(
                    cam_key.clone(),
                    CameraMediaSource::VideoFile {
                        path: vp.clone(),
                        from_timestamp_s: 0.0,
                        to_timestamp_s: dur,
                    },
                );
            }
        }

        Ok(EpisodeMedia {
            episode_index,
            profile_id: self.dataset.info.robot_type.clone(),
            fps: self.dataset.info.fps,
            joint_names: self.resolve_joint_names(),
            frames: ep.frames,
            camera_sources,
            embedded_pngs,
        })
    }
}

fn parse_episode_video_metadata(
    root: &Path,
    ds: &LeRobotDataset,
) -> BTreeMap<(u64, String), VideoMetaEntry> {
    let mut out = BTreeMap::new();
    let ep_meta_dir = root.join("meta").join("episodes");
    let mut pq_files = Vec::new();
    if ep_meta_dir.is_dir() {
        collect_parquets(&ep_meta_dir, &mut pq_files);
    } else if root.join("meta/episodes.parquet").is_file() {
        pq_files.push(root.join("meta/episodes.parquet"));
    }
    let cam_keys: Vec<String> = ds
        .info
        .features
        .iter()
        .filter(|(k, f)| {
            k.starts_with("observation.images.")
                || f.dtype == "video"
                || f.dtype.contains("video")
        })
        .map(|(k, _)| k.clone())
        .collect();
    for pq in pq_files {
        let Ok(file) = File::open(&pq) else {
            continue;
        };
        let Ok(reader) = SerializedFileReader::new(file) else {
            continue;
        };
        let Ok(iter) = reader.get_row_iter(None) else {
            continue;
        };
        for row_res in iter {
            let Ok(row) = row_res else {
                continue;
            };
            let Some(ep_idx) = row_u64(&row, "episode_index") else {
                continue;
            };
            let ep_len = row_u64(&row, "length").unwrap_or(0) as f64;
            for cam in &cam_keys {
                if !LeRobotDataset::is_safe_path_component(cam) {
                    continue;
                }
                let c_key = format!("videos/{cam}/chunk_index");
                let f_key = format!("videos/{cam}/file_index");
                let from_key = format!("videos/{cam}/from_timestamp");
                let to_key = format!("videos/{cam}/to_timestamp");
                if let (Some(c_idx), Some(f_idx)) = (row_u64(&row, &c_key), row_u64(&row, &f_key)) {
                    let mp4 = root.join(format!("videos/{cam}/chunk-{c_idx:03}/file-{f_idx:03}.mp4"));
                    if mp4.is_file() {
                        let from_ts = row_f64(&row, &from_key)
                            .filter(|v| v.is_finite() && *v >= 0.0)
                            .unwrap_or(0.0);
                        let derived_to = from_ts + ep_len / ds.info.fps.max(1.0);
                        let to_ts = row_f64(&row, &to_key)
                            .filter(|v| v.is_finite() && *v >= from_ts)
                            .unwrap_or(derived_to);
                        out.insert(
                            (ep_idx, cam.clone()),
                            VideoMetaEntry {
                                path: mp4,
                                from_ts,
                                to_ts,
                            },
                        );
                    }
                }
            }
        }
    }
    out
}

fn collect_parquets(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_parquets(&p, out);
        } else if p.extension().is_some_and(|x| x == "parquet") {
            out.push(p);
        }
    }
    out.sort();
}

fn row_field<'a>(row: &'a parquet::record::Row, key: &str) -> Option<&'a parquet::record::Field> {
    row.get_column_iter()
        .find(|(k, _)| k.as_str() == key)
        .map(|(_, v)| v)
}

fn row_u64(row: &parquet::record::Row, key: &str) -> Option<u64> {
    use parquet::record::Field;
    match row_field(row, key)? {
        Field::Long(v) => (*v).try_into().ok(),
        Field::Int(v) => (*v).try_into().ok(),
        Field::ULong(v) => Some(*v),
        Field::UInt(v) => Some(*v as u64),
        _ => None,
    }
}

fn row_f64(row: &parquet::record::Row, key: &str) -> Option<f64> {
    use parquet::record::Field;
    match row_field(row, key)? {
        Field::Double(v) => Some(*v),
        Field::Float(v) => Some(*v as f64),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 3D URDF joint mapping + real-timestamp joint curve strip renderer (G38)
// ---------------------------------------------------------------------------

struct Canvas<'a> {
    w: usize,
    h: usize,
    rgb: &'a mut [u8],
}

impl<'a> Canvas<'a> {
    fn set_px(&mut self, x: i32, y: i32, color: [u8; 3]) {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            let i = ((y as usize) * self.w + (x as usize)) * 3;
            self.rgb[i] = color[0];
            self.rgb[i + 1] = color[1];
            self.rgb[i + 2] = color[2];
        }
    }

    fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 3]) {
        let sx = x0.max(0).min(self.w as i32);
        let ex = x1.max(0).min(self.w as i32);
        let sy = y0.max(0).min(self.h as i32);
        let ey = y1.max(0).min(self.h as i32);
        for y in sy..ey {
            for x in sx..ex {
                let i = ((y as usize) * self.w + (x as usize)) * 3;
                self.rgb[i] = color[0];
                self.rgb[i + 1] = color[1];
                self.rgb[i + 2] = color[2];
            }
        }
    }

    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3], thick: i32) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let steps = dx.abs().max(dy.abs()).ceil() as i32;
        let steps = steps.max(1);
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let px = (x0 + dx * t).round() as i32;
            let py = (y0 + dy * t).round() as i32;
            for oy in -thick..=thick {
                for ox in -thick..=thick {
                    if ox * ox + oy * oy <= thick * thick + 1 {
                        self.set_px(px + ox, py + oy, color);
                    }
                }
            }
        }
    }

    fn draw_dashed_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3]) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let steps = dx.abs().max(dy.abs()).ceil() as i32;
        let steps = steps.max(1);
        for s in 0..=steps {
            if (s / 4) % 2 == 0 {
                let t = s as f32 / steps as f32;
                self.set_px((x0 + dx * t).round() as i32, (y0 + dy * t).round() as i32, color);
            }
        }
    }

    fn draw_disc(&mut self, cx: f32, cy: f32, r: i32, color: [u8; 3]) {
        let ix = cx.round() as i32;
        let iy = cy.round() as i32;
        for oy in -r..=r {
            for ox in -r..=r {
                if ox * ox + oy * oy <= r * r {
                    self.set_px(ix + ox, iy + oy, color);
                }
            }
        }
    }
}

pub(crate) fn find_gripper_index(names: &[String], side: &str) -> Option<usize> {
    let side_l = side.to_ascii_lowercase();
    names.iter().position(|n| {
        let lower = n.to_ascii_lowercase();
        lower.contains(&side_l)
            && (lower.contains("gripper") || lower.contains("finger") || lower.contains("hand"))
    })
}

pub(crate) fn select_tracked_joint_dims(names: &[String], max_dim: usize) -> Vec<usize> {
    if max_dim == 0 {
        return Vec::new();
    }
    if names.is_empty() {
        return (0..max_dim.min(4)).collect();
    }
    let mut picked = Vec::with_capacity(4);
    let preferred_tokens = ["shoulder", "elbow", "wrist", "gripper"];
    for token in preferred_tokens {
        if picked.len() >= 4 {
            break;
        }
        if let Some(idx) = names
            .iter()
            .take(max_dim)
            .position(|n| n.to_ascii_lowercase().contains(token))
        {
            if !picked.contains(&idx) {
                picked.push(idx);
            }
        }
    }
    if picked.is_empty() {
        let count = max_dim.min(4);
        if count == 1 {
            picked.push(0);
        } else {
            for slot in 0..count {
                let idx = slot * (max_dim - 1) / (count - 1);
                if !picked.contains(&idx) {
                    picked.push(idx);
                }
            }
        }
    } else if picked.len() < max_dim.min(4) {
        let target = max_dim.min(4);
        for idx in 0..max_dim {
            if picked.len() >= target {
                break;
            }
            if !picked.contains(&idx) {
                picked.push(idx);
            }
        }
    }
    picked.sort_unstable();
    picked
}

fn normalize_joint_key(name: &str) -> String {
    let base = name
        .rsplit(['/', '.'])
        .next()
        .unwrap_or(name)
        .trim()
        .to_ascii_lowercase();
    base.strip_suffix("_joint").unwrap_or(&base).to_string()
}

fn is_leg_joint(name_l: &str) -> bool {
    name_l.contains("hip") || name_l.contains("knee") || name_l.contains("ankle")
}

fn is_gripper_joint(jtype: JointType, name_l: &str) -> bool {
    jtype == JointType::Prismatic
        || name_l.contains("gripper")
        || name_l.contains("finger")
        || name_l.contains("dex1")
}

fn is_synthetic_joint_names(names: &[String]) -> bool {
    if names.is_empty() {
        return true;
    }
    names.iter().all(|n| {
        let l = n.trim().to_ascii_lowercase();
        l.strip_prefix("joint_")
            .or_else(|| l.strip_prefix("j"))
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
    })
}

fn remap_joint_value(raw: f32, jtype: JointType, name_l: &str, lower: f32, upper: f32) -> f32 {
    if !raw.is_finite() {
        return 0.0;
    }
    let has_bounds = lower.is_finite() && upper.is_finite() && upper > lower;
    if is_gripper_joint(jtype, name_l) && has_bounds && (0.0..=1.0).contains(&raw) {
        return (lower + raw * (upper - lower)).clamp(lower, upper);
    }
    if has_bounds && jtype != JointType::Continuous {
        raw.clamp(lower, upper)
    } else {
        raw
    }
}

/// Maps a recorded LeRobot `observation.state` vector into `robot`'s movable joint order
/// (`RobotView::set_joint_angles`).
pub fn map_observation_state_to_movable_joints(
    robot: &Robot,
    joint_names: &[String],
    state: &[f32],
) -> Vec<f32> {
    let movable: Vec<_> = robot.joints.iter().filter(|j| j.is_movable()).collect();
    if movable.is_empty() {
        return Vec::new();
    }
    let synthetic = is_synthetic_joint_names(joint_names);
    let is_humanoid = movable
        .iter()
        .any(|j| j.name.to_ascii_lowercase().contains("shoulder_pitch"));

    if synthetic {
        let mut out = vec![0.0f32; movable.len()];
        let mut upper_slots: Vec<usize> = movable
            .iter()
            .enumerate()
            .filter(|(_, j)| !is_humanoid || !is_leg_joint(&j.name.to_ascii_lowercase()))
            .map(|(i, _)| i)
            .collect();
        if upper_slots.is_empty() {
            upper_slots = (0..movable.len()).collect();
        }
        for (s_idx, &slot) in upper_slots.iter().enumerate() {
            let Some(&raw) = state.get(s_idx) else {
                break;
            };
            let j = movable[slot];
            let name_l = j.name.to_ascii_lowercase();
            out[slot] = remap_joint_value(raw, j.joint_type, &name_l, j.limit_lower, j.limit_upper);
        }
        return out;
    }

    let exact_map: BTreeMap<String, usize> = joint_names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.trim().to_ascii_lowercase(), i))
        .collect();
    let norm_map: BTreeMap<String, usize> = joint_names
        .iter()
        .enumerate()
        .map(|(i, n)| (normalize_joint_key(n), i))
        .collect();
    let l_grip_idx = find_gripper_index(joint_names, "left");
    let r_grip_idx = find_gripper_index(joint_names, "right");

    movable
        .iter()
        .map(|j| {
            let name_l = j.name.trim().to_ascii_lowercase();
            let norm = normalize_joint_key(&j.name);
            let rec_idx = exact_map
                .get(&name_l)
                .copied()
                .or_else(|| norm_map.get(&norm).copied())
                .or_else(|| {
                    if is_gripper_joint(j.joint_type, &name_l) {
                        if name_l.contains("left") {
                            l_grip_idx
                        } else if name_l.contains("right") {
                            r_grip_idx
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    norm_map
                        .iter()
                        .find(|(k, _)| {
                            k.len() >= 4
                                && (norm.ends_with(k.as_str()) || k.ends_with(norm.as_str()))
                        })
                        .map(|(_, &i)| i)
                });
            match rec_idx.and_then(|i| state.get(i).copied()) {
                Some(raw) => {
                    remap_joint_value(raw, j.joint_type, &name_l, j.limit_lower, j.limit_upper)
                }
                None => 0.0,
            }
        })
        .collect()
}

/// Renders ONLY the real-timestamp multi-joint observation/action curve strip + Trim/Substep bar.
/// Zero 2D stick figure — the 3D robot mesh lives in `curation_robot_viewport`.
pub fn render_curation_joint_curves_rgb8(
    ep: &EpisodeMedia,
    cur: &EpisodeCuration,
    frame_idx: usize,
    light: bool,
) -> NexusPreview {
    const W: usize = 960;
    const H: usize = 156;

    let bg_bot = if light { [248, 250, 252] } else { [20, 24, 30] };
    let body_col = if light { [37, 87, 167] } else { [96, 165, 250] };
    let arm_l_col = if light { [22, 163, 74] } else { [74, 222, 128] };
    let arm_r_col = if light { [217, 119, 6] } else { [251, 191, 36] };
    let trim_shade = if light { [220, 225, 232] } else { [38, 43, 52] };
    let keep_bg = if light { [235, 245, 255] } else { [26, 40, 58] };
    let playhead_col = [215, 47, 61];
    let divider_col = if light { [170, 180, 194] } else { [71, 85, 105] };

    let mut rgb = vec![0u8; W * H * 3];
    let mut cv = Canvas { w: W, h: H, rgb: &mut rgb };
    cv.fill_rect(0, 0, W as i32, H as i32, bg_bot);
    cv.fill_rect(0, 0, W as i32, 2, divider_col);

    let safe_idx = frame_idx.min(ep.frames.len().saturating_sub(1));
    let n = ep.frames.len();
    if n >= 2 {
        let plot_l = 24i32;
        let plot_r = W as i32 - 16;
        let plot_t = 12i32;
        let plot_b = H as i32 - 24;
        let plot_w = (plot_r - plot_l).max(1) as f32;
        let plot_h = (plot_b - plot_t).max(1) as f32;
        let t0 = ep.frames[0].timestamp;
        let t1 = ep.frames[n - 1].timestamp;
        let span = (t1 - t0).max(1e-6);
        let tx = |idx: usize| -> f32 {
            let ts = ep.frames[idx.min(n - 1)].timestamp;
            plot_l as f32 + ((ts - t0) / span) as f32 * plot_w
        };

        let in_x = tx(cur.trim_start_frame as usize) as i32;
        let out_x = tx(cur.trim_end_frame.saturating_sub(1) as usize) as i32;
        cv.fill_rect(plot_l, plot_t, in_x, plot_b, trim_shade);
        cv.fill_rect(in_x, plot_t, out_x, plot_b, keep_bg);
        cv.fill_rect(out_x, plot_t, plot_r, plot_b, trim_shade);

        let palettes: [[u8; 3]; 4] = [
            arm_l_col,
            body_col,
            arm_r_col,
            if light { [147, 51, 234] } else { [192, 132, 252] },
        ];
        let max_dim = ep.frames[0].state.len();
        let dims = select_tracked_joint_dims(&ep.joint_names, max_dim);

        for (slot, &d) in dims.iter().enumerate() {
            let col = palettes[slot % palettes.len()];
            let mut vmin = f32::INFINITY;
            let mut vmax = f32::NEG_INFINITY;
            for f in &ep.frames {
                if let Some(&v) = f.state.get(d) {
                    if v.is_finite() {
                        vmin = vmin.min(v);
                        vmax = vmax.max(v);
                    }
                }
                if let Some(&v) = f.action.get(d) {
                    if v.is_finite() {
                        vmin = vmin.min(v);
                        vmax = vmax.max(v);
                    }
                }
            }
            if !vmin.is_finite() || (vmax - vmin).abs() < 1e-4 {
                vmin = -1.0;
                vmax = 1.0;
            }
            let vy = |v: f32| -> f32 {
                let u = ((v - vmin) / (vmax - vmin)).clamp(0.0, 1.0);
                plot_b as f32 - 4.0 - u * (plot_h - 8.0)
            };
            for i in 1..n {
                let x0 = tx(i - 1);
                let x1 = tx(i);
                if let (Some(&s0), Some(&s1)) = (ep.frames[i - 1].state.get(d), ep.frames[i].state.get(d)) {
                    if s0.is_finite() && s1.is_finite() {
                        cv.draw_line(x0, vy(s0), x1, vy(s1), col, 0);
                    }
                }
                if let (Some(&a0), Some(&a1)) = (ep.frames[i - 1].action.get(d), ep.frames[i].action.get(d)) {
                    if a0.is_finite() && a1.is_finite() {
                        cv.draw_dashed_line(x0, vy(a0), x1, vy(a1), col);
                    }
                }
            }
        }

        // Substep bar beneath the curve plot.
        let bar_t = plot_b + 5;
        let bar_b = H as i32 - 8;
        cv.fill_rect(plot_l, bar_t, plot_r, bar_b, trim_shade);
        for (i, m) in cur.substep_markers.iter().enumerate() {
            let mx0 = tx(m.start_frame as usize) as i32;
            let mx1 = tx(m.end_frame.saturating_sub(1) as usize) as i32;
            let mc = match m.status {
                super::overlay::SubstepStatus::Failed => [215, 47, 61],
                super::overlay::SubstepStatus::Retry => [217, 119, 6],
                super::overlay::SubstepStatus::Slow => [202, 138, 4],
                super::overlay::SubstepStatus::Ok => palettes[i % palettes.len()],
            };
            cv.fill_rect(mx0, bar_t, mx1.max(mx0 + 2), bar_b, mc);
        }

        // Trim In/Out vertical markers + bright red playhead.
        let in_col = [22, 163, 74];
        let out_col = [217, 119, 6];
        cv.fill_rect(in_x - 1, plot_t, in_x + 1, plot_b, in_col);
        cv.fill_rect(out_x - 1, plot_t, out_x + 1, plot_b, out_col);
        let ph_x = tx(safe_idx) as i32;
        cv.fill_rect(ph_x - 1, plot_t - 4, ph_x + 1, bar_b + 2, playhead_col);
    }

    NexusPreview {
        sequence: (safe_idx as u64).wrapping_add(1),
        width: W as u16,
        height: H as u16,
        rgb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn ffmpeg_extract_args_include_nostdin_and_cancel_returns_none() {
        let p = Path::new("sample.mp4");
        let args = build_ffmpeg_extract_args(p, 1.25);
        assert!(args.iter().any(|a| a == OsStr::new("-nostdin")));
        assert!(args.iter().any(|a| a == p.as_os_str()));
        assert_eq!(args.last().map(|a| a.as_os_str()), Some(OsStr::new("-")));

        // Pre-cancelled call must exit immediately without spawning ffmpeg.
        let tmp = std::env::temp_dir().join(format!(
            "dorobot_ffmpeg_cancel_test_{}.mp4",
            std::process::id()
        ));
        let _ = fs::write(&tmp, b"not-a-real-mp4");
        let res = extract_mp4_frame_png_cancellable(
            &tmp,
            0.0,
            Duration::from_secs(2),
            &AtomicBool::new(true),
        );
        let _ = fs::remove_file(&tmp);
        assert!(res.is_none());
    }

    #[test]
    #[ignore = "subprocess helper invoked by run_png_extract_command lifecycle tests"]
    fn helper_child_proc() {
        let mode = std::env::var("DOROBOT_MEDIA_READER_TEST_CHILD").unwrap_or_default();
        match mode.as_str() {
            "hang" => {
                if let Some(ready) = std::env::var_os("DOROBOT_MEDIA_READER_READY_FILE") {
                    let _ = fs::write(ready, b"ready");
                }
                // Safety ceiling so orphaned child always exits if parent crashes.
                thread::sleep(Duration::from_secs(15));
            }
            "nonzero" => std::process::exit(7),
            _ => {}
        }
    }

    fn raw_file_command(dir: &Path, filename: &str) -> Command {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd.exe");
            c.args(["/D", "/C", "type", filename]);
            c
        };
        #[cfg(unix)]
        let mut cmd = {
            let mut c = Command::new("cat");
            c.arg(filename);
            c
        };
        cmd.current_dir(dir);
        cmd
    }

    fn helper_command(mode: &str, ready_file: Option<&Path>) -> Command {
        let exe = std::env::current_exe().expect("current_exe");
        let mut cmd = Command::new(exe);
        cmd.args([
            "--exact",
            "curation::media_reader::tests::helper_child_proc",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("DOROBOT_MEDIA_READER_TEST_CHILD", mode);
        if let Some(path) = ready_file {
            cmd.env("DOROBOT_MEDIA_READER_READY_FILE", path);
        }
        cmd
    }

    #[test]
    fn red_green_pr155_subprocess_timeout_cancel_errors_and_bounded_external_png() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Timeout kills and reaps hanging child promptly.
        let ready_to = tmp.path().join("ready-timeout");
        let mut cmd_to = helper_command("hang", Some(&ready_to));
        let t0 = Instant::now();
        let err_to = run_png_extract_command(
            &mut cmd_to,
            Duration::from_millis(180),
            &AtomicBool::new(false),
            Some(MAX_PREVIEW_FRAME_PNG_BYTES),
        )
        .unwrap_err();
        assert!(matches!(err_to, FrameExtractError::Timeout(_)), "got: {err_to:?}");
        assert!(t0.elapsed() < Duration::from_secs(3), "timeout took {:?}", t0.elapsed());

        // 2. Mid-flight cancel kills and reaps running child promptly.
        let ready_cancel = tmp.path().join("ready-cancel");
        let ready_wait = ready_cancel.clone();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let cancel_bg = std::sync::Arc::clone(&cancel);
        let flipper = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready_wait.is_file() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            cancel_bg.store(true, Ordering::Release);
        });
        let mut cmd_cancel = helper_command("hang", Some(&ready_cancel));
        let t1 = Instant::now();
        let err_cancel = run_png_extract_command(
            &mut cmd_cancel,
            Duration::from_secs(10),
            &cancel,
            Some(MAX_PREVIEW_FRAME_PNG_BYTES),
        )
        .unwrap_err();
        let _ = flipper.join();
        assert_eq!(err_cancel, FrameExtractError::Cancelled);
        assert!(t1.elapsed() < Duration::from_secs(4), "cancel took {:?}", t1.elapsed());

        // 3. Non-zero exit code.
        let mut cmd_nz = helper_command("nonzero", None);
        let err_nz = run_png_extract_command(
            &mut cmd_nz,
            Duration::from_secs(5),
            &AtomicBool::new(false),
            Some(MAX_PREVIEW_FRAME_PNG_BYTES),
        )
        .unwrap_err();
        assert_eq!(err_nz, FrameExtractError::NonZeroExit(Some(7)));

        // 4. Raw stdout PNG validation with exact positive/negative controls (no libtest preamble).
        let mut valid_128 = PNG_MAGIC.to_vec();
        valid_128.resize(128, 0x33);
        fs::write(tmp.path().join("valid128.bin"), &valid_128).unwrap();
        assert_eq!(
            run_png_extract_command(
                &mut raw_file_command(tmp.path(), "valid128.bin"),
                Duration::from_secs(5),
                &AtomicBool::new(false),
                Some(128),
            )
            .expect("exact 128B valid PNG must pass at cap=128"),
            valid_128
        );
        let mut bad_magic = valid_128.clone();
        bad_magic[7] ^= 0x01;
        fs::write(tmp.path().join("badmagic.bin"), &bad_magic).unwrap();
        assert_eq!(
            run_png_extract_command(
                &mut raw_file_command(tmp.path(), "badmagic.bin"),
                Duration::from_secs(5),
                &AtomicBool::new(false),
                Some(128),
            )
            .unwrap_err(),
            FrameExtractError::InvalidPng
        );

        // 5. Raw stdout exact oversize boundary (129B fails at cap=128, passes at cap=129).
        let mut valid_129 = PNG_MAGIC.to_vec();
        valid_129.resize(129, 0x44);
        fs::write(tmp.path().join("valid129.bin"), &valid_129).unwrap();
        assert_eq!(
            run_png_extract_command(
                &mut raw_file_command(tmp.path(), "valid129.bin"),
                Duration::from_secs(5),
                &AtomicBool::new(false),
                Some(128),
            )
            .unwrap_err(),
            FrameExtractError::OutputTooLarge(128)
        );
        assert_eq!(
            run_png_extract_command(
                &mut raw_file_command(tmp.path(), "valid129.bin"),
                Duration::from_secs(5),
                &AtomicBool::new(false),
                Some(129),
            )
            .expect("exact 129B valid PNG must pass at cap=129"),
            valid_129
        );

        // 6. Valid PNG bytes piped raw on stdout succeed cleanly.
        let png_bytes = b"\x89PNG\r\n\x1a\nvalid-png-payload".to_vec();
        let png_path = tmp.path().join("frame.png");
        fs::write(&png_path, &png_bytes).unwrap();
        let ok = run_png_extract_command(
            &mut raw_file_command(tmp.path(), "frame.png"),
            Duration::from_secs(5),
            &AtomicBool::new(false),
            Some(1024),
        )
        .expect("valid png pipe must succeed");
        assert_eq!(ok, png_bytes);

        // 6b. Missing stdout pipe must kill and reap the spawned child before returning SpawnFailed.
        struct ChildReapGuard(std::process::Child);
        impl Drop for ChildReapGuard {
            fn drop(&mut self) {
                if matches!(self.0.try_wait(), Ok(None)) {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }
        let mut cmd_no_stdout = helper_command("hang", None);
        let mut child_no_stdout = ChildReapGuard(
            cmd_no_stdout
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn hang child without stdout pipe"),
        );
        let t_ns = Instant::now();
        let err_ns = run_png_extract_child(
            &mut child_no_stdout.0,
            Duration::from_secs(10),
            &AtomicBool::new(false),
            Some(1024),
        )
        .unwrap_err();
        assert!(matches!(err_ns, FrameExtractError::SpawnFailed(_)), "got: {err_ns:?}");
        assert!(t_ns.elapsed() < Duration::from_secs(3), "missing stdout did not kill/reap promptly: {:?}", t_ns.elapsed());
        assert!(
            child_no_stdout.0.try_wait().expect("try_wait").is_some(),
            "missing stdout child must already be killed and reaped when run_png_extract_child returns"
        );

        // 7. Bounded external PNG reader rejects oversized files and respects cancel flag.
        let huge = tmp.path().join("frame-000000.png");
        let missing = tmp.path().join("frame_000000.png");
        let mut huge_data = PNG_MAGIC.to_vec();
        huge_data.resize(2048, 0);
        fs::write(&huge, &huge_data).unwrap();
        assert!(read_external_png_bounded(&huge, &missing, 1024, &AtomicBool::new(false)).is_none());
        assert!(read_external_png_bounded(&png_path, &missing, 1024, &AtomicBool::new(true)).is_none());
        assert_eq!(
            read_external_png_bounded(&png_path, &missing, 1024, &AtomicBool::new(false)),
            Some(png_bytes)
        );
    }

    #[test]
    fn red_green_pr155_materialize_source_dispatch_negative_seek_and_header_only_qa() {
        let tmp = tempfile::tempdir().unwrap();
        let ext_dir = tmp.path().join("ext");
        fs::create_dir_all(&ext_dir).unwrap();
        let vid_path = tmp.path().join("dummy.mp4");
        fs::write(&vid_path, b"not-a-video").unwrap();

        // 1. Negative seek_s is rejected before spawning ffmpeg.
        let err_neg = extract_mp4_frame_png_detailed(
            &vid_path,
            -0.5,
            Duration::from_secs(2),
            &AtomicBool::new(false),
            None,
        )
        .unwrap_err();
        assert!(matches!(err_neg, FrameExtractError::InvalidInput(_)), "got: {err_neg:?}");

        // 2. ExternalPngDir valid PNG larger than 16 MiB preview cap succeeds in materialize
        //    while preview bounded reader rejects it.
        let big_png_path = ext_dir.join("frame-000000.png");
        let mut big_png = PNG_MAGIC.to_vec();
        big_png.resize(MAX_PREVIEW_FRAME_PNG_BYTES + 64, 0x42);
        fs::write(&big_png_path, &big_png).unwrap();
        let missing_alt = ext_dir.join("frame_000000.png");
        assert!(
            read_external_png_bounded(
                &big_png_path,
                &missing_alt,
                MAX_PREVIEW_FRAME_PNG_BYTES,
                &AtomicBool::new(false),
            )
            .is_none()
        );

        let mut sources = BTreeMap::new();
        sources.insert(
            "ext_cam".into(),
            CameraMediaSource::ExternalPngDir { dir: ext_dir.clone() },
        );
        sources.insert(
            "vid_cam".into(),
            CameraMediaSource::VideoFile {
                path: vid_path.clone(),
                from_timestamp_s: 0.0,
                to_timestamp_s: 1.0,
            },
        );
        sources.insert(
            "emb_cam".into(),
            CameraMediaSource::EmbeddedParquetPng {
                parquet_path: tmp.path().join("emb.parquet"),
                column: "observation.images.emb_cam".into(),
            },
        );
        let mut embedded_pngs = BTreeMap::new();
        embedded_pngs.insert("emb_cam".into(), vec![Some(b"not-a-png".to_vec())]);
        let ep = EpisodeMedia {
            episode_index: 3,
            profile_id: "unitree_g1_23dof_dex1".into(),
            fps: 30.0,
            frames: vec![EpisodeFrame {
                timestamp: 0.0,
                frame_index: 0,
                state: vec![],
                action: vec![],
            }],
            joint_names: vec![],
            camera_sources: sources,
            embedded_pngs,
        };

        assert!(ep.has_valid_frame_png("ext_cam", 0));
        let mat_big = ep
            .frame_png_bytes_for_materialize("ext_cam", 0, Duration::from_secs(2))
            .expect("materialize must accept >16 MiB valid external PNG")
            .expect("bytes present");
        assert_eq!(mat_big.len(), big_png.len());

        // 3. Corrupt/short external PNG fails has_valid_frame_png and materialize fails fast with context.
        fs::write(&big_png_path, b"short").unwrap();
        assert!(!ep.has_valid_frame_png("ext_cam", 0));
        let err_ext_bad = ep
            .frame_png_bytes_for_materialize("ext_cam", 0, Duration::from_secs(2))
            .unwrap_err();
        assert!(err_ext_bad.contains("episode=3") && err_ext_bad.contains("camera=ext_cam") && err_ext_bad.contains("frame=0"), "got: {err_ext_bad}");

        fs::remove_file(&big_png_path).unwrap();
        assert!(!ep.has_valid_frame_png("ext_cam", 0));
        let err_ext_miss = ep
            .frame_png_bytes_for_materialize("ext_cam", 0, Duration::from_secs(2))
            .unwrap_err();
        assert!(err_ext_miss.contains("episode=3") && err_ext_miss.contains("camera=ext_cam") && err_ext_miss.contains("frame=0"), "got: {err_ext_miss}");

        // 4. Out-of-bounds video seek spec fails fast instead of returning Ok(None).
        let err_vid_oob = ep
            .frame_png_bytes_for_materialize("vid_cam", 9, Duration::from_secs(2))
            .unwrap_err();
        assert!(err_vid_oob.contains("episode=3") && err_vid_oob.contains("camera=vid_cam") && err_vid_oob.contains("frame=9"), "got: {err_vid_oob}");

        // 5. Corrupt & missing embedded PNG fail fast with context.
        let err_emb_bad = ep
            .frame_png_bytes_for_materialize("emb_cam", 0, Duration::from_secs(2))
            .unwrap_err();
        assert!(err_emb_bad.contains("episode=3") && err_emb_bad.contains("camera=emb_cam") && err_emb_bad.contains("frame=0"), "got: {err_emb_bad}");
        let err_emb_miss = ep
            .frame_png_bytes_for_materialize("emb_cam", 5, Duration::from_secs(2))
            .unwrap_err();
        assert!(err_emb_miss.contains("episode=3") && err_emb_miss.contains("camera=emb_cam") && err_emb_miss.contains("frame=5"), "got: {err_emb_miss}");
    }
}
