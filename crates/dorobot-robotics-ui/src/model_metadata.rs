//! Model metadata, M5 registry lineage (`dorobot.model.registry_entry/v1`),
//! strict evidence-integrity evaluation status, C3 real-deployment gating,
//! and multi-model comparison / overlaid loss-curve rendering.

use crate::closed_loop::{
    is_valid_sha256_hex, ClosedLoopState, ComputeTier, EnvironmentMode, RobotProfileId,
    TierWeightPin,
};
use dorobot_studio_core::api::robotics::{JobOperation, JobRecord, ModelRecord, ResourceRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const MODEL_REGISTRY_SCHEMA_V1: &str = "dorobot.model.registry_entry/v1";

#[derive(Default)]
pub(crate) struct ModelMetadata {
    pub provider: Option<String>,
    pub diagnostic_only: Option<bool>,
    pub sampling_scope: Value,
    pub episode_ids: Vec<String>,
    pub chunk_size: Option<u64>,
    pub source_n_action_steps: Option<u64>,
}

impl ModelMetadata {
    pub fn from_record(model: &ModelRecord) -> Self {
        let provenance = &model.provenance;
        let sampling_scope = provenance["sampling_scope"].clone();
        Self {
            provider: provenance["provider"].as_str().map(str::to_owned),
            diagnostic_only: provenance["diagnostic_only"].as_bool(),
            episode_ids: sampling_scope["episode_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            sampling_scope,
            chunk_size: provenance["execution"]["chunk_size"].as_u64(),
            source_n_action_steps: provenance["execution"]["source_n_action_steps"].as_u64(),
        }
    }

    pub fn fixed_example_available(&self) -> bool {
        self.diagnostic_only == Some(true)
            && self.episode_ids.len() == 1
            && self.chunk_size.is_some_and(|size| size > 0)
            && self.source_n_action_steps.is_some_and(|steps| {
                steps > 0 && self.chunk_size.is_some_and(|chunk| steps <= chunk)
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetLineage {
    #[serde(default)]
    pub release_id: String,
    #[serde(default)]
    pub dataset_release_sha256: String,
    #[serde(default)]
    pub curation_overlay_sha256: String,
    #[serde(default)]
    pub enabled_episodes: u64,
    #[serde(default)]
    pub effective_frames: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ComputeLineage {
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub node_display: String,
    #[serde(default)]
    pub gpu_name: String,
    #[serde(default)]
    pub duration_s: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionHyperparams {
    #[serde(default)]
    pub chunk_size: Option<u64>,
    #[serde(default)]
    pub source_n_action_steps: Option<u64>,
    #[serde(default)]
    pub epochs: Option<u64>,
    #[serde(default)]
    pub completed_steps: Option<u64>,
    #[serde(default)]
    pub batch_size: Option<u64>,
    #[serde(default)]
    pub seed: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SimEvalSummary {
    #[serde(default)]
    pub tested_episodes: u32,
    #[serde(default)]
    pub observed_pass_count: u32,
    #[serde(default)]
    pub mean_completion_sim_s: Option<f64>,
    #[serde(default)]
    pub max_penetration_mm: Option<f64>,
    #[serde(default)]
    pub last_eval_job_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrainingMetricsSummary {
    #[serde(default)]
    pub initial_loss: Option<f64>,
    #[serde(default)]
    pub final_loss: Option<f64>,
    #[serde(default)]
    pub min_loss: Option<f64>,
    #[serde(default)]
    pub loss_sparkline: Vec<f64>,
    #[serde(default)]
    pub sim_eval: Option<SimEvalSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelEvalStatus {
    #[default]
    Unassessed,
    MeasuredPass {
        passed: u32,
        total: u32,
    },
    MeasuredFail {
        passed: u32,
        total: u32,
    },
}

impl ModelEvalStatus {
    pub fn badge_label(&self, en: bool) -> String {
        match self {
            Self::Unassessed => {
                if en {
                    "Unassessed".into()
                } else {
                    "质量待测试 (Unassessed)".into()
                }
            }
            Self::MeasuredPass { passed, total } => {
                if en {
                    format!("Sim {passed}/{total} pass")
                } else {
                    format!("Sim实测 {passed}/{total} 通过")
                }
            }
            Self::MeasuredFail { passed, total } => {
                if en {
                    format!("Sim {passed}/{total} unmet")
                } else {
                    format!("Sim实测 {passed}/{total} 未达标")
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRegistryEntry {
    pub reference: ResourceRef,
    pub name: String,
    pub path: PathBuf,
    pub provider: String,
    pub diagnostic_only: bool,
    pub task_ref: String,
    pub profile_id: String,
    pub environment_provenance: EnvironmentMode,
    pub dataset_lineage: DatasetLineage,
    pub compute_lineage: ComputeLineage,
    pub execution: ExecutionHyperparams,
    pub metrics: TrainingMetricsSummary,
    pub checkpoint_sha256: String,
    pub eval_status: ModelEvalStatus,
    pub tier_pins: Vec<TierWeightPin>,
    pub c3_signed_tiers: Vec<ComputeTier>,
}

fn finite_opt(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|f| f.is_finite())
}

fn parse_env_mode(raw: Option<&str>) -> EnvironmentMode {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("real") => EnvironmentMode::Real,
        _ => EnvironmentMode::Sim,
    }
}

fn parse_task_ref(raw: &str) -> Option<ResourceRef> {
    let trimmed = raw.trim();
    let (id, ver_s) = trimmed.rsplit_once('@')?;
    let version = ver_s.parse::<u64>().ok()?;
    if id.is_empty() || version == 0 {
        return None;
    }
    Some(ResourceRef {
        id: id.to_string(),
        version,
    })
}

pub(crate) fn extract_task_ref_from_entry(entry: &ModelRegistryEntry) -> Option<ResourceRef> {
    parse_task_ref(&entry.task_ref)
}

impl ModelRegistryEntry {
    /// Build a registry view from a `ModelRecord` without inferring quality from training loss.
    pub fn from_record(
        record: &ModelRecord,
        closed_loop: &ClosedLoopState,
        jobs: &BTreeMap<String, JobRecord>,
    ) -> Self {
        let p = &record.provenance;
        let provider = p
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("unknown")
            .to_string();
        let diagnostic_only = p
            .get("diagnostic_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let task_ref = p
            .get("task_ref")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let profile_id = p
            .get("profile_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(record.contract.robot_profile.as_str())
            .trim()
            .to_string();
        let environment_provenance =
            parse_env_mode(p.get("environment_provenance").and_then(Value::as_str));

        let dataset_lineage = p
            .get("dataset_lineage")
            .and_then(|v| serde_json::from_value::<DatasetLineage>(v.clone()).ok())
            .unwrap_or_default();
        let compute_lineage = p
            .get("compute_lineage")
            .and_then(|v| serde_json::from_value::<ComputeLineage>(v.clone()).ok())
            .unwrap_or_default();
        let execution = p
            .get("execution")
            .and_then(|v| serde_json::from_value::<ExecutionHyperparams>(v.clone()).ok())
            .unwrap_or_default();

        let metrics_val = p.get("metrics");
        let sim_eval = metrics_val
            .and_then(|m| m.get("sim_eval"))
            .and_then(|v| serde_json::from_value::<SimEvalSummary>(v.clone()).ok())
            .filter(|se| se.tested_episodes > 0);
        let loss_sparkline = metrics_val
            .and_then(|m| m.get("loss_sparkline"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_f64)
                    .filter(|f| f.is_finite())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let metrics = TrainingMetricsSummary {
            initial_loss: finite_opt(metrics_val.and_then(|m| m.get("initial_loss"))),
            final_loss: finite_opt(metrics_val.and_then(|m| m.get("final_loss"))),
            min_loss: finite_opt(metrics_val.and_then(|m| m.get("min_loss"))),
            loss_sparkline,
            sim_eval: sim_eval.clone(),
        };

        let checkpoint_sha256 = p
            .get("checkpoint_sha256")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();

        // Evidence integrity: untested models MUST stay Unassessed regardless of final_loss.
        let eval_status = if let Some(se) = sim_eval {
            if se.observed_pass_count >= se.tested_episodes && se.tested_episodes > 0 {
                ModelEvalStatus::MeasuredPass {
                    passed: se.observed_pass_count.min(se.tested_episodes),
                    total: se.tested_episodes,
                }
            } else {
                ModelEvalStatus::MeasuredFail {
                    passed: se.observed_pass_count.min(se.tested_episodes),
                    total: se.tested_episodes,
                }
            }
        } else {
            let mut total = 0u32;
            let mut passed = 0u32;
            for job in jobs.values() {
                if job.request.operation == JobOperation::TestModel
                    && job.request.model.as_ref() == Some(&record.meta.reference)
                {
                    if let Some(ok) = job.success {
                        total = total.saturating_add(1);
                        if ok {
                            passed = passed.saturating_add(1);
                        }
                    }
                }
            }
            if total == 0 {
                ModelEvalStatus::Unassessed
            } else if passed == total {
                ModelEvalStatus::MeasuredPass { passed, total }
            } else {
                ModelEvalStatus::MeasuredFail { passed, total }
            }
        };

        let tier_pins: Vec<TierWeightPin> = if is_valid_sha256_hex(&checkpoint_sha256) {
            closed_loop
                .tier_pins
                .iter()
                .filter(|pin| pin.weights_sha256.eq_ignore_ascii_case(&checkpoint_sha256))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        let mut c3_signed_tiers = Vec::new();
        for pin in &tier_pins {
            if closed_loop.has_valid_sign_off(pin) && !c3_signed_tiers.contains(&pin.tier) {
                c3_signed_tiers.push(pin.tier);
            }
        }

        Self {
            reference: record.meta.reference.clone(),
            name: record.meta.name.clone(),
            path: record.path.clone(),
            provider,
            diagnostic_only,
            task_ref,
            profile_id,
            environment_provenance,
            dataset_lineage,
            compute_lineage,
            execution,
            metrics,
            checkpoint_sha256,
            eval_status,
            tier_pins,
            c3_signed_tiers,
        }
    }
}

fn profiles_match(a: &str, b: &str) -> bool {
    match (
        RobotProfileId::from_profile_id(a),
        RobotProfileId::from_profile_id(b),
    ) {
        (Some(pa), Some(pb)) => pa == pb,
        _ => a.trim() == b.trim() && !a.trim().is_empty(),
    }
}

/// Fail-closed gate for `EnvironmentMode::Real` deployment of a registered model.
///
/// Rejects missing pins, invalid digests, `checkpoint_sim_only` pins, forged
/// `artifact_sha256 == checkpoint_sha256`, and unsigned `Sim` provenance.
pub fn check_model_real_deploy_gate(
    record: &ModelRecord,
    closed_loop: &ClosedLoopState,
    target_tier: ComputeTier,
    expected_profile_id: &str,
) -> Result<TierWeightPin, String> {
    let ckpt_sha = record
        .provenance
        .get("checkpoint_sha256")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !is_valid_sha256_hex(&ckpt_sha) {
        return Err(format!(
            "Model {} missing valid 64-char checkpoint_sha256",
            record.meta.reference.key()
        ));
    }

    let matching: Vec<&TierWeightPin> = closed_loop
        .tier_pins
        .iter()
        .filter(|pin| {
            pin.tier == target_tier
                && pin.weights_sha256.eq_ignore_ascii_case(&ckpt_sha)
                && profiles_match(&pin.profile_id, expected_profile_id)
        })
        .collect();
    if matching.is_empty() {
        return Err(format!(
            "Model {} has no TierWeightPin for tier {} and profile {}",
            record.meta.reference.key(),
            target_tier.id(),
            expected_profile_id
        ));
    }

    let mut last_err = String::new();
    for pin in matching {
        if !is_valid_sha256_hex(&pin.release_sha256) {
            last_err = "TierWeightPin release_sha256 is invalid".into();
            continue;
        }
        if !is_valid_sha256_hex(&pin.artifact_sha256) {
            last_err = "TierWeightPin artifact_sha256 is invalid".into();
            continue;
        }
        if pin.artifact_kind.trim().eq_ignore_ascii_case("checkpoint_sim_only") {
            last_err = "checkpoint_sim_only artifact cannot deploy to real hardware".into();
            continue;
        }
        if pin.artifact_sha256.eq_ignore_ascii_case(&ckpt_sha)
            || pin.artifact_sha256.eq_ignore_ascii_case(&pin.weights_sha256)
        {
            last_err = format!(
                "Forged deployment artifact_sha256 matches PyTorch checkpoint_sha256 for tier {}",
                target_tier.id()
            );
            continue;
        }
        if pin.provenance == EnvironmentMode::Sim && !closed_loop.has_valid_sign_off(pin) {
            last_err = format!(
                "Sim-trained model {} lacks valid C3 Sim->Real sign-off for tier {}",
                record.meta.reference.key(),
                target_tier.id()
            );
            continue;
        }
        return Ok(pin.clone());
    }
    Err(last_err)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelFilterQuery {
    pub search: String,
    pub task_filter: Option<String>,
    pub profile_filter: Option<String>,
    pub provider_filter: Option<String>,
    pub c3_only: bool,
}

pub fn filter_model_entries<'a>(
    entries: &'a [ModelRegistryEntry],
    query: &ModelFilterQuery,
) -> Vec<&'a ModelRegistryEntry> {
    let q = query.search.trim().to_ascii_lowercase();
    entries
        .iter()
        .filter(|e| {
            if query.c3_only && e.c3_signed_tiers.is_empty() {
                return false;
            }
            if let Some(tf) = query.task_filter.as_deref().filter(|s| !s.trim().is_empty()) {
                if !e.task_ref.eq_ignore_ascii_case(tf.trim()) {
                    return false;
                }
            }
            if let Some(pf) = query
                .profile_filter
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                if !profiles_match(&e.profile_id, pf) {
                    return false;
                }
            }
            if let Some(arch) = query
                .provider_filter
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                if !e.provider.eq_ignore_ascii_case(arch.trim()) {
                    return false;
                }
            }
            if !q.is_empty() {
                let hay = format!(
                    "{} {} {} {} {} {} {}",
                    e.name,
                    e.reference.key(),
                    e.task_ref,
                    e.profile_id,
                    e.provider,
                    e.checkpoint_sha256,
                    e.dataset_lineage.dataset_release_sha256,
                )
                .to_ascii_lowercase();
                if !hay.contains(&q) {
                    return false;
                }
            }
            true
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelComparisonRow {
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub values: Vec<String>,
    pub differs: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelComparisonTable {
    pub model_keys: Vec<String>,
    pub rows: Vec<ModelComparisonRow>,
}

fn short_sha(s: &str) -> String {
    if s.len() >= 16 {
        format!("{}...{}", &s[..8], &s[s.len() - 6..])
    } else if s.is_empty() {
        "—".into()
    } else {
        s.to_string()
    }
}

fn fmt_opt_f64(v: Option<f64>, prec: usize) -> String {
    v.filter(|f| f.is_finite())
        .map(|f| format!("{f:.prec$}"))
        .unwrap_or_else(|| "—".into())
}

fn fmt_opt_u64(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "—".into())
}

fn push_cmp_row(
    rows: &mut Vec<ModelComparisonRow>,
    label_zh: &'static str,
    label_en: &'static str,
    values: Vec<String>,
) {
    let differs = values
        .first()
        .is_some_and(|first| values.iter().any(|v| v != first));
    rows.push(ModelComparisonRow {
        label_zh,
        label_en,
        values,
        differs,
    });
}

pub fn compare_model_entries(
    entries: &[&ModelRegistryEntry],
) -> Result<ModelComparisonTable, String> {
    if !(2..=3).contains(&entries.len()) {
        return Err("Select 2 to 3 models to compare".into());
    }
    let model_keys = entries.iter().map(|e| e.reference.key()).collect();
    let mut rows = Vec::new();
    push_cmp_row(
        &mut rows,
        "任务来源",
        "Task",
        entries
            .iter()
            .map(|e| {
                if e.task_ref.is_empty() {
                    "—".into()
                } else {
                    e.task_ref.clone()
                }
            })
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "机器人本体",
        "Profile",
        entries.iter().map(|e| e.profile_id.clone()).collect(),
    );
    push_cmp_row(
        &mut rows,
        "来源环境",
        "Provenance",
        entries
            .iter()
            .map(|e| e.environment_provenance.label().into())
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "架构",
        "Architecture",
        entries.iter().map(|e| e.provider.clone()).collect(),
    );
    push_cmp_row(
        &mut rows,
        "发布集 SHA",
        "Release SHA",
        entries
            .iter()
            .map(|e| short_sha(&e.dataset_lineage.dataset_release_sha256))
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "启用条 / 有效帧",
        "Episodes / Frames",
        entries
            .iter()
            .map(|e| {
                format!(
                    "{} / {}",
                    e.dataset_lineage.enabled_episodes, e.dataset_lineage.effective_frames
                )
            })
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "Chunk / Steps",
        "Chunk / Steps",
        entries
            .iter()
            .map(|e| {
                format!(
                    "{} / {}",
                    fmt_opt_u64(e.execution.chunk_size),
                    fmt_opt_u64(e.execution.source_n_action_steps)
                )
            })
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "Epochs / Batch / Seed",
        "Epochs / Batch / Seed",
        entries
            .iter()
            .map(|e| {
                format!(
                    "{} / {} / {}",
                    fmt_opt_u64(e.execution.epochs),
                    fmt_opt_u64(e.execution.batch_size),
                    fmt_opt_u64(e.execution.seed)
                )
            })
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "算力节点 / 耗时",
        "Compute Node / Time",
        entries
            .iter()
            .map(|e| {
                format!(
                    "{} ({:.1}s)",
                    if e.compute_lineage.node_display.is_empty() {
                        &e.compute_lineage.node_id
                    } else {
                        &e.compute_lineage.node_display
                    },
                    if e.compute_lineage.duration_s.is_finite() {
                        e.compute_lineage.duration_s
                    } else {
                        0.0
                    }
                )
            })
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "初始 / 最终 / 最小 Loss",
        "Init / Final / Min Loss",
        entries
            .iter()
            .map(|e| {
                format!(
                    "{} / {} / {}",
                    fmt_opt_f64(e.metrics.initial_loss, 4),
                    fmt_opt_f64(e.metrics.final_loss, 4),
                    fmt_opt_f64(e.metrics.min_loss, 4)
                )
            })
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "仿真评测状态",
        "Eval Status",
        entries.iter().map(|e| e.eval_status.badge_label(false)).collect(),
    );
    push_cmp_row(
        &mut rows,
        "C3 签核 Tier",
        "C3 Signed Tiers",
        entries
            .iter()
            .map(|e| {
                if e.c3_signed_tiers.is_empty() {
                    "—".into()
                } else {
                    e.c3_signed_tiers
                        .iter()
                        .map(|t| t.id())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            })
            .collect(),
    );
    push_cmp_row(
        &mut rows,
        "权重 SHA",
        "Checkpoint SHA",
        entries
            .iter()
            .map(|e| short_sha(&e.checkpoint_sha256))
            .collect(),
    );
    Ok(ModelComparisonTable { model_keys, rows })
}

fn set_px(buf: &mut [u8], w: usize, h: usize, x: isize, y: isize, rgb: [u8; 3]) {
    if x < 0 || y < 0 || (x as usize) >= w || (y as usize) >= h {
        return;
    }
    let idx = (y as usize * w + x as usize) * 3;
    if idx + 2 < buf.len() {
        buf[idx] = rgb[0];
        buf[idx + 1] = rgb[1];
        buf[idx + 2] = rgb[2];
    }
}

fn draw_line(
    buf: &mut [u8],
    w: usize,
    h: usize,
    x0: isize,
    y0: isize,
    x1: isize,
    y1: isize,
    rgb: [u8; 3],
) {
    let mut x = x0;
    let mut y = y0;
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        set_px(buf, w, h, x, y, rgb);
        set_px(buf, w, h, x, y + 1, rgb);
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

/// Pure-Rust RGB8 overlaid loss comparison chart (up to 3 models, finite-guarded).
pub fn render_loss_comparison_rgb8(
    entries: &[&ModelRegistryEntry],
    width: usize,
    height: usize,
) -> Vec<u8> {
    let w = width.max(64);
    let h = height.max(32);
    let bg = [18u8, 24u8, 34u8];
    let grid = [42u8, 52u8, 68u8];
    let palette: [[u8; 3]; 3] = [[74, 168, 255], [255, 196, 61], [68, 214, 152]];
    let mut buf = vec![0u8; w * h * 3];
    for px in buf.chunks_exact_mut(3) {
        px.copy_from_slice(&bg);
    }
    let pad_l = 12usize;
    let pad_r = 12usize;
    let pad_t = 10usize;
    let pad_b = 12usize;
    let plot_w = w.saturating_sub(pad_l + pad_r).max(1);
    let plot_h = h.saturating_sub(pad_t + pad_b).max(1);

    for i in 0..=4 {
        let gy = (pad_t + plot_h * i / 4) as isize;
        for x in pad_l..(pad_l + plot_w) {
            set_px(&mut buf, w, h, x as isize, gy, grid);
        }
    }
    for i in 0..=4 {
        let gx = (pad_l + plot_w * i / 4) as isize;
        for y in pad_t..(pad_t + plot_h) {
            set_px(&mut buf, w, h, gx, y as isize, grid);
        }
    }

    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let mut max_len = 0usize;
    for entry in entries.iter().take(3) {
        let vals: Vec<f64> = entry
            .metrics
            .loss_sparkline
            .iter()
            .copied()
            .filter(|v| v.is_finite())
            .collect();
        max_len = max_len.max(vals.len());
        for v in vals {
            min_v = min_v.min(v);
            max_v = max_v.max(v);
        }
    }
    if !min_v.is_finite() || !max_v.is_finite() || max_len == 0 {
        return buf;
    }
    let span = (max_v - min_v).max(1e-6);

    for (series_idx, entry) in entries.iter().take(3).enumerate() {
        let vals: Vec<f64> = entry
            .metrics
            .loss_sparkline
            .iter()
            .copied()
            .filter(|v| v.is_finite())
            .collect();
        if vals.is_empty() {
            continue;
        }
        let color = palette[series_idx % palette.len()];
        let denom = vals.len().saturating_sub(1).max(1) as f64;
        if vals.len() == 1 {
            let y = pad_t + (((max_v - vals[0]) / span) * plot_h as f64).round() as usize;
            let y = y.clamp(pad_t, pad_t + plot_h);
            draw_line(
                &mut buf,
                w,
                h,
                pad_l as isize,
                y as isize,
                (pad_l + plot_w) as isize,
                y as isize,
                color,
            );
            continue;
        }
        for i in 0..vals.len() - 1 {
            let x0 = pad_l + ((i as f64 / denom) * plot_w as f64).round() as usize;
            let x1 = pad_l + (((i + 1) as f64 / denom) * plot_w as f64).round() as usize;
            let y0 = pad_t + (((max_v - vals[i]) / span) * plot_h as f64).round() as usize;
            let y1 = pad_t + (((max_v - vals[i + 1]) / span) * plot_h as f64).round() as usize;
            draw_line(
                &mut buf,
                w,
                h,
                x0 as isize,
                y0.clamp(pad_t, pad_t + plot_h) as isize,
                x1 as isize,
                y1.clamp(pad_t, pad_t + plot_h) as isize,
                color,
            );
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::closed_loop::C3SignOffRecord;
    use crate::presets::{contract, ExampleProfile};
    use dorobot_studio_core::api::robotics::ResourceMeta;
    use serde_json::json;

    fn sample_model(
        id: &str,
        version: u64,
        ckpt_sha: &str,
        rel_sha: &str,
        final_loss: f64,
        spark: Vec<f64>,
        sim_eval: Option<Value>,
        eps: u64,
    ) -> ModelRecord {
        let mut metrics = json!({
            "initial_loss": spark.first().copied().unwrap_or(0.5),
            "final_loss": final_loss,
            "min_loss": final_loss,
            "loss_sparkline": spark,
        });
        if let Some(se) = sim_eval {
            metrics["sim_eval"] = se;
        }
        let mut c = contract(ExampleProfile::Woodblock);
        c.robot_profile = "unitree_g1_23dof_dex1".into();
        ModelRecord {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: id.into(),
                    version,
                },
                name: format!("Model {id}"),
                description: String::new(),
            },
            contract: c,
            path: PathBuf::from(format!("/tmp/{id}-v{version}")),
            source_job: Some(format!("job-{id}-{version}")),
            training_step: Some(1000),
            provenance: json!({
                "schema_version": MODEL_REGISTRY_SCHEMA_V1,
                "provider": "act",
                "diagnostic_only": false,
                "task_ref": "g1-pick@1",
                "profile_id": "unitree_g1_23dof_dex1",
                "environment_provenance": "sim",
                "dataset_lineage": {
                    "release_id": format!("rel-{id}-{version}"),
                    "dataset_release_sha256": rel_sha,
                    "curation_overlay_sha256": "c".repeat(64),
                    "enabled_episodes": eps,
                    "effective_frames": eps * 100
                },
                "compute_lineage": {
                    "job_id": format!("train-{id}-{version}"),
                    "node_id": "node-5090",
                    "node_display": "Lab 5090",
                    "gpu_name": "RTX 5090",
                    "duration_s": 12.5
                },
                "execution": {
                    "chunk_size": 10,
                    "source_n_action_steps": 5,
                    "epochs": 20,
                    "completed_steps": 1000,
                    "batch_size": 8,
                    "seed": 1
                },
                "metrics": metrics,
                "checkpoint_sha256": ckpt_sha,
            }),
        }
    }

    #[test]
    fn p2_1_untested_low_loss_model_stays_unassessed_and_real_gate_blocks_unsigned_or_forged_sha() {
        let ckpt = "1".repeat(64);
        let rel = "2".repeat(64);
        let om = "3".repeat(64);
        let m = sample_model(
            "act-lowloss",
            1,
            &ckpt,
            &rel,
            0.001,
            vec![0.5, 0.1, 0.001],
            None,
            10,
        );
        let mut cl = ClosedLoopState::default();
        let entry = ModelRegistryEntry::from_record(&m, &cl, &BTreeMap::new());
        assert_eq!(entry.eval_status, ModelEvalStatus::Unassessed);
        assert!(entry.eval_status.badge_label(false).contains("质量待测试"));
        assert!(entry.eval_status.badge_label(true).contains("Unassessed"));

        // Unsigned Sim provenance fails closed.
        cl.tier_pins.push(TierWeightPin {
            tier: ComputeTier::Edge310P,
            target_soc: "Ascend310P".into(),
            profile_id: "unitree_g1_23dof_dex1".into(),
            release_sha256: rel.clone(),
            weights_sha256: ckpt.clone(),
            artifact_kind: "om".into(),
            artifact_sha256: om.clone(),
            provenance: EnvironmentMode::Sim,
            sim_to_real_signed_off: false,
        });
        let err_unsigned =
            check_model_real_deploy_gate(&m, &cl, ComputeTier::Edge310P, "unitree_g1_23dof_dex1")
                .unwrap_err();
        assert!(err_unsigned.contains("C3"), "unexpected err: {err_unsigned}");

        // Forged artifact_sha256 == checkpoint_sha256 fails closed even if signed.
        let mut cl_forged = ClosedLoopState::default();
        cl_forged.tier_pins.push(TierWeightPin {
            tier: ComputeTier::Edge310P,
            target_soc: "Ascend310P".into(),
            profile_id: "unitree_g1_23dof_dex1".into(),
            release_sha256: rel.clone(),
            weights_sha256: ckpt.clone(),
            artifact_kind: "om".into(),
            artifact_sha256: ckpt.clone(),
            provenance: EnvironmentMode::Sim,
            sim_to_real_signed_off: true,
        });
        cl_forged.c3_sign_offs.push(C3SignOffRecord {
            release_sha256: rel.clone(),
            checkpoint_sha256: ckpt.clone(),
            artifact_sha256: ckpt.clone(),
            profile_id: "unitree_g1_23dof_dex1".into(),
            tier: ComputeTier::Edge310P,
            target_soc: "Ascend310P".into(),
            signer: "glight2000".into(),
            evidence_note: "forged test".into(),
            signed_at_utc: "2026-12-23T00:00:00Z".into(),
        });
        let err_forged = check_model_real_deploy_gate(
            &m,
            &cl_forged,
            ComputeTier::Edge310P,
            "unitree_g1_23dof_dex1",
        )
        .unwrap_err();
        assert!(err_forged.contains("Forged"), "unexpected err: {err_forged}");

        // Distinct .om artifact SHA with valid C3 sign-off passes.
        cl.c3_sign_offs.push(C3SignOffRecord {
            release_sha256: rel,
            checkpoint_sha256: ckpt,
            artifact_sha256: om.clone(),
            profile_id: "unitree_g1_23dof_dex1".into(),
            tier: ComputeTier::Edge310P,
            target_soc: "Ascend310P".into(),
            signer: "glight2000".into(),
            evidence_note: "20 bench runs ok".into(),
            signed_at_utc: "2026-12-23T00:00:00Z".into(),
        });
        let ok_pin =
            check_model_real_deploy_gate(&m, &cl, ComputeTier::Edge310P, "unitree_g1_23dof_dex1")
                .unwrap();
        assert_eq!(ok_pin.artifact_sha256, om);
    }

    #[test]
    fn p2_1_compare_two_to_three_models_highlights_diffs_and_renders_curve() {
        let cl = ClosedLoopState::default();
        let m1 = sample_model(
            "act-g1",
            1,
            &"a".repeat(64),
            &"4".repeat(64),
            0.064,
            vec![0.7, 0.25, 0.064],
            Some(json!({"tested_episodes": 10, "observed_pass_count": 5})),
            38,
        );
        let m2 = sample_model(
            "act-g1",
            2,
            &"b".repeat(64),
            &"5".repeat(64),
            0.029,
            vec![0.68, 0.14, 0.029],
            Some(json!({"tested_episodes": 10, "observed_pass_count": 9})),
            34,
        );
        let e1 = ModelRegistryEntry::from_record(&m1, &cl, &BTreeMap::new());
        let e2 = ModelRegistryEntry::from_record(&m2, &cl, &BTreeMap::new());
        let table = compare_model_entries(&[&e1, &e2]).unwrap();
        assert_eq!(table.model_keys, vec!["act-g1@1", "act-g1@2"]);
        let rel_row = table.rows.iter().find(|r| r.label_en == "Release SHA").unwrap();
        assert!(rel_row.differs);
        let arch_row = table.rows.iter().find(|r| r.label_en == "Architecture").unwrap();
        assert!(!arch_row.differs);
        let eval_row = table.rows.iter().find(|r| r.label_en == "Eval Status").unwrap();
        assert!(eval_row.differs);

        let rgb = render_loss_comparison_rgb8(&[&e1, &e2], 240, 80);
        assert_eq!(rgb.len(), 240 * 80 * 3);
        let bg = [18u8, 24u8, 34u8];
        let grid = [42u8, 52u8, 68u8];
        let non_bg_pixels = rgb
            .chunks_exact(3)
            .filter(|px| *px != bg && *px != grid)
            .count();
        assert!(non_bg_pixels > 20, "expected plotted curve pixels, got {non_bg_pixels}");

        assert!(compare_model_entries(&[&e1]).is_err());
    }
}
