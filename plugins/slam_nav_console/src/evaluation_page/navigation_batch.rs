use std::time::{Duration, Instant};

use dorobot_studio_plugin::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    nav_service::{segment, Api, Task},
    mapping_panel::update_label,
};

const STATUS_MAX_AGE: Duration = Duration::from_secs(5);
const MAX_GOALS: usize = 200;

#[derive(Deserialize)]
struct Options {
    variants: Vec<String>,
    default_variant: String,
    localizers: Vec<String>,
    max_runs: u32,
    speed_scale_range: [f64; 2],
}

impl Options {
    fn numbers(&self, count: &str, speed: &str) -> Result<(u32, f64), String> {
        let count = count
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|count| (1..=self.max_runs).contains(count))
            .ok_or_else(|| format!("Enter a run count between 1 and {}.", self.max_runs))?;
        let [min, max] = self.speed_scale_range;
        let speed = speed
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|speed| speed.is_finite() && (min..=max).contains(speed))
            .ok_or_else(|| format!("Enter a speed multiplier between {min} and {max}."))?;
        Ok((count, speed))
    }
}

#[derive(Deserialize)]
struct Map {
    name: String,
    preset: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Goal {
    x: f64,
    y: f64,
    yaw: f64,
}

#[derive(Deserialize)]
struct SavedGoals {
    goals: Vec<Goal>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Status {
    id: Option<String>,
    state: String,
    map: Option<String>,
    variant: Option<String>,
    localizer: Option<String>,
    index: Option<usize>,
    n: Option<usize>,
    phase: Option<String>,
    reason: Option<String>,
    mission: Option<MissionProgress>,
    summary: Option<Summary>,
    runs: Vec<Run>,
}

impl Status {
    fn running(&self) -> bool {
        self.state == "running"
    }

    fn may_start(&self) -> bool {
        matches!(
            self.state.as_str(),
            "idle" | "finished" | "canceled" | "failed"
        )
    }

    fn canceling(&self) -> bool {
        self.running() && (self.reason.is_some() || self.phase.as_deref() == Some("stopping"))
    }

    fn label(&self) -> String {
        let Some(id) = &self.id else {
            return "No current navigation batch".to_owned();
        };
        let mut details = vec![id.clone(), self.state.clone()];
        if self.running() {
            if let Some((index, n)) = self.index.zip(self.n) {
                details.push(format!("Run {index}/{n}"));
            }
            if self.canceling() {
                details.push("stopping".to_owned());
            } else if let Some(phase) = &self.phase {
                details.push(phase.replace('_', " "));
                if let Some(mission) = self.mission.as_ref().filter(|mission| mission.total > 0) {
                    let goal = mission.index.saturating_add(1).min(mission.total);
                    details.push(format!("Goal {goal}/{}", mission.total));
                }
            }
        }
        details.join(" · ")
    }
}

#[derive(Deserialize)]
struct MissionProgress {
    index: usize,
    total: usize,
}

#[derive(Deserialize)]
struct Summary {
    runs: Option<usize>,
    completed: Option<usize>,
    total_goals: Option<usize>,
    total_succeeded: Option<usize>,
}

#[derive(Deserialize)]
struct Run {
    index: usize,
    run_id: Option<String>,
    #[serde(default)]
    all_succeeded: bool,
}

#[derive(Deserialize)]
struct History {
    id: String,
    map: Option<String>,
    created: Option<String>,
    state: Option<String>,
}

struct Setup {
    options: Options,
    maps: Vec<Map>,
    history: Vec<History>,
}

#[derive(Default)]
pub(super) struct NavBatch {
    visible: bool,
    refresh_on_resume: bool,
    setup: Option<Setup>,
    setup_task: Task<Setup>,
    goal_map: String,
    goals: Vec<Goal>,
    goal_task: Task<(String, SavedGoals)>,
    goal_error: Option<String>,
    current: Option<Status>,
    status_task: Task<Status>,
    status_received: Option<Instant>,
    next_poll: Option<Instant>,
    status_error: Option<String>,
    command: Task<Status>,
    history_task: Task<Status>,
    historical: Option<Status>,
    requested_history: Option<String>,
    run_ids: Vec<String>,
    open_run: Option<String>,
    message: String,
}

impl NavBatch {
    pub fn visible(&self) -> bool {
        self.visible
    }

    pub fn hide(&mut self) {
        if self.visible {
            self.suspend();
            self.visible = false;
            self.refresh_on_resume = false;
        }
    }

    pub fn suspend(&mut self) {
        self.refresh_on_resume = self.visible;
        self.status_received = None;
        self.next_poll = None;
        self.status_task = Task::default();
    }

    pub fn toggle(&mut self, cx: &mut Cx, root: &WidgetRef, api: &Api) {
        if self.visible {
            self.hide();
        } else {
            self.visible = true;
            self.refresh(api);
            self.sync(cx, root, api);
            self.render(cx, root);
        }
    }

    pub fn take_open_run(&mut self) -> Option<String> {
        self.open_run.take()
    }

    fn refresh(&mut self, api: &Api) {
        let api = api.clone();
        if self.setup_task.spawn(move || {
            let options = api.get("/api/nav-batch/options")?;
            let mut maps: Vec<Map> = api.get("/api/navigation/maps")?;
            maps.retain(|map| map.preset.as_deref().is_some_and(|name| !name.is_empty()));
            let history = api.get("/api/nav-batch/history")?;
            Ok(Setup {
                options,
                maps,
                history,
            })
        }) {
            self.message.clear();
        }
    }

    pub fn sync(&mut self, cx: &mut Cx, root: &WidgetRef, api: &Api) {
        if !self.visible {
            return;
        }
        if std::mem::take(&mut self.refresh_on_resume) {
            self.refresh(api);
        }
        let mut changed = false;
        if let Some(result) = self.setup_task.poll() {
            match result {
                Ok(setup) => self.apply_setup(cx, root, api, setup),
                Err(error) => self.message = error,
            }
            changed = true;
        }
        if let Some(result) = self.goal_task.poll() {
            match result {
                Ok((map, result)) if map == self.goal_map => {
                    if result.goals.len() <= MAX_GOALS
                        && result
                            .goals
                            .iter()
                            .all(|goal| [goal.x, goal.y, goal.yaw].iter().all(|v| v.is_finite()))
                    {
                        self.goals = result.goals;
                        self.goal_error = None;
                    } else {
                        self.goal_error = Some("The saved waypoint list is invalid.".into());
                    }
                }
                Ok(_) => {}
                Err(error) => self.goal_error = Some(error),
            }
            changed = true;
        }
        if let Some(result) = self.history_task.poll() {
            match result {
                Ok(status) => self.historical = Some(status),
                Err(error) => self.message = error,
            }
            changed = true;
        }
        if let Some(result) = self.command.poll() {
            self.message.clear();
            match result {
                Ok(status) => self.apply_status(api, status),
                Err(error) => self.message = error,
            }
            self.next_poll = None;
            changed = true;
        }
        if let Some(result) = self.status_task.poll() {
            match result {
                Ok(status) => self.apply_status(api, status),
                Err(error) => {
                    self.status_error = Some(error);
                    self.status_received = None;
                }
            }
            self.next_poll = Some(
                Instant::now()
                    + if self.running() {
                        Duration::from_millis(650)
                    } else {
                        Duration::from_secs(3)
                    },
            );
            changed = true;
        }
        if self
            .status_received
            .is_some_and(|at| at.elapsed() >= STATUS_MAX_AGE)
        {
            self.status_received = None;
            changed = true;
        }
        if !self.command.busy() && self.next_poll.is_none_or(|next| Instant::now() >= next) {
            let api = api.clone();
            self.status_task
                .spawn(move || api.get("/api/nav-batch/status"));
        }
        if changed {
            self.render(cx, root);
        }
    }

    fn apply_status(&mut self, api: &Api, status: Status) {
        let ended = self.running() && !status.running();
        self.current = Some(status);
        self.status_received = Some(Instant::now());
        self.status_error = None;
        if ended {
            self.refresh(api);
        }
    }

    fn apply_setup(&mut self, cx: &mut Cx, root: &WidgetRef, api: &Api, setup: Setup) {
        let old_variant = self
            .setup
            .as_ref()
            .and_then(|old| {
                old.options
                    .variants
                    .get(root.drop_down(cx, ids!(nav_batch_variant)).selected_item())
            })
            .cloned();
        let old_localizer = self
            .setup
            .as_ref()
            .and_then(|old| {
                old.options.localizers.get(
                    root.drop_down(cx, ids!(nav_batch_localizer))
                        .selected_item(),
                )
            })
            .cloned();
        let maps = root.drop_down(cx, ids!(nav_batch_map));
        let variants = root.drop_down(cx, ids!(nav_batch_variant));
        let localizers = root.drop_down(cx, ids!(nav_batch_localizer));
        let history = root.drop_down(cx, ids!(nav_batch_history));
        let selected_map = setup
            .maps
            .iter()
            .position(|map| map.name == self.goal_map)
            .unwrap_or(0);
        let variant = setup
            .options
            .variants
            .iter()
            .position(|name| {
                name == old_variant
                    .as_ref()
                    .unwrap_or(&setup.options.default_variant)
            })
            .unwrap_or(0);
        let localizer = setup
            .options
            .localizers
            .iter()
            .position(|name| name == old_localizer.as_deref().unwrap_or("amcl"))
            .unwrap_or(0);
        let map_labels = setup.maps.iter().map(|map| map.name.clone()).collect();
        set_picker(
            cx,
            &maps,
            map_labels,
            "No saved map with a simulation scene",
            selected_map,
        );
        set_picker(
            cx,
            &variants,
            setup.options.variants.clone(),
            "No parameter variants",
            variant,
        );
        set_picker(
            cx,
            &localizers,
            setup
                .options
                .localizers
                .iter()
                .map(|name| display_localizer(name).to_owned())
                .collect(),
            "No localizers",
            localizer,
        );
        history.set_labels(
            cx,
            std::iter::once("Current batch".to_owned())
                .chain(setup.history.iter().map(|row| {
                    [
                        Some(row.id.as_str()),
                        row.map.as_deref(),
                        row.created.as_deref(),
                        row.state.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ")
                }))
                .collect(),
        );
        history.set_selected_item(
            cx,
            self.requested_history
                .as_ref()
                .and_then(|id| setup.history.iter().position(|row| &row.id == id))
                .map_or(0, |index| index + 1),
        );
        if self.setup.is_none() {
            root.text_input(cx, ids!(nav_batch_count))
                .set_text(cx, &3_u32.min(setup.options.max_runs).to_string());
            let [min, max] = setup.options.speed_scale_range;
            if min.is_finite() && max.is_finite() && min <= max {
                root.text_input(cx, ids!(nav_batch_speed))
                    .set_text(cx, &1.0_f64.clamp(min, max).to_string());
            }
        }
        update_label(
            cx,
            root,
            ids!(nav_batch_count_label),
            &format!("Runs (1–{})", setup.options.max_runs),
        );
        let [min, max] = setup.options.speed_scale_range;
        update_label(
            cx,
            root,
            ids!(nav_batch_speed_label),
            &format!("Speed multiplier ({min}–{max}×)"),
        );
        let map = setup
            .maps
            .get(selected_map)
            .map(|map| map.name.clone())
            .unwrap_or_default();
        self.setup = Some(setup);
        self.load_goals(api, &map);
    }

    fn load_goals(&mut self, api: &Api, map: &str) {
        self.goal_map = map.to_owned();
        self.goals.clear();
        self.goal_error = None;
        self.goal_task = Task::default();
        if map.is_empty() {
            return;
        }
        let map = map.to_owned();
        let api = api.clone();
        self.goal_task.spawn(move || {
            let path = format!("/api/navigation/maps/{}/goals", segment(&map));
            api.get(&path).map(|goals| (map, goals))
        });
    }

    fn running(&self) -> bool {
        self.current.as_ref().is_some_and(Status::running)
    }

    fn fresh(&self) -> Option<&Status> {
        self.current.as_ref().filter(|_| {
            self.status_received
                .is_some_and(|at| at.elapsed() < STATUS_MAX_AGE)
        })
    }

    fn can_start(&self) -> bool {
        self.fresh().is_some_and(Status::may_start)
            && !self.goals.is_empty()
            && !self.goal_task.busy()
            && self.setup.as_ref().is_some_and(|setup| {
                !setup.options.variants.is_empty()
                    && !setup.options.localizers.is_empty()
                    && setup.options.max_runs > 0
            })
            && !self.setup_task.busy()
            && !self.command.busy()
    }

    fn can_cancel(&self) -> bool {
        !self.command.busy()
            && self
                .fresh()
                .is_some_and(|status| status.running() && !status.canceling())
    }

    pub fn handle_actions(
        &mut self,
        cx: &mut Cx,
        root: &WidgetRef,
        actions: &Actions,
        api: &Api,
    ) -> bool {
        if !self.visible {
            return false;
        }
        let clicked = |path| root.button(cx, path).clicked(actions);
        if clicked(ids!(refresh_nav_batch)) && !self.setup_task.busy() {
            self.refresh(api);
            self.next_poll = None;
        } else if clicked(ids!(cancel_nav_batch)) && self.can_cancel() {
            let api = api.clone();
            self.command
                .spawn(move || api.post("/api/nav-batch/cancel", &[], None));
            self.command_sent("Requesting cancellation…");
        } else if clicked(ids!(start_nav_batch)) && self.can_start() {
            let Some(setup) = &self.setup else {
                return false;
            };
            let maps = root.drop_down(cx, ids!(nav_batch_map)).selected_item();
            let variant = root.drop_down(cx, ids!(nav_batch_variant)).selected_item();
            let localizer = root
                .drop_down(cx, ids!(nav_batch_localizer))
                .selected_item();
            let (Some(map), Some(variant), Some(localizer)) = (
                setup.maps.get(maps),
                setup.options.variants.get(variant),
                setup.options.localizers.get(localizer),
            ) else {
                return false;
            };
            if map.name != self.goal_map {
                return false;
            }
            let count = root.text_input(cx, ids!(nav_batch_count)).text();
            let speed = root.text_input(cx, ids!(nav_batch_speed)).text();
            match setup.options.numbers(&count, &speed) {
                Ok((n, speed)) => {
                    let body = json!({"map": map.name, "variant": variant, "localizer": localizer, "n": n, "speed_scale": speed, "goals": self.goals});
                    let api = api.clone();
                    self.command
                        .spawn(move || api.post("/api/nav-batch/start", &[], Some(&body)));
                    self.command_sent("Starting navigation batch…");
                }
                Err(error) => self.message = error,
            }
        } else if let Some(index) = root
            .drop_down(cx, ids!(nav_batch_map))
            .selected(actions)
            .filter(|_| !self.running() && !self.command.busy() && !self.setup_task.busy())
        {
            let Some(map) = self
                .setup
                .as_ref()
                .and_then(|setup| setup.maps.get(index))
                .map(|map| map.name.clone())
            else {
                return false;
            };
            self.load_goals(api, &map);
        } else if let Some(index) = root
            .drop_down(cx, ids!(nav_batch_history))
            .selected(actions)
        {
            self.historical = None;
            self.history_task = Task::default();
            self.requested_history = index
                .checked_sub(1)
                .and_then(|index| self.setup.as_ref()?.history.get(index))
                .map(|row| row.id.clone());
            if let Some(id) = &self.requested_history {
                let path = format!("/api/nav-batch/{}", segment(id));
                let api = api.clone();
                self.history_task.spawn(move || api.get(&path));
            }
        } else if clicked(ids!(open_nav_batch_run)) {
            let index = root.drop_down(cx, ids!(nav_batch_run)).selected_item();
            let Some(id) = self.run_ids.get(index) else {
                return false;
            };
            self.open_run = Some(id.clone());
            self.hide();
        } else {
            return false;
        }
        self.render(cx, root);
        true
    }

    fn command_sent(&mut self, message: &str) {
        self.message = message.to_owned();
        self.status_received = None;
        self.status_task = Task::default();
    }

    fn render(&mut self, cx: &mut Cx, root: &WidgetRef) {
        let status = if !self.message.is_empty() {
            self.message.clone()
        } else if let Some(error) = &self.status_error {
            error.clone()
        } else if let Some(status) = self.fresh() {
            status.label()
        } else {
            "Loading navigation batch status…".into()
        };
        update_label(cx, root, ids!(nav_batch_status), &status);
        let goals = if let Some(error) = &self.goal_error {
            error.clone()
        } else if self.goal_task.busy() {
            "Loading saved waypoints…".into()
        } else if self.goal_map.is_empty() {
            "Select a saved map with a simulation scene.".into()
        } else if self.goals.is_empty() {
            "Save waypoints for this map in Navigation.".into()
        } else {
            format!("{} saved waypoints", self.goals.len())
        };
        update_label(cx, root, ids!(nav_batch_goals), &goals);
        let options_locked =
            self.running() || self.command.busy() || self.setup.is_none() || self.setup_task.busy();
        for path in [
            ids!(nav_batch_map),
            ids!(nav_batch_variant),
            ids!(nav_batch_localizer),
            ids!(nav_batch_count),
            ids!(nav_batch_speed),
        ] {
            root.widget(cx, path).set_disabled(cx, options_locked);
        }
        for (path, enabled) in [
            (ids!(start_nav_batch), self.can_start()),
            (ids!(cancel_nav_batch), self.can_cancel()),
            (ids!(refresh_nav_batch), !self.setup_task.busy()),
            (ids!(open_nav_batch_run), !self.history_task.busy()),
        ] {
            root.button(cx, path).set_enabled(cx, enabled);
            root.widget(cx, path).set_disabled(cx, !enabled);
        }
        let result = if self.requested_history.is_some() {
            self.historical.as_ref()
        } else {
            self.current.as_ref()
        };
        let rows: Vec<_> = result
            .into_iter()
            .flat_map(|status| status.runs.iter())
            .filter_map(|run| {
                run.run_id.as_ref().map(|id| {
                    (
                        id.clone(),
                        format!(
                            "{} · {} · {}",
                            run.index,
                            id,
                            if run.all_succeeded {
                                "All goals reached"
                            } else {
                                "Partial result"
                            }
                        ),
                    )
                })
            })
            .collect();
        let run_ids: Vec<_> = rows.iter().map(|(id, _)| id.clone()).collect();
        if self.run_ids != run_ids {
            self.run_ids = run_ids;
            let picker = root.drop_down(cx, ids!(nav_batch_run));
            picker.set_labels(cx, rows.into_iter().map(|(_, label)| label).collect());
            picker.set_selected_item(cx, 0);
        }
        root.widget(cx, ids!(nav_batch_runs))
            .set_visible(cx, !self.run_ids.is_empty());
        root.widget(cx, ids!(nav_batch_history)).set_disabled(
            cx,
            self.setup
                .as_ref()
                .is_none_or(|setup| setup.history.is_empty()),
        );
        let result_text = if self.history_task.busy() {
            "Loading batch result…".into()
        } else {
            result.map_or_else(String::new, result_text)
        };
        update_label(cx, root, ids!(nav_batch_result), &result_text);
        root.redraw(cx);
    }
}

fn set_picker(
    cx: &mut Cx,
    picker: &DropDownRef,
    mut labels: Vec<String>,
    empty: &str,
    selected: usize,
) {
    if labels.is_empty() {
        labels.push(empty.to_owned());
    }
    picker.set_labels(cx, labels);
    picker.set_selected_item(cx, selected);
}

fn display_localizer(localizer: &str) -> &str {
    match localizer {
        "amcl" => "AMCL",
        "gt" => "Ground truth",
        other => other,
    }
}

fn result_text(status: &Status) -> String {
    if status.id.is_none() {
        return String::new();
    }
    let mut fields = vec![status.label()];
    fields.extend(
        [
            status.map.as_deref(),
            status.variant.as_deref(),
            status.localizer.as_deref().map(display_localizer),
        ]
        .into_iter()
        .flatten()
        .map(str::to_owned),
    );
    if let Some(summary) = &status.summary {
        if let Some((complete, total)) = summary.completed.zip(summary.runs) {
            fields.push(format!("{complete}/{total} runs completed"));
        }
        if let Some((reached, total)) = summary.total_succeeded.zip(summary.total_goals) {
            fields.push(format!("{reached}/{total} goals reached"));
        }
    }
    if let Some(reason) = &status.reason {
        fields.push(reason.clone());
    }
    fields.join(" · ")
}
