//! Non-destructive sidecar curation overlay (`dorobot.dataset.curation_overlay/v1`).

use chrono::{SecondsFormat, Utc};
use dorobot_studio_core::data::{EpisodeFrame, LeRobotDataset};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const CURATION_OVERLAY_SCHEMA_V1: &str = "dorobot.dataset.curation_overlay/v1";

pub const STANDARD_QUALITY_TAGS: [&str; 10] = [
    "clean",
    "smooth",
    "edge_case",
    "re_grasp",
    "slow_start",
    "slow_end",
    "grasp_slip",
    "collision",
    "occluded_cam",
    "incomplete",
];

pub(crate) const FAILED_QUALITY_TAGS: [&str; 4] = [
    "grasp_slip",
    "collision",
    "occluded_cam",
    "incomplete",
];

static OVERLAY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubstepStatus {
    #[default]
    Ok,
    Slow,
    Retry,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubstepMarker {
    pub step_id: String,
    pub label: String,
    pub start_frame: u64,
    pub end_frame: u64,
    pub status: SubstepStatus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EpisodeCuration {
    pub enabled: bool,
    pub trim_start_frame: u64,
    pub trim_end_frame: u64,
    pub trim_start_s: f64,
    pub trim_end_s: f64,
    #[serde(default)]
    pub substep_markers: Vec<SubstepMarker>,
    #[serde(default)]
    pub quality_tags: Vec<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub auto_trimmed_idle: bool,
}

impl EpisodeCuration {
    pub fn kept_frames(&self) -> u64 {
        self.trim_end_frame.saturating_sub(self.trim_start_frame)
    }

    pub fn has_failed_tag(&self) -> bool {
        self.quality_tags
            .iter()
            .any(|t| FAILED_QUALITY_TAGS.contains(&t.as_str()))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurationOverlay {
    pub schema_version: String,
    pub dataset_id: String,
    pub raw_dataset_root: PathBuf,
    pub raw_fingerprint_sha256: String,
    pub updated_at_utc: String,
    pub episodes: BTreeMap<u64, EpisodeCuration>,
}

fn collect_parquet_meta(root: &Path, dir: &Path, out: &mut Vec<(String, u64)>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!("Symlink rejected in dataset: {}", path.display()));
        }
        if meta.is_dir() {
            collect_parquet_meta(root, &path, out)?;
        } else if meta.is_file() && path.extension().is_some_and(|ext| ext == "parquet") {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, meta.len()));
        }
    }
    Ok(())
}

/// Deterministic SHA-256 over `meta/info.json` bytes + sorted `data/**/*.parquet` paths & sizes.
pub(crate) fn compute_raw_dataset_fingerprint(raw_root: &Path) -> Result<String, String> {
    let info_path = raw_root.join("meta").join("info.json");
    let info_bytes = fs::read(&info_path)
        .map_err(|e| format!("Cannot read {}: {e}", info_path.display()))?;
    let mut pq_meta = Vec::new();
    let data_dir = raw_root.join("data");
    if data_dir.is_dir() {
        collect_parquet_meta(raw_root, &data_dir, &mut pq_meta)?;
    }
    pq_meta.sort();

    let mut hasher = Sha256::new();
    hasher.update(b"dorobot.raw_dataset_fingerprint/v1\n");
    hasher.update((info_bytes.len() as u64).to_le_bytes());
    hasher.update(&info_bytes);
    for (rel, len) in pq_meta {
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update(len.to_le_bytes());
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn sanitize_dataset_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let clean = out.trim_matches(|c| c == '-' || c == '.');
    if clean.is_empty() {
        "dataset".to_string()
    } else {
        clean.chars().take(96).collect()
    }
}

pub(crate) fn overlay_sidecar_path(data_root: &Path, dataset_id: &str) -> PathBuf {
    data_root
        .join("curation_overlays")
        .join(format!("{}.overlay.v1.json", sanitize_dataset_slug(dataset_id)))
}

fn write_json_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Overlay path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
    let seq = OVERLAY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("overlay"),
        std::process::id(),
        seq
    ));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("open temp {}: {e}", tmp.display()))?;
    let res = (|| -> Result<(), String> {
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn episode_frame_timestamps(frames: &[EpisodeFrame], start: u64, end: u64) -> (f64, f64) {
    if frames.is_empty() {
        return (0.0, 0.0);
    }
    let s_idx = (start as usize).min(frames.len() - 1);
    let e_idx = (end.saturating_sub(1) as usize).min(frames.len() - 1);
    let ts0 = frames[s_idx].timestamp;
    let ts1 = frames[e_idx].timestamp;
    (
        if ts0.is_finite() { ts0 } else { 0.0 },
        if ts1.is_finite() { ts1 } else { 0.0 },
    )
}

impl CurationOverlay {
    pub fn default_for_dataset(
        dataset_id: impl Into<String>,
        raw_root: &Path,
        ds: &LeRobotDataset,
    ) -> Result<Self, String> {
        let fingerprint = compute_raw_dataset_fingerprint(raw_root)?;
        let mut episodes = BTreeMap::new();
        for meta in &ds.episodes {
            let ep = ds
                .load_episode(meta.episode_index)
                .map_err(|e| format!("load_episode({}): {e}", meta.episode_index))?;
            let count = ep.frames.len() as u64;
            let (ts_s, ts_e) = episode_frame_timestamps(&ep.frames, 0, count);
            episodes.insert(
                meta.episode_index,
                EpisodeCuration {
                    enabled: true,
                    trim_start_frame: 0,
                    trim_end_frame: count,
                    trim_start_s: ts_s,
                    trim_end_s: ts_e,
                    substep_markers: Vec::new(),
                    quality_tags: Vec::new(),
                    note: String::new(),
                    auto_trimmed_idle: false,
                },
            );
        }
        Ok(Self {
            schema_version: CURATION_OVERLAY_SCHEMA_V1.to_string(),
            dataset_id: dataset_id.into(),
            raw_dataset_root: raw_root.to_path_buf(),
            raw_fingerprint_sha256: fingerprint,
            updated_at_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            episodes,
        })
    }

    pub fn sync_trim_timestamps(&mut self, ep_index: u64, frames: &[EpisodeFrame]) {
        if let Some(cur) = self.episodes.get_mut(&ep_index) {
            let (ts_s, ts_e) =
                episode_frame_timestamps(frames, cur.trim_start_frame, cur.trim_end_frame);
            cur.trim_start_s = ts_s;
            cur.trim_end_s = ts_e;
            self.updated_at_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        }
    }

    pub fn validate_against_dataset(&self, ds: &LeRobotDataset) -> Result<(), Vec<String>> {
        let mut errs = Vec::new();
        if self.schema_version != CURATION_OVERLAY_SCHEMA_V1 {
            errs.push(format!(
                "Invalid overlay schema_version {:?} (expected {CURATION_OVERLAY_SCHEMA_V1})",
                self.schema_version
            ));
        }
        match compute_raw_dataset_fingerprint(&self.raw_dataset_root) {
            Ok(actual_fp) => {
                if actual_fp != self.raw_fingerprint_sha256 {
                    errs.push(format!(
                        "Raw dataset fingerprint drifted: overlay={}, actual={}",
                        self.raw_fingerprint_sha256, actual_fp
                    ));
                }
            }
            Err(e) => errs.push(format!("Cannot fingerprint raw dataset: {e}")),
        }

        let mut frame_counts = BTreeMap::new();
        for meta in &ds.episodes {
            let count = ds
                .load_episode(meta.episode_index)
                .map(|e| e.frames.len() as u64)
                .unwrap_or(meta.length);
            frame_counts.insert(meta.episode_index, count);
        }

        for (&ep_idx, cur) in &self.episodes {
            let Some(&total) = frame_counts.get(&ep_idx) else {
                errs.push(format!("Overlay references unknown episode {ep_idx}"));
                continue;
            };
            if cur.trim_start_frame >= cur.trim_end_frame {
                errs.push(format!(
                    "Episode {ep_idx}: trim_start_frame ({}) must be < trim_end_frame ({})",
                    cur.trim_start_frame, cur.trim_end_frame
                ));
            }
            if cur.trim_end_frame > total {
                errs.push(format!(
                    "Episode {ep_idx}: trim_end_frame ({}) exceeds total frames ({total})",
                    cur.trim_end_frame
                ));
            }
            if cur.enabled && cur.kept_frames() < 2 {
                errs.push(format!(
                    "Episode {ep_idx}: enabled episode must keep >= 2 frames (got {})",
                    cur.kept_frames()
                ));
            }
            let mut prev_end = 0u64;
            for (i, m) in cur.substep_markers.iter().enumerate() {
                if m.start_frame >= m.end_frame || m.end_frame > total {
                    errs.push(format!(
                        "Episode {ep_idx} marker #{i} ({}): invalid range [{}, {}) for total {total}",
                        m.step_id, m.start_frame, m.end_frame
                    ));
                }
                if i > 0 && m.start_frame < prev_end {
                    errs.push(format!(
                        "Episode {ep_idx} marker #{i} ({}): overlaps previous marker ending at {prev_end}",
                        m.step_id
                    ));
                }
                prev_end = m.end_frame;
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs)
        }
    }
}

pub fn load_or_init_overlay(
    data_root: &Path,
    dataset_id: &str,
    raw_root: &Path,
    ds: &LeRobotDataset,
) -> Result<CurationOverlay, String> {
    let sidecar = overlay_sidecar_path(data_root, dataset_id);
    if sidecar.is_file() {
        let bytes = fs::read(&sidecar).map_err(|e| format!("read {}: {e}", sidecar.display()))?;
        let mut parsed: CurationOverlay = serde_json::from_slice(&bytes)
            .map_err(|e| format!("parse {}: {e}", sidecar.display()))?;
        if parsed.schema_version != CURATION_OVERLAY_SCHEMA_V1 {
            return Err(format!(
                "Unsupported overlay schema {:?}",
                parsed.schema_version
            ));
        }
        // Keep raw_dataset_root pointed at the opened root only if identical canonical path.
        if parsed.raw_dataset_root.as_os_str().is_empty() {
            parsed.raw_dataset_root = raw_root.to_path_buf();
        }
        return Ok(parsed);
    }
    CurationOverlay::default_for_dataset(dataset_id, raw_root, ds)
}

/// Persist overlay strictly inside `<data_root>/curation_overlays/` (NEVER mutates raw dataset).
pub fn save_overlay_sidecar(data_root: &Path, overlay: &CurationOverlay) -> Result<PathBuf, String> {
    let path = overlay_sidecar_path(data_root, &overlay.dataset_id);
    let mut updated = overlay.clone();
    updated.updated_at_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let bytes = serde_json::to_vec_pretty(&updated).map_err(|e| e.to_string())?;
    write_json_atomic(&path, &bytes)?;
    Ok(path)
}

pub(crate) fn overlay_canonical_sha256(overlay: &CurationOverlay) -> String {
    let bytes = serde_json::to_vec(overlay).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    format!("{:x}", hasher.finalize())
}

/// Detect leading and trailing near-static frames while guaranteeing at least 2 frames kept.
pub(crate) fn auto_detect_idle_trim(frames: &[EpisodeFrame], velocity_eps: f32, pad_frames: u64) -> (u64, u64) {
    let n = frames.len();
    if n <= 2 {
        return (0, n as u64);
    }
    let eps = if velocity_eps.is_finite() && velocity_eps > 0.0 {
        velocity_eps
    } else {
        1e-3
    };
    let mut first_active = None;
    let mut last_active = None;
    for i in 1..n {
        let s0 = &frames[i - 1].state;
        let s1 = &frames[i].state;
        let max_d = s0
            .iter()
            .zip(s1.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        if max_d > eps {
            if first_active.is_none() {
                first_active = Some((i - 1) as u64);
            }
            last_active = Some((i + 1) as u64);
        }
    }
    let (Some(start), Some(end)) = (first_active, last_active) else {
        return (0, n as u64);
    };
    let trimmed_start = start.saturating_sub(pad_frames);
    let trimmed_end = (end + pad_frames).min(n as u64);
    if trimmed_end.saturating_sub(trimmed_start) < 2 {
        (0, n as u64)
    } else {
        (trimmed_start, trimmed_end)
    }
}

pub fn batch_auto_trim_idle(overlay: &mut CurationOverlay, ds: &LeRobotDataset) -> usize {
    let mut changed = 0usize;
    for meta in &ds.episodes {
        let Ok(ep) = ds.load_episode(meta.episode_index) else {
            continue;
        };
        let (ns, ne) = auto_detect_idle_trim(&ep.frames, 1e-3, 2);
        if let Some(cur) = overlay.episodes.get_mut(&meta.episode_index) {
            if cur.trim_start_frame != ns || cur.trim_end_frame != ne {
                cur.trim_start_frame = ns;
                cur.trim_end_frame = ne;
                let (ts_s, ts_e) = episode_frame_timestamps(&ep.frames, ns, ne);
                cur.trim_start_s = ts_s;
                cur.trim_end_s = ts_e;
                cur.auto_trimmed_idle = true;
                changed += 1;
            }
        }
    }
    if changed > 0 {
        overlay.updated_at_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    }
    changed
}

pub fn batch_disable_failed_tags(overlay: &mut CurationOverlay) -> usize {
    let mut disabled = 0usize;
    for cur in overlay.episodes.values_mut() {
        if cur.enabled && cur.has_failed_tag() {
            cur.enabled = false;
            disabled += 1;
        }
    }
    if disabled > 0 {
        overlay.updated_at_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    }
    disabled
}
