//! 9-point pre-training QA inspector evaluated strictly over enabled trimmed episodes.

use super::media_reader::{CameraMediaSource, UnifiedEpisodeMediaReader};
use super::overlay::CurationOverlay;
use crate::unified_orchestration::profile_control_spec;
use dorobot_studio_core::data::LeRobotDataset;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QaSeverity {
    Pass,
    Warn,
    Fail,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QaCheckItem {
    pub code: String,
    pub label_zh: String,
    pub label_en: String,
    pub severity: QaSeverity,
    pub measured: String,
    pub threshold: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreTrainQaReport {
    pub profile_id: String,
    pub enabled_episodes: usize,
    pub total_episodes: usize,
    pub kept_frames: u64,
    pub trimmed_frames: u64,
    pub actual_hz: f64,
    pub target_hz: f64,
    pub drop_rate_pct: f64,
    pub missing_camera_frames: u64,
    pub overall: QaSeverity,
    pub items: Vec<QaCheckItem>,
    pub blockers: Vec<String>,
}

pub struct PreTrainQaInspector;

impl PreTrainQaInspector {
    pub fn inspect(
        raw_root: &Path,
        overlay: &CurationOverlay,
        profile_id: &str,
    ) -> Result<PreTrainQaReport, String> {
        let ds = LeRobotDataset::open(raw_root)
            .map_err(|e| format!("Cannot open dataset {}: {e}", raw_root.display()))?;
        let reader = UnifiedEpisodeMediaReader::open(raw_root)?;
        let spec = profile_control_spec(profile_id).ok();

        let target_hz = ds.info.fps;
        let total_episodes = ds.episodes.len();
        let mut enabled_episodes = 0usize;
        let mut kept_frames = 0u64;
        let mut trimmed_frames = 0u64;
        let mut min_kept = u64::MAX;
        let mut schema_errors: Vec<String> = Vec::new();
        let mut non_finite_count = 0u64;
        let mut non_monotonic_ts = 0u64;
        let mut dropped_frames = 0u64;
        let mut pos_dts: Vec<f64> = Vec::new();
        let mut missing_camera_frames = 0u64;
        let mut limit_violation_frames = 0u64;
        let mut hard_limit_exceed = false;
        let mut jump_steps = 0u64;
        let mut action_steps = 0u64;
        let mut static_frames = 0u64;
        let mut delta_frames = 0u64;

        let rt = ds.info.robot_type.trim();
        let requested = profile_id.trim();
        if !rt.is_empty() && rt != requested {
            schema_errors.push(format!("robot_type={rt} != {requested}"));
        }
        if !target_hz.is_finite() || target_hz <= 0.0 {
            schema_errors.push(format!("invalid fps={target_hz}"));
        }
        let drop_threshold_s = if target_hz.is_finite() && target_hz > 0.0 {
            (1.5 / target_hz) + 1e-6
        } else {
            f64::INFINITY
        };

        for meta in &ds.episodes {
            let total_ep_len = meta.length;
            let Some(cur) = overlay.episodes.get(&meta.episode_index) else {
                continue;
            };
            if !cur.enabled {
                trimmed_frames = trimmed_frames.saturating_add(total_ep_len);
                continue;
            }
            let ep_media = reader.load_episode_media(meta.episode_index)?;
            let ep_len = ep_media.frames.len() as u64;
            let start = cur.trim_start_frame.min(ep_len);
            let end = cur.trim_end_frame.min(ep_len);
            if end <= start {
                schema_errors.push(format!("ep {} invalid trim [{start}, {end})", meta.episode_index));
                continue;
            }
            enabled_episodes += 1;
            let slice = &ep_media.frames[start as usize..end as usize];
            let slice_len = slice.len() as u64;
            kept_frames += slice_len;
            trimmed_frames += ep_len.saturating_sub(slice_len);
            min_kept = min_kept.min(slice_len);

            if let Some(ref s) = spec {
                let exp_dim = s.joint_names.len();
                for f in slice {
                    if f.state.len() != exp_dim || f.action.len() != exp_dim {
                        schema_errors.push(format!(
                            "ep {} frame {} dim state={} action={} expected={exp_dim}",
                            meta.episode_index,
                            f.frame_index,
                            f.state.len(),
                            f.action.len()
                        ));
                        break;
                    }
                }
            }

            // Camera checks strictly over required cameras + declared observation.images.*
            let mut req_cams: Vec<String> = ep_media.camera_sources.keys().cloned().collect();
            if let Some(ref s) = spec {
                for c in s.required_cameras {
                    let key = format!("observation.images.{c}");
                    if !req_cams.contains(&key) {
                        req_cams.push(key);
                    }
                }
            }
            req_cams.sort();
            req_cams.dedup();
            for cam_key in &req_cams {
                match ep_media.camera_sources.get(cam_key) {
                    Some(CameraMediaSource::VideoFile { .. }) => {
                        // Video-backed episode has a real mp4 file on disk.
                    }
                    Some(CameraMediaSource::EmbeddedParquetPng { .. })
                    | Some(CameraMediaSource::ExternalPngDir { .. }) => {
                        for local_idx in start as usize..end as usize {
                            if !ep_media.has_valid_frame_png(cam_key, local_idx) {
                                missing_camera_frames += 1;
                            }
                        }
                    }
                    None => {
                        missing_camera_frames += slice_len;
                    }
                }
            }

            // Per-frame & inter-frame kinematics/timestamp checks
            for (i, f) in slice.iter().enumerate() {
                if !f.timestamp.is_finite()
                    || f.state.iter().any(|v| !v.is_finite())
                    || f.action.iter().any(|v| !v.is_finite())
                {
                    non_finite_count += 1;
                }
                if let Some(ref s) = spec {
                    let mut violated = false;
                    for (j, (&st, (&lo, &hi))) in f
                        .state
                        .iter()
                        .zip(s.action_lower.iter().zip(s.action_upper.iter()))
                        .enumerate()
                    {
                        let _ = j;
                        if st.is_finite() {
                            let val = st as f64;
                            if val < lo - 1e-4 || val > hi + 1e-4 {
                                violated = true;
                                if val < lo - 0.15 || val > hi + 0.15 {
                                    hard_limit_exceed = true;
                                }
                            }
                        }
                    }
                    if violated {
                        limit_violation_frames += 1;
                    }
                }
                if i > 0 {
                    let prev = &slice[i - 1];
                    let dt = f.timestamp - prev.timestamp;
                    if !dt.is_finite() || dt <= 0.0 {
                        non_monotonic_ts += 1;
                    } else {
                        pos_dts.push(dt);
                        if dt > drop_threshold_s {
                            let missed = ((dt * target_hz).round() as u64).saturating_sub(1);
                            dropped_frames += missed.max(1);
                        }
                    }
                    let max_state_delta = f
                        .state
                        .iter()
                        .zip(prev.state.iter())
                        .map(|(a, b)| (a - b).abs())
                        .fold(0.0f32, f32::max);
                    delta_frames += 1;
                    if max_state_delta < 1e-3 {
                        static_frames += 1;
                    }
                    if let Some(ref s) = spec {
                        action_steps += 1;
                        let jumped = f
                            .action
                            .iter()
                            .zip(prev.action.iter())
                            .zip(s.max_delta_per_step.iter())
                            .any(|((a, b), max_d)| ((*a as f64) - (*b as f64)).abs() > *max_d + 1e-4);
                        if jumped {
                            jump_steps += 1;
                        }
                    }
                }
            }
        }

        let actual_hz = if !pos_dts.is_empty() {
            pos_dts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let med = pos_dts[pos_dts.len() / 2];
            if med > 0.0 { 1.0 / med } else { 0.0 }
        } else {
            0.0
        };
        let drop_rate_pct = if kept_frames > 0 {
            (dropped_frames as f64 / (kept_frames + dropped_frames) as f64) * 100.0
        } else {
            0.0
        };
        let limit_pct = if kept_frames > 0 {
            (limit_violation_frames as f64 / kept_frames as f64) * 100.0
        } else {
            0.0
        };
        let jump_pct = if action_steps > 0 {
            (jump_steps as f64 / action_steps as f64) * 100.0
        } else {
            0.0
        };
        let static_pct = if delta_frames > 0 {
            (static_frames as f64 / delta_frames as f64) * 100.0
        } else {
            0.0
        };
        let min_kept_val = if enabled_episodes > 0 { min_kept } else { 0 };

        let items = vec![
            QaCheckItem {
                code: "effective_episodes".into(),
                label_zh: "有效片段数".into(),
                label_en: "Enabled episodes".into(),
                severity: if enabled_episodes == 0 {
                    QaSeverity::Fail
                } else if enabled_episodes < 3 {
                    QaSeverity::Warn
                } else {
                    QaSeverity::Pass
                },
                measured: format!("{enabled_episodes}/{total_episodes}"),
                threshold: ">=1 (推荐>=3)".into(),
            },
            QaCheckItem {
                code: "min_episode_frames".into(),
                label_zh: "最短片段帧数".into(),
                label_en: "Min episode frames".into(),
                severity: if min_kept_val < 2 {
                    QaSeverity::Fail
                } else if min_kept_val < 15 {
                    QaSeverity::Warn
                } else {
                    QaSeverity::Pass
                },
                measured: format!("{min_kept_val}"),
                threshold: ">=2 (推荐>=15)".into(),
            },
            QaCheckItem {
                code: "schema_and_profile".into(),
                label_zh: "Profile 与维度".into(),
                label_en: "Schema & profile".into(),
                severity: if schema_errors.is_empty() {
                    QaSeverity::Pass
                } else {
                    QaSeverity::Fail
                },
                measured: if schema_errors.is_empty() {
                    format!("{requested} OK")
                } else {
                    schema_errors[0].clone()
                },
                threshold: "维度与 fps 匹配".into(),
            },
            QaCheckItem {
                code: "finite_values".into(),
                label_zh: "数值有限性".into(),
                label_en: "Finite values".into(),
                severity: if non_finite_count == 0 {
                    QaSeverity::Pass
                } else {
                    QaSeverity::Fail
                },
                measured: format!("{non_finite_count} NaN/Inf"),
                threshold: "0".into(),
            },
            QaCheckItem {
                code: "timestamp_drop_rate".into(),
                label_zh: "时间戳与丢帧率".into(),
                label_en: "Timestamp & drops".into(),
                severity: if non_monotonic_ts > 0 || drop_rate_pct > 5.0 {
                    QaSeverity::Fail
                } else if drop_rate_pct > 1.0 {
                    QaSeverity::Warn
                } else {
                    QaSeverity::Pass
                },
                measured: format!("{drop_rate_pct:.2}% (non_mono={non_monotonic_ts})"),
                threshold: "<=5.0%".into(),
            },
            QaCheckItem {
                code: "camera_completeness".into(),
                label_zh: "相机完整性".into(),
                label_en: "Camera frames".into(),
                severity: if missing_camera_frames == 0 {
                    QaSeverity::Pass
                } else {
                    QaSeverity::Fail
                },
                measured: format!("{missing_camera_frames} missing"),
                threshold: "0".into(),
            },
            QaCheckItem {
                code: "joint_limits".into(),
                label_zh: "关节限位合规".into(),
                label_en: "Joint limits".into(),
                severity: if hard_limit_exceed || limit_pct > 5.0 {
                    QaSeverity::Fail
                } else if limit_violation_frames > 0 {
                    QaSeverity::Warn
                } else {
                    QaSeverity::Pass
                },
                measured: format!("{limit_pct:.2}% ({limit_violation_frames}f)"),
                threshold: "<=5.0%".into(),
            },
            QaCheckItem {
                code: "action_jump_rate".into(),
                label_zh: "动作单步跳变".into(),
                label_en: "Action jump rate".into(),
                severity: if jump_pct > 5.0 {
                    QaSeverity::Fail
                } else if jump_pct > 1.0 {
                    QaSeverity::Warn
                } else {
                    QaSeverity::Pass
                },
                measured: format!("{jump_pct:.2}% ({jump_steps}/{action_steps})"),
                threshold: "<=5.0%".into(),
            },
            QaCheckItem {
                code: "static_frame_ratio".into(),
                label_zh: "首尾静止帧占比".into(),
                label_en: "Static frame ratio".into(),
                severity: if static_pct > 30.0 {
                    QaSeverity::Warn
                } else {
                    QaSeverity::Pass
                },
                measured: format!("{static_pct:.1}%"),
                threshold: "<=30% (warn)".into(),
            },
        ];

        let blockers: Vec<String> = items
            .iter()
            .filter(|i| i.severity == QaSeverity::Fail)
            .map(|i| format!("{} ({})", i.code, i.measured))
            .collect();
        let overall = if !blockers.is_empty() {
            QaSeverity::Fail
        } else if items.iter().any(|i| i.severity == QaSeverity::Warn) {
            QaSeverity::Warn
        } else {
            QaSeverity::Pass
        };

        Ok(PreTrainQaReport {
            profile_id: requested.to_string(),
            enabled_episodes,
            total_episodes,
            kept_frames,
            trimmed_frames,
            actual_hz,
            target_hz,
            drop_rate_pct,
            missing_camera_frames,
            overall,
            items,
            blockers,
        })
    }
}
