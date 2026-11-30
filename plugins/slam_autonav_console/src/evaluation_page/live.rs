use std::time::{Duration, Instant};

use super::*;
use crate::autonav::{Api, Task};
use service::{HistoricalRun, Job, JobKind, RunEntry, RunList};

const POLL_INTERVAL: Duration = Duration::from_millis(650);
const OFFLINE_STATUS: &str =
    "Run history, experiments, and exports require the evaluation backend.";

enum Reply {
    Catalogue(RunList),
    Run(Box<HistoricalRun>),
    Job(JobKind, Job),
}

#[derive(Default)]
pub(super) struct LiveEvaluation {
    attachment_id: Option<u64>,
    runs: Vec<RunEntry>,
    filtered: Vec<usize>,
    selected: Option<String>,
    run: Option<Box<HistoricalRun>>,
    task: Task<Reply>,
    active_job: Option<(JobKind, String)>,
    next_poll: Option<Instant>,
    message: String,
    plots: Vec<plot::Plot>,
    plot_index: usize,
    refresh_on_resume: bool,
    pub(super) batch: super::batch::Batch,
    nav_batch: super::navigation_batch::NavBatch,
}

impl LiveEvaluation {
    pub(super) fn suspend(&mut self) {
        self.refresh_on_resume = self.attachment_id.is_some();
        self.nav_batch.suspend();
    }
}

impl EvaluationPage {
    pub(crate) fn sync_autonav(&mut self, cx: &mut Cx, api: Option<&Api>) {
        self.theme(cx);
        let attachment_id = api.map(Api::id);
        if self.service.attachment_id != attachment_id {
            self.service = LiveEvaluation {
                attachment_id,
                ..LiveEvaluation::default()
            };
            self.displayed = None;
            self.cloud.show(cx, CloudScene::default());
            self.cloud.suspend(cx);
            self.root
                .widget(cx, ids!(evaluation_cloud))
                .set_visible(cx, api.is_none());
            self.root.widget(cx, ids!(run_note)).set_visible(cx, true);
            self.root
                .widget(cx, ids!(refresh_runs))
                .set_visible(cx, api.is_some());
            if let Some(api) = api {
                self.load_run_catalogue(api, "Loading run history…");
            }
            self.render_historical(cx);
        }
        let Some(api) = api else { return };
        if let Some(reply) = self.service.task.poll() {
            self.receive_run_reply(cx, api, reply);
            self.render_historical(cx);
        }
        if self
            .service
            .next_poll
            .is_some_and(|next| Instant::now() >= next)
            && !self.service.task.busy()
        {
            self.poll_job(api);
        }
        self.service.batch.sync(cx, &self.root, api);
        self.service.nav_batch.sync(cx, &self.root, api);
        if !self.service.task.busy() {
            if let Some(id) = self
                .service
                .batch
                .take_open_run()
                .or_else(|| self.service.nav_batch.take_open_run())
            {
                self.filter = Filter::All;
                self.service.selected = Some(id);
                self.service.refresh_on_resume = false;
                self.load_run_catalogue(api, "Loading batch run…");
                self.render_historical(cx);
            } else if self.service.refresh_on_resume && self.service.active_job.is_none() {
                self.service.refresh_on_resume = false;
                self.load_run_catalogue(api, "Refreshing run history…");
                self.render_historical(cx);
            }
        }
    }

    pub(crate) fn autonav_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        api: Option<&Api>,
    ) -> bool {
        let Some(api) = api else {
            return false;
        };
        if self.service.attachment_id != Some(api.id()) {
            return false;
        }
        if self.root.button(cx, ids!(run_batch)).clicked(actions) {
            self.service.nav_batch.hide();
            self.service.batch.toggle(cx, &self.root, api);
            self.render_historical(cx);
            return true;
        }
        if self.root.button(cx, ids!(run_nav_batch)).clicked(actions) {
            self.service.batch.hide();
            self.service.nav_batch.toggle(cx, &self.root, api);
            self.render_historical(cx);
            return true;
        }
        if self
            .service
            .batch
            .handle_actions(cx, &self.root, actions, api)
            || self
                .service
                .nav_batch
                .handle_actions(cx, &self.root, actions, api)
        {
            self.render_historical(cx);
            return true;
        }
        if self.service.task.busy() {
            return false;
        }
        let clicked = |path| self.root.button(cx, path).clicked(actions);
        if let Some((_, filter)) = FILTERS.iter().find(|(path, _)| clicked(path)) {
            self.service.batch.hide();
            self.service.nav_batch.hide();
            self.filter = *filter;
            self.refilter_runs(cx, api, false);
        } else if clicked(ids!(refresh_runs)) {
            if self.service.active_job.is_some() {
                self.poll_job(api);
            } else {
                self.load_run_catalogue(api, "Refreshing run history…");
            }
        } else if let Some(index) = self
            .root
            .drop_down(cx, ids!(historical_runs))
            .selected(actions)
        {
            let Some(entry) = self
                .service
                .filtered
                .get(index)
                .and_then(|&i| self.service.runs.get(i))
            else {
                return false;
            };
            self.service.batch.hide();
            self.service.nav_batch.hide();
            if self.service.selected.as_deref() != Some(entry.id.as_str())
                || self.service.run.is_none()
            {
                self.service.selected = Some(entry.id.clone());
                self.load_selected_run(cx, api);
            }
        } else if let Some(index) = self.root.drop_down(cx, ids!(plot_picker)).selected(actions) {
            self.service.plot_index = index;
            self.render_plot(cx);
        } else if self.service.active_job.is_none()
            && !self.service.batch.visible()
            && !self.service.nav_batch.visible()
        {
            let Some(entry) = self.service.run.as_ref().map(|run| &run.detail.entry) else {
                return false;
            };
            if clicked(ids!(run_evo)) && entry.can_evaluate() {
                let id = entry.id.clone();
                let retry = entry.eval_error.is_some()
                    || entry
                        .playback
                        .as_ref()
                        .is_some_and(|pb| pb.ref_error.is_some());
                self.start_run_request(api, "Submitting evaluation…", move |api| {
                    service::evaluate(api, &id, retry).map(|job| Reply::Job(JobKind::Evaluate, job))
                });
            } else if clicked(ids!(export_run)) && entry.can_export() {
                let id = entry.id.clone();
                self.start_run_request(api, "Submitting export…", move |api| {
                    service::export(api, &id).map(|job| Reply::Job(JobKind::Export, job))
                });
            } else {
                return false;
            }
        } else {
            return false;
        }
        self.theme(cx);
        self.render_historical(cx);
        true
    }

    fn receive_run_reply(&mut self, cx: &mut Cx, api: &Api, result: Result<Reply, String>) {
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                if self.service.active_job.is_some()
                    && (error.starts_with("AutoNav connection:")
                        || error.starts_with("Reading AutoNav response:"))
                {
                    self.service.next_poll = Some(Instant::now() + POLL_INTERVAL);
                }
                self.service.message = error;
                return;
            }
        };
        match reply {
            Reply::Catalogue(catalogue) => {
                self.service.runs = catalogue.runs;
                self.refilter_runs(cx, api, true);
            }
            Reply::Run(run) => {
                if self.service.active_job.is_none() {
                    self.service.message = run.trajectory_error.clone().unwrap_or_default();
                }
                self.service.plots = plot::run_plots(&run);
                self.service.run = Some(run);
                self.render_run_details(cx);
                self.reset_plot_picker(cx);
            }
            Reply::Job(kind, job) => {
                if matches!(job.state.as_str(), "queued" | "running") {
                    self.service.message =
                        format!("{} · {}", kind.label(), job.phase.replace('_', " "));
                    self.service.active_job = Some((kind, job.id));
                    self.service.next_poll = Some(Instant::now() + POLL_INTERVAL);
                } else {
                    self.service.active_job = None;
                    self.service.next_poll = None;
                    if job.state == "succeeded" {
                        match kind {
                            JobKind::Evaluate => self.load_selected_run(cx, api),
                            JobKind::Export => {
                                self.service.message = match job
                                    .result
                                    .ok_or_else(|| "No result".to_owned())
                                    .and_then(service::ExportResult::from_result)
                                {
                                    Ok(export) => format!(
                                        "Exported {} files to {}",
                                        export.files, export.directory
                                    ),
                                    Err(error) => error,
                                };
                            }
                        }
                    } else {
                        self.service.message = format!(
                            "{} · {}",
                            kind.label(),
                            service::job_error(job.error.as_ref(), &job.state)
                        );
                    }
                }
            }
        }
    }

    fn load_run_catalogue(&mut self, api: &Api, message: &str) {
        self.start_run_request(api, message, |api| {
            api.get("/api/evaluation/runs").map(Reply::Catalogue)
        });
    }

    fn refilter_runs(&mut self, cx: &mut Cx, api: &Api, reload: bool) {
        let previous = self.service.selected.clone();
        self.service.filtered = self
            .service
            .runs
            .iter()
            .enumerate()
            .filter_map(|(index, run)| {
                let matches = match self.filter {
                    Filter::All => true,
                    Filter::Mapping => run.kind == "mapping",
                    Filter::Navigation => run.kind == "navigation",
                    Filter::Playback => run.kind == "playback",
                };
                matches.then_some(index)
            })
            .collect();
        let index = self
            .service
            .filtered
            .iter()
            .position(|&index| Some(self.service.runs[index].id.as_str()) == previous.as_deref())
            .unwrap_or(0);
        let picker = self.root.drop_down(cx, ids!(historical_runs));
        picker.set_labels(
            cx,
            self.service
                .filtered
                .iter()
                .map(|&index| {
                    let run = &self.service.runs[index];
                    format!("{} · {}", run.id, run.kind_name())
                })
                .collect(),
        );
        picker.set_selected_item(cx, index);
        self.service.selected = self
            .service
            .filtered
            .get(index)
            .map(|&i| self.service.runs[i].id.clone());
        if reload || self.service.selected != previous {
            self.load_selected_run(cx, api);
        }
    }

    fn load_selected_run(&mut self, cx: &mut Cx, api: &Api) {
        self.service.run = None;
        self.service.plots.clear();
        self.reset_plot_picker(cx);
        let run = self
            .service
            .runs
            .iter()
            .find(|run| Some(run.id.as_str()) == self.service.selected.as_deref())
            .cloned();
        if let Some(run) = run {
            self.start_run_request(api, "Loading run details…", move |api| {
                service::load_run(api, &run).map(Box::new).map(Reply::Run)
            });
        } else if self.service.active_job.is_none() {
            self.service.message.clear();
        }
    }

    fn poll_job(&mut self, api: &Api) {
        self.service.next_poll = None;
        if let Some((kind, id)) = self.service.active_job.clone() {
            let api = api.clone();
            self.service
                .task
                .spawn(move || service::poll_job(&api, &id).map(|job| Reply::Job(kind, job)));
        }
    }

    fn start_run_request(
        &mut self,
        api: &Api,
        message: &str,
        action: impl FnOnce(&Api) -> Result<Reply, String> + Send + 'static,
    ) {
        let api = api.clone();
        if self.service.task.spawn(move || action(&api)) && self.service.active_job.is_none() {
            self.service.message = message.to_owned();
        }
    }

    fn reset_plot_picker(&mut self, cx: &mut Cx) {
        self.service.plot_index = 0;
        let picker = self.root.drop_down(cx, ids!(plot_picker));
        picker.set_labels(
            cx,
            self.service
                .plots
                .iter()
                .map(|plot| plot.name.to_owned())
                .collect(),
        );
        picker.set_selected_item(cx, 0);
        self.render_plot(cx);
    }

    fn render_plot(&self, cx: &mut Cx) {
        let plot = self.service.plots.get(self.service.plot_index);
        for (path, visible) in [
            (ids!(plot_picker), plot.is_some()),
            (ids!(run_plot), plot.is_some()),
            (ids!(plot_caption), plot.is_some()),
            (ids!(empty_chart), plot.is_none()),
        ] {
            self.root.widget(cx, path).set_visible(cx, visible);
        }
        if let Some(plot) = plot {
            update_label(cx, &self.root, ids!(plot_caption), &plot.caption());
        }
        if let Some(mut widget) = self
            .root
            .widget(cx, ids!(run_plot))
            .borrow_mut::<EvaluationPlot>()
        {
            widget.show(cx, plot.cloned());
        }
    }

    fn render_historical(&self, cx: &mut Cx) {
        let live = &self.service;
        let online = live.attachment_id.is_some();
        let busy = live.task.busy();
        let mapping_batch = online && live.batch.visible();
        let nav_batch = online && live.nav_batch.visible();
        let batch = mapping_batch || nav_batch;
        let entry = live.run.as_ref().map(|run| &run.detail.entry);
        for (path, visible) in [
            (ids!(batch_panel), mapping_batch),
            (ids!(nav_batch_panel), nav_batch),
            (ids!(historical_panel), online),
            (ids!(evaluation_cloud), !online),
            (ids!(historical_runs), online && !live.filtered.is_empty()),
            (ids!(run_details), online && !batch && entry.is_some()),
            (ids!(no_details), online && !batch && entry.is_none()),
        ] {
            self.root.widget(cx, path).set_visible(cx, visible);
        }
        if online {
            self.root
                .widget(cx, ids!(replay_run))
                .set_visible(cx, false);
            self.root.widget(cx, ids!(nav_run)).set_visible(cx, false);
            self.root
                .widget(cx, ids!(empty_list))
                .set_visible(cx, !busy && live.filtered.is_empty());
            update_label(
                cx,
                &self.root,
                ids!(run_count),
                &format!(
                    "{} {}",
                    live.filtered.len(),
                    if live.filtered.len() == 1 {
                        "entry"
                    } else {
                        "entries"
                    }
                ),
            );
            let status = if !live.message.is_empty() {
                &live.message
            } else if let Some(entry) = entry {
                if entry.can_evaluate() || entry.can_export() {
                    "Actions apply to the selected run."
                } else {
                    "No evaluation or export is available for this run."
                }
            } else {
                "Select a run to evaluate or export."
            };
            update_label(cx, &self.root, ids!(tools_note), status);
            let details = if busy {
                "Loading run history or details…"
            } else if live.filtered.is_empty() {
                "No saved runs match this filter."
            } else {
                "Select a run to inspect its data."
            };
            update_label(cx, &self.root, ids!(no_details_note), details);
        } else {
            update_label(cx, &self.root, ids!(tools_note), OFFLINE_STATUS);
            self.root
                .button(cx, ids!(run_evo))
                .set_text(cx, "Evaluate with evo");
        }
        let can_run_job = online && !busy && !batch && live.active_job.is_none();
        for (path, enabled) in [
            (ids!(run_batch), online),
            (ids!(run_nav_batch), online),
            (ids!(refresh_runs), online && !busy),
            (
                ids!(run_evo),
                can_run_job && entry.is_some_and(RunEntry::can_evaluate),
            ),
            (
                ids!(export_run),
                can_run_job && entry.is_some_and(RunEntry::can_export),
            ),
        ] {
            self.root.button(cx, path).set_enabled(cx, enabled);
            self.root.widget(cx, path).set_disabled(cx, !enabled);
        }
        self.root
            .widget(cx, ids!(historical_runs))
            .set_disabled(cx, busy);
        self.root.button(cx, ids!(run_batch)).set_text(
            cx,
            if mapping_batch {
                "Back to run details"
            } else {
                "Mapping batch"
            },
        );
        self.root.button(cx, ids!(run_nav_batch)).set_text(
            cx,
            if nav_batch {
                "Back to run details"
            } else {
                "Navigation batch"
            },
        );
        self.root.redraw(cx);
    }

    fn render_run_details(&self, cx: &mut Cx) {
        let Some(run) = &self.service.run else { return };
        let entry = &run.detail.entry;
        update_label(cx, &self.root, ids!(run_name), &entry.id);
        let source: Vec<&str> = [
            Some(entry.kind_name()),
            entry.preset.as_deref(),
            entry.variant.as_deref(),
            entry.algorithm.as_deref(),
            entry
                .playback
                .as_ref()
                .and_then(|pb| pb.bag_name.as_deref()),
            entry.started.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        update_label(cx, &self.root, ids!(run_source), &source.join(" · "));

        let mut note = Vec::new();
        if entry.recording {
            note.push("Recording".into());
        }
        if !entry.maps.is_empty() {
            note.push(format!("Maps {}", entry.maps.join(", ")));
        }
        if let Some(ended) = &entry.ended {
            note.push(format!("Ended {ended}"));
        }
        if let Some(error) = entry
            .eval_error
            .as_ref()
            .or_else(|| entry.playback.as_ref().and_then(|pb| pb.ref_error.as_ref()))
        {
            note.push(error.clone());
        }
        if let Some(nav) = &entry.nav {
            if let Some(state) = run.detail.info["state"].as_str() {
                note.push(state.to_owned());
            }
            if let Some(localizer) = &nav.localizer {
                note.push(localizer.clone());
            }
            if let (Some(finished), Some(goals), Some(succeeded)) =
                (nav.finished, nav.goals, nav.succeeded)
            {
                note.push(format!(
                    "{finished}/{goals} goals finished, {succeeded} succeeded"
                ));
            }
            if let Some(recoveries) = nav.recoveries {
                note.push(format!("{recoveries} recoveries"));
            }
            if nav.amcl_rmse_m.is_some() {
                note.push(format!(
                    "AMCL RMSE {}",
                    format_number(nav.amcl_rmse_m, "m", 3)
                ));
            }
            if nav.min_clearance_m.is_some() {
                note.push(format!(
                    "Minimum clearance {}",
                    format_number(nav.min_clearance_m, "m", 2)
                ));
            }
            self.metrics(
                cx,
                [
                    (
                        "Goal success",
                        nav.success_rate
                            .map(|rate| format!("{:.1}%", rate * 100.0))
                            .unwrap_or_else(|| "—".into()),
                    ),
                    ("Path length", format_number(entry.length, "m", 2)),
                    (
                        "Mean goal error",
                        format_number(nav.mean_goal_error_m, "m", 3),
                    ),
                ],
            );
        } else {
            let reference = entry.playback.as_ref().and_then(|pb| pb.ref_ape_rmse);
            let (accuracy_title, accuracy) = if entry.ape_rmse.is_some() {
                ("APE RMSE", entry.ape_rmse)
            } else if reference.is_some() {
                ("Reference deviation RMSE", reference)
            } else {
                ("APE RMSE", None)
            };
            if let Some(error) = entry.rpe_rmse {
                note.push(format!("RPE RMSE {error:.3} m"));
            }
            if let Some(stats) = entry.playback.as_ref().and_then(|pb| pb.stats.as_ref()) {
                if let Some(poses) = stats.poses {
                    note.push(format!("{poses} trajectory poses"));
                }
                if let Some(z) = stats.z_max_abs {
                    note.push(format!("Max height change {z:.3} m"));
                }
                if let Some(drift) = stats.start_end {
                    note.push(format!("Start–end separation {drift:.3} m"));
                }
            }
            self.metrics(
                cx,
                [
                    ("Duration", format_number(entry.duration, "s", 1)),
                    ("Path length", format_number(entry.length, "m", 2)),
                    (accuracy_title, format_number(accuracy, "m", 3)),
                ],
            );
        }
        update_label(cx, &self.root, ids!(run_note), &note.join(" · "));
        self.root
            .widget(cx, ids!(run_note))
            .set_visible(cx, !note.is_empty());
        self.root.button(cx, ids!(run_evo)).set_text(
            cx,
            if entry.eval_error.is_some()
                || entry
                    .playback
                    .as_ref()
                    .is_some_and(|p| p.ref_error.is_some())
            {
                "Retry evaluation"
            } else {
                "Evaluate with evo"
            },
        );
    }
}

fn format_number(number: Option<f64>, unit: &str, decimals: usize) -> String {
    number
        .filter(|n| n.is_finite())
        .map(|number| format!("{number:.decimals$} {unit}"))
        .unwrap_or_else(|| "—".into())
}
