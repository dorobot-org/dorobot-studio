use std::time::{Duration, Instant};

use dorobot_studio_plugin::*;

use crate::{
    nav_service::{segment, Api, Task},
    mapping_panel::update_label,
};

use super::service::{self, BatchHistory, BatchOptions, BatchStatus};

const STATUS_INTERVAL: Duration = Duration::from_secs(1);

enum Reply {
    Setup {
        options: BatchOptions,
        status: BatchStatus,
        history: Vec<BatchHistory>,
    },
    Current(BatchStatus),
    Historical(BatchStatus),
}

#[derive(Default)]
pub(super) struct Batch {
    visible: bool,
    options: Option<BatchOptions>,
    history: Vec<BatchHistory>,
    current: Option<BatchStatus>,
    historical: Option<BatchStatus>,
    run_ids: Vec<String>,
    open_run: Option<String>,
    message: String,
    next_poll: Option<Instant>,
    request: Task<Reply>,
}

impl Batch {
    pub(super) fn visible(&self) -> bool {
        self.visible
    }

    pub(super) fn hide(&mut self) {
        self.visible = false;
    }

    pub(super) fn toggle(&mut self, cx: &mut Cx, root: &WidgetRef, api: &Api) {
        self.visible = !self.visible;
        if self.visible {
            self.refresh(api);
            self.render(cx, root);
        }
    }

    pub(super) fn take_open_run(&mut self) -> Option<String> {
        self.open_run.take()
    }

    pub(super) fn sync(&mut self, cx: &mut Cx, root: &WidgetRef, api: &Api) {
        if let Some(result) = self.request.poll() {
            self.receive(cx, root, api, result);
            if self.visible {
                self.render(cx, root);
            }
        }
        if self.visible
            && !self.request.busy()
            && self.next_poll.is_some_and(|next| Instant::now() >= next)
        {
            self.next_poll = None;
            let api = api.clone();
            self.request
                .spawn(move || api.get("/api/batch/status").map(Reply::Current));
        }
    }

    pub(super) fn handle_actions(
        &mut self,
        cx: &mut Cx,
        root: &WidgetRef,
        actions: &Actions,
        api: &Api,
    ) -> bool {
        if !self.visible || self.request.busy() {
            return false;
        }
        let clicked = |path| root.button(cx, path).clicked(actions);
        if clicked(ids!(refresh_batch)) {
            self.refresh(api);
        } else if clicked(ids!(cancel_batch)) && self.is_running() {
            self.request(api, "Requesting cancellation…", |api| {
                api.post("/api/batch/cancel", &[], None).map(Reply::Current)
            });
        } else if clicked(ids!(start_batch)) && !self.is_running() {
            let Some(options) = &self.options else {
                return false;
            };
            let preset = root.drop_down(cx, ids!(batch_scene)).selected_item();
            let slam = root.drop_down(cx, ids!(batch_slam)).selected_item();
            let speed = root.drop_down(cx, ids!(batch_speed)).selected_item();
            let (Some(preset), Some(slam), Some(speed)) = (
                options.presets.get(preset),
                options.slam.get(slam),
                options.speeds.get(speed),
            ) else {
                return false;
            };
            let count = root.text_input(cx, ids!(batch_count)).text();
            if let Ok(count) = count.trim().parse::<u32>() {
                if (1..=options.max_runs).contains(&count) {
                    let (preset, slam, speed) = (preset.name.clone(), slam.name.clone(), *speed);
                    let save = root.check_box(cx, ids!(batch_save_maps)).active(cx);
                    self.request(api, "Starting mapping batch…", move |api| {
                        service::start_batch(api, &preset, &slam, count, speed, save)
                            .map(Reply::Current)
                    });
                    self.render(cx, root);
                    return true;
                }
            }
            self.message = format!("Enter a run count between 1 and {}.", options.max_runs);
        } else if clicked(ids!(open_batch_run)) {
            let index = root.drop_down(cx, ids!(batch_run_picker)).selected_item();
            let Some(id) = self.run_ids.get(index) else {
                return false;
            };
            self.open_run = Some(id.clone());
            self.hide();
        } else if let Some(index) = root.drop_down(cx, ids!(batch_history)).selected(actions) {
            if index == 0 {
                self.historical = None;
                self.load_result_picker(cx, root);
            } else if let Some(row) = self.history.get(index - 1) {
                let path = format!("/api/batch/{}", segment(&row.id));
                self.request(api, "Loading batch result…", move |api| {
                    api.get(&path).map(Reply::Historical)
                });
            }
        } else {
            return false;
        }
        self.render(cx, root);
        true
    }

    fn refresh(&mut self, api: &Api) {
        self.request(api, "Loading batch experiments…", |api| {
            Ok(Reply::Setup {
                options: api.get("/api/batch/options")?,
                status: api.get("/api/batch/status")?,
                history: api.get("/api/batch/history")?,
            })
        });
    }

    fn request(
        &mut self,
        api: &Api,
        message: &str,
        request: impl FnOnce(&Api) -> Result<Reply, String> + Send + 'static,
    ) {
        let api = api.clone();
        if self.request.spawn(move || request(&api)) {
            self.message = message.to_owned();
        }
    }

    fn receive(&mut self, cx: &mut Cx, root: &WidgetRef, api: &Api, result: Result<Reply, String>) {
        match result {
            Ok(Reply::Setup {
                options,
                status,
                history,
            }) => {
                self.message.clear();
                let first_load = self.options.is_none();
                root.drop_down(cx, ids!(batch_scene)).set_labels(
                    cx,
                    options
                        .presets
                        .iter()
                        .map(|choice| choice.label())
                        .collect(),
                );
                root.drop_down(cx, ids!(batch_slam)).set_labels(
                    cx,
                    options.slam.iter().map(|choice| choice.label()).collect(),
                );
                root.drop_down(cx, ids!(batch_speed)).set_labels(
                    cx,
                    options
                        .speeds
                        .iter()
                        .map(|speed| format!("{speed}×"))
                        .collect(),
                );
                if first_load {
                    for path in [ids!(batch_scene), ids!(batch_slam), ids!(batch_speed)] {
                        root.drop_down(cx, path).set_selected_item(cx, 0);
                    }
                    root.text_input(cx, ids!(batch_count))
                        .set_text(cx, &options.max_runs.min(3).to_string());
                    root.check_box(cx, ids!(batch_save_maps))
                        .set_active(cx, false, Animate::No);
                }
                update_label(
                    cx,
                    root,
                    ids!(batch_count_label),
                    &format!("Runs (1–{})", options.max_runs),
                );
                self.options = Some(options);
                self.current = Some(status);
                self.history = history;
                self.historical = None;
                self.load_history_picker(cx, root);
                self.load_result_picker(cx, root);
            }
            Ok(Reply::Current(current)) => {
                self.message.clear();
                let ended = self.is_running() && !current.running();
                self.current = Some(current);
                if self.historical.is_none() {
                    self.load_result_picker(cx, root);
                }
                if ended {
                    self.refresh(api);
                }
            }
            Ok(Reply::Historical(historical)) => {
                self.message.clear();
                self.historical = Some(historical);
                self.load_result_picker(cx, root);
            }
            Err(error) => self.message = error,
        }
        self.next_poll = self.is_running().then(|| Instant::now() + STATUS_INTERVAL);
    }

    fn is_running(&self) -> bool {
        self.current.as_ref().is_some_and(BatchStatus::running)
    }

    fn load_history_picker(&self, cx: &mut Cx, root: &WidgetRef) {
        let picker = root.drop_down(cx, ids!(batch_history));
        picker.set_labels(
            cx,
            std::iter::once("Current batch".to_owned())
                .chain(self.history.iter().map(|row| match &row.created {
                    Some(time) => format!("{} · {} · {}", row.id, time, row.state),
                    None => format!("{} · {}", row.id, row.state),
                }))
                .collect(),
        );
        picker.set_selected_item(cx, 0);
    }

    fn load_result_picker(&mut self, cx: &mut Cx, root: &WidgetRef) {
        let result = self.historical.as_ref().or(self.current.as_ref());
        let ids: Vec<_> = result
            .into_iter()
            .flat_map(|result| result.runs.iter().filter_map(|run| run.run_id.clone()))
            .collect();
        if ids != self.run_ids {
            self.run_ids = ids;
            let picker = root.drop_down(cx, ids!(batch_run_picker));
            picker.set_labels(cx, self.run_ids.clone());
            picker.set_selected_item(cx, 0);
        }
    }

    fn render(&self, cx: &mut Cx, root: &WidgetRef) {
        let running = self.is_running();
        let busy = self.request.busy();
        let have_options = self.options.as_ref().is_some_and(|options| {
            !options.presets.is_empty()
                && !options.slam.is_empty()
                && !options.speeds.is_empty()
                && options.max_runs > 0
        });
        let status = if !self.message.is_empty() {
            self.message.clone()
        } else if let Some(current) = &self.current {
            status_text(current)
        } else {
            "Batch status unavailable.".into()
        };
        update_label(cx, root, ids!(batch_status), &status);
        root.widget(cx, ids!(batch_config))
            .set_visible(cx, have_options || running);
        for path in [
            ids!(batch_scene),
            ids!(batch_slam),
            ids!(batch_count),
            ids!(batch_speed),
            ids!(batch_save_maps),
        ] {
            root.widget(cx, path)
                .set_disabled(cx, busy || running || !have_options);
        }
        for (path, enabled) in [
            (ids!(start_batch), have_options && !running && !busy),
            (ids!(cancel_batch), running && !busy),
            (ids!(refresh_batch), !busy),
            (ids!(open_batch_run), !busy),
        ] {
            root.button(cx, path).set_enabled(cx, enabled);
            root.widget(cx, path).set_disabled(cx, !enabled);
        }
        root.widget(cx, ids!(batch_history))
            .set_disabled(cx, busy || self.history.is_empty());
        root.widget(cx, ids!(batch_runs))
            .set_visible(cx, !self.run_ids.is_empty());
        let result = self.historical.as_ref().or(self.current.as_ref());
        let text = result.map_or_else(String::new, |result| {
            let mut fields = Vec::new();
            if self.historical.is_some() {
                fields.push(status_text(result));
            }
            fields.extend(
                [result.preset.clone(), result.slam.clone()]
                    .into_iter()
                    .flatten(),
            );
            if let Some(summary) = &result.summary {
                if let (Some(ok), Some(total)) = (summary.succeeded, summary.runs) {
                    fields.push(format!("{ok}/{total} succeeded"));
                }
                if let Some(ape) = &summary.ape_rmse {
                    fields.push(format!("APE RMSE {:.3} ± {:.3} m", ape.mean, ape.std));
                }
            }
            if let Some(reason) = &result.reason {
                fields.push(reason.clone());
            }
            fields.join(" · ")
        });
        update_label(cx, root, ids!(batch_result), &text);
        root.redraw(cx);
    }
}

fn status_text(batch: &BatchStatus) -> String {
    let Some(id) = &batch.id else {
        return "No current batch.".into();
    };
    let mut fields = vec![id.clone(), batch.state.clone()];
    if let Some((index, count)) = batch.index.zip(batch.n).filter(|_| batch.running()) {
        fields.push(format!("Run {index}/{count}"));
    }
    if let Some(phase) = batch.phase.as_ref().filter(|_| batch.running()) {
        fields.push(phase.replace('_', " "));
    }
    fields.join(" · ")
}
