use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::nav_service::{segment, Api};

#[derive(Deserialize)]
pub(super) struct RunList {
    pub runs: Vec<RunEntry>,
}

#[derive(Clone, Deserialize)]
pub(super) struct RunEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub preset: Option<String>,
    pub started: Option<String>,
    pub ended: Option<String>,
    pub duration: Option<f64>,
    pub length: Option<f64>,
    #[serde(default)]
    pub maps: Vec<String>,
    #[serde(default)]
    pub recording: bool,
    #[serde(default)]
    pub evaluable: bool,
    pub variant: Option<String>,
    pub nav: Option<NavMetrics>,
    pub ape_rmse: Option<f64>,
    pub rpe_rmse: Option<f64>,
    pub eval_error: Option<String>,
    pub algorithm: Option<String>,
    pub playback: Option<PlaybackMetrics>,
}

impl RunEntry {
    pub fn kind_name(&self) -> &str {
        match self.kind.as_str() {
            "mapping" => "Mapping",
            "navigation" => "Navigation",
            "playback" => "Playback",
            other => other,
        }
    }

    pub fn can_evaluate(&self) -> bool {
        !self.recording
            && self.kind != "navigation"
            && (self.evaluable
                || self
                    .playback
                    .as_ref()
                    .is_some_and(|p| p.gt_kind.as_deref() == Some("ref")))
    }

    pub fn can_export(&self) -> bool {
        !self.recording
            && (self.evaluable || self.playback.as_ref().is_some_and(|p| p.stats.is_some()))
    }
}

#[derive(Clone, Deserialize)]
pub(super) struct NavMetrics {
    pub localizer: Option<String>,
    pub goals: Option<u64>,
    pub finished: Option<u64>,
    pub succeeded: Option<u64>,
    pub success_rate: Option<f64>,
    pub mean_goal_error_m: Option<f64>,
    pub amcl_rmse_m: Option<f64>,
    pub recoveries: Option<u64>,
    pub min_clearance_m: Option<f64>,
}

#[derive(Clone, Deserialize)]
pub(super) struct PlaybackMetrics {
    pub bag_name: Option<String>,
    pub gt_kind: Option<String>,
    pub ref_ape_rmse: Option<f64>,
    pub ref_error: Option<String>,
    pub stats: Option<PlaybackStats>,
}

#[derive(Clone, Deserialize)]
pub(super) struct PlaybackStats {
    pub poses: Option<u64>,
    pub z_max_abs: Option<f64>,
    pub start_end: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct RunDetail {
    #[serde(flatten)]
    pub entry: RunEntry,
    #[serde(rename = "eval")]
    pub evaluation: Option<RunEvaluation>,
    #[serde(rename = "ref_eval")]
    pub reference: Option<RunEvaluation>,
    pub amcl: Option<Amcl>,
    #[serde(default)]
    pub info: Value,
}

#[derive(Deserialize)]
pub(super) struct RunEvaluation {
    #[serde(default)]
    pub series: EvalSeries,
}

#[derive(Default, Deserialize)]
pub(super) struct EvalSeries {
    #[serde(default)]
    pub traj_est: Vec<[f32; 2]>,
    #[serde(default)]
    pub traj_gt: Vec<[f32; 2]>,
    pub ape: Option<(Vec<f32>, Vec<f32>)>,
    pub rpe: Option<(Vec<f32>, Vec<f32>)>,
}

#[derive(Deserialize)]
pub(super) struct Amcl {
    pub t: Vec<f32>,
    pub error: Vec<f32>,
}

#[derive(Default, Deserialize)]
pub(super) struct Trajectory {
    pub t: Vec<f32>,
    pub x: Vec<f32>,
    pub y: Vec<f32>,
    pub z: Vec<f32>,
    pub lag: Option<Lag>,
}

impl Trajectory {
    pub fn points(&self) -> Arc<[[f32; 3]]> {
        self.x
            .iter()
            .zip(&self.y)
            .zip(&self.z)
            .filter_map(|((&x, &y), &z)| {
                [x, y, z].iter().all(|v| v.is_finite()).then_some([x, y, z])
            })
            .collect()
    }
}

#[derive(Deserialize)]
pub(super) struct Lag {
    pub t: Vec<f32>,
    #[serde(rename = "lag")]
    pub seconds: Vec<f32>,
}

pub(super) struct HistoricalRun {
    pub detail: RunDetail,
    pub trajectory: Option<Trajectory>,
    pub trajectory_error: Option<String>,
}

pub(super) fn load_run(api: &Api, run: &RunEntry) -> Result<HistoricalRun, String> {
    let path = format!("/api/evaluation/runs/{}", segment(&run.id));
    let detail = api.get(&path)?;
    let (trajectory, trajectory_error) = if run.kind == "navigation" {
        (None, None)
    } else {
        match api.get(&format!("{path}/trajectory")) {
            Ok(trajectory) => (Some(trajectory), None),
            Err(error) if error.contains("run_not_evaluable") => (None, None),
            Err(error) => (None, Some(error)),
        }
    };
    Ok(HistoricalRun {
        detail,
        trajectory,
        trajectory_error,
    })
}

#[derive(Clone, Copy)]
pub(super) enum JobKind {
    Evaluate,
    Export,
}

impl JobKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Evaluate => "Evaluation",
            Self::Export => "Export",
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Job {
    pub id: String,
    pub state: String,
    pub phase: String,
    pub error: Option<Value>,
    pub result: Option<Value>,
}

pub(super) struct ExportResult {
    pub directory: String,
    pub files: usize,
}

impl ExportResult {
    pub fn from_result(value: Value) -> Result<Self, String> {
        let directory = value["dir"]
            .as_str()
            .ok_or("Export did not report its output directory")?;
        let files = value["files"].as_array().map_or(0, Vec::len);
        Ok(Self {
            directory: directory.to_owned(),
            files,
        })
    }
}

pub(super) fn evaluate(api: &Api, id: &str, retry: bool) -> Result<Job, String> {
    api.post(
        &format!("/api/evaluation/runs/{}/evaluate", segment(id)),
        &[
            ("background", "true"),
            ("force", if retry { "true" } else { "false" }),
        ],
        None,
    )
}

pub(super) fn export(api: &Api, id: &str) -> Result<Job, String> {
    api.post(
        "/api/evaluation/export",
        &[("background", "true")],
        Some(&json!({"ids": [id]})),
    )
}

pub(super) fn poll_job(api: &Api, id: &str) -> Result<Job, String> {
    api.get(&format!("/api/tasks/{}", segment(id)))
}

pub(super) fn job_error(error: Option<&Value>, state: &str) -> String {
    if let Some(reason) = error.and_then(|value| value["params"]["reason"].as_str()) {
        return reason.to_owned();
    }
    error
        .and_then(|value| value["code"].as_str())
        .unwrap_or(state)
        .replace('_', " ")
}

#[derive(Deserialize)]
pub(super) struct BatchOptions {
    pub presets: Vec<BatchChoice>,
    pub slam: Vec<BatchChoice>,
    pub max_runs: u32,
    pub speeds: Vec<f64>,
}

#[derive(Deserialize)]
pub(super) struct BatchChoice {
    pub name: String,
    pub label: Value,
}

impl BatchChoice {
    pub fn label(&self) -> String {
        self.label
            .as_str()
            .or_else(|| self.label["en"].as_str())
            .unwrap_or(&self.name)
            .to_owned()
    }
}

#[derive(Deserialize)]
pub(super) struct BatchStatus {
    pub id: Option<String>,
    pub state: String,
    pub preset: Option<String>,
    pub slam: Option<String>,
    pub n: Option<u32>,
    pub index: Option<u32>,
    pub phase: Option<String>,
    pub reason: Option<String>,
    pub summary: Option<BatchSummary>,
    #[serde(default)]
    pub runs: Vec<BatchRun>,
}

impl BatchStatus {
    pub fn running(&self) -> bool {
        self.state == "running"
    }
}

#[derive(Deserialize)]
pub(super) struct BatchSummary {
    pub runs: Option<u32>,
    pub succeeded: Option<u32>,
    pub ape_rmse: Option<BatchStatistics>,
}

#[derive(Deserialize)]
pub(super) struct BatchStatistics {
    pub mean: f64,
    pub std: f64,
}

#[derive(Deserialize)]
pub(super) struct BatchRun {
    pub run_id: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct BatchHistory {
    pub id: String,
    pub state: String,
    pub created: Option<String>,
}

pub(super) fn start_batch(
    api: &Api,
    preset: &str,
    slam: &str,
    n: u32,
    speed: f64,
    save_maps: bool,
) -> Result<BatchStatus, String> {
    api.post(
        "/api/batch/start",
        &[],
        Some(&json!({
            "preset": preset, "slam": slam, "n": n, "speed": speed, "save_maps": save_maps
        })),
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_reference_evaluation_and_keeps_reference_metrics_distinct() {
        let run: RunDetail = serde_json::from_value(serde_json::json!({
            "id": "play_1",
            "type": "playback",
            "evaluable": false,
            "playback": {"gt_kind": "ref", "ref_ape_rmse": 0.023},
            "ref_eval": {"series": {"ape": [[0, 1], [0.01, 0.05]]}}
        }))
        .unwrap();
        assert!(run.entry.can_evaluate());
        assert_eq!(run.entry.ape_rmse, None);
        assert_eq!(run.entry.playback.unwrap().ref_ape_rmse, Some(0.023));
        assert_eq!(
            run.reference.unwrap().series.ape.unwrap().1,
            vec![0.01, 0.05]
        );
    }

    #[test]
    fn builds_z_relative_trajectory_from_matching_finite_coordinates() {
        let values = Trajectory {
            x: vec![3.0, 4.0, 5.0],
            y: vec![7.0, f32::NAN, 9.0],
            z: vec![0.0, 1.0, 2.0],
            ..Default::default()
        };
        assert_eq!(&*values.points(), &[[3.0, 7.0, 0.0], [5.0, 9.0, 2.0]]);
    }
}
