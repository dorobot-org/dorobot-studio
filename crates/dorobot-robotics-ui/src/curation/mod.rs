//! M3 Task Data Browser, Non-Destructive Curation Overlay, Pre-Train QA Gate & Materialized Release.

pub mod cloud_sync;
pub mod materialize;
pub mod media_reader;
pub mod overlay;
pub mod qa_inspector;
#[cfg(test)]
mod tests;

pub use materialize::{MaterializedReleaseBuilder, MaterializedReleaseResult};
pub use media_reader::{
    map_observation_state_to_movable_joints, render_curation_joint_curves_rgb8, CameraMediaSource,
    EpisodeMedia, UnifiedEpisodeMediaReader,
};
pub use overlay::{
    batch_auto_trim_idle, batch_disable_failed_tags, load_or_init_overlay, save_overlay_sidecar,
    CurationOverlay, EpisodeCuration, SubstepMarker, SubstepStatus, STANDARD_QUALITY_TAGS,
};
use overlay::overlay_sidecar_path;
pub use qa_inspector::{PreTrainQaInspector, PreTrainQaReport, QaCheckItem, QaSeverity};

use dorobot_studio_core::data::LeRobotDataset;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredDataset {
    pub dataset_id: String,
    pub root: PathBuf,
    pub profile_id: String,
    pub total_episodes: u64,
    pub total_frames: u64,
    pub fps: f64,
    pub is_latest: bool,
    pub has_overlay: bool,
    pub modified_unix_s: u64,
}

fn scan_for_lerobot_dirs(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    if depth > 3 {
        return;
    }
    if dir.join("meta").join("info.json").is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || matches!(name, "releases" | "curation_overlays" | "models" | "logs") {
            continue;
        }
        if path.is_dir() {
            scan_for_lerobot_dirs(&path, depth + 1, out);
        }
    }
}

/// Discover local LeRobot datasets under `data_root`, pinning the newest (or `latest_hint`) at index 0.
pub fn discover_local_datasets(data_root: &Path, latest_hint: Option<&Path>) -> Vec<DiscoveredDataset> {
    let mut dirs = Vec::new();
    if data_root.is_dir() {
        scan_for_lerobot_dirs(data_root, 0, &mut dirs);
    }
    if let Some(hint) = latest_hint {
        if hint.join("meta").join("info.json").is_file() && !dirs.iter().any(|p| p == hint) {
            dirs.push(hint.to_path_buf());
        }
    }
    let mut items = Vec::new();
    for root in dirs {
        let Ok(ds) = LeRobotDataset::open(&root) else {
            continue;
        };
        let dataset_id = root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dataset")
            .to_string();
        let modified_unix_s = fs::metadata(root.join("meta").join("info.json"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let has_overlay = overlay_sidecar_path(data_root, &dataset_id).is_file();
        items.push(DiscoveredDataset {
            dataset_id,
            root,
            profile_id: ds.info.robot_type.clone(),
            total_episodes: ds.info.total_episodes,
            total_frames: ds.info.total_frames,
            fps: ds.info.fps,
            is_latest: false,
            has_overlay,
            modified_unix_s,
        });
    }
    items.sort_by(|a, b| {
        let a_hint = latest_hint.is_some_and(|h| h == a.root);
        let b_hint = latest_hint.is_some_and(|h| h == b.root);
        b_hint
            .cmp(&a_hint)
            .then_with(|| b.modified_unix_s.cmp(&a.modified_unix_s))
            .then_with(|| a.dataset_id.cmp(&b.dataset_id))
    });
    if let Some(first) = items.first_mut() {
        first.is_latest = true;
    }
    items
}
