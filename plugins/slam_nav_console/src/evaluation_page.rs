mod batch;
#[cfg(test)]
mod fixture;
mod live;
mod navigation_batch;
mod plot;
mod service;

use std::sync::Arc;

use dorobot_plugin_dviz::{NavScene, SessionSnapshot};
use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;

use crate::{
    cloud_panel::CloudPanel,
    mapping_panel::update_label,
    refresh_path,
    replay::{Replay, ReplayFrame},
    viewport::CloudScene,
};
use plot::EvaluationPlot;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Title = mod.widgets.DvizLabel{padding: 0.0
        draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{font_size: 13.0}}}
    let Caption = mod.widgets.DvizLabel{width: Fill padding: 0.0 max_lines: 3
        draw_text +: {wrap: Words text_style: mod.widgets.ux.TEXT_BODY{font_size: 11.0}
            get_color: fn() {return mix(#xAAB5C6, #x506178, self.light)}}}
    let Filter = mod.widgets.ux.SegmentButton{width: Fill height: 26.0 min_height: 26.0
        padding: Inset{left: 3.0 right: 3.0 top: 0.0 bottom: 0.0}
        draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{font_size: 10.0}}}
    let Run = mod.widgets.ux.SegmentButton{width: Fill height: Fit min_height: 32.0
        padding: Inset{left: 9.0 right: 6.0 top: 5.0 bottom: 5.0} align: Align{x: 0.0 y: 0.5}}
    let Metric = mod.widgets.ux.Card{width: Fill height: Fit flow: Down padding: 9.0 spacing: 4.0}
    let Value = mod.widgets.DvizLabel{padding: 0.0
        draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{font_size: 19.0}}}
    let Action = mod.widgets.ux.ToolButton{width: Fill enabled: false}
    let BatchPicker = DropDown{width: Fill height: 30.0}

    mod.widgets.SlamEvaluationPlotBase = #(EvaluationPlot::register_widget(vm))
    mod.widgets.SlamEvaluationPlot = set_type_default() do mod.widgets.SlamEvaluationPlotBase{
        width: Fill height: Fill
        draw_bg: mod.draw.DrawColor{}
        draw_series: mod.draw.DrawVector{draw_depth: 1.0}
    }

    mod.widgets.SlamEvaluationPage = View{width: Fill height: Fill flow: Right spacing: 12.0
        run_list := mod.widgets.ux.Card{width: 280.0 height: Fill flow: Down spacing: 10.0 padding: 12.0
            View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                list_heading := Title{text: "Run list"}
                Filler{}
                run_count := Caption{width: Fit text: "1 entry"}
                refresh_runs := mod.widgets.ux.ToolButton{text: "Refresh" visible: false}
            }
            View{width: Fill height: Fit flow: Right spacing: 3.0
                filter_all := Filter{width: 42.0 text: "All"}
                filter_mapping := Filter{text: "Mapping"}
                filter_navigation := Filter{width: 74.0 text: "Navigation"}
                filter_playback := Filter{text: "Playback"}
            }
            View{width: Fill height: Fill flow: Down spacing: 5.0
                historical_runs := DropDown{width: Fill height: 32.0 visible: false}
                replay_run := View{width: Fill height: Fit flow: Down spacing: 4.0
                    choose_replay := Run{text: "Bundled corridor preview"}
                    replay_type := Caption{text: "Playback · Synthetic sample"}
                }
                nav_run := View{width: Fill height: Fit flow: Down spacing: 4.0 visible: false
                    choose_nav := Run{text: "Current navigation session"}
                    nav_type := Caption{text: "Navigation · Live telemetry"}
                }
                empty_list := Caption{text: "No runs match this filter." visible: false}
            }
            View{width: Fill height: Fit flow: Down spacing: 5.0
                tools_heading := Title{text: "Experiments & export"}
                run_batch := Action{text: "Mapping batch"}
                run_nav_batch := Action{text: "Navigation batch"}
                run_evo := Action{text: "Evaluate with evo"}
                export_run := Action{text: "Export CSV / PNG"}
                tools_note := Caption{text: "Run history, experiments, and exports require the evaluation backend."}
            }
        }
        View{width: Fill height: Fill flow: Overlay
            run_details := View{width: Fill height: Fill flow: Down spacing: 8.0
                run_header := mod.widgets.ux.Card{width: Fill height: Fit flow: Down spacing: 5.0 padding: 10.0
                    detail_heading := Title{text: "Run details"}
                    run_name := mod.widgets.DvizLabel{padding: 0.0 width: Fill max_lines: 1
                        draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{font_size: 17.0}}
                        text: "Bundled corridor preview"}
                    run_source := Caption{text: "Playback · Full timeline"}
                    run_note := Caption{text: "Synthetic LiDAR sample. Ground-truth accuracy is unavailable."}
                }
                View{width: Fill height: Fit flow: Right spacing: 8.0
                    first_metric := Metric{
                        first_label := Caption{text: "Duration"}
                        first_value := Value{text: "—"}
                    }
                    second_metric := Metric{
                        second_label := Caption{text: "Trajectory samples"}
                        second_value := Value{text: "—"}
                    }
                    third_metric := Metric{
                        third_label := Caption{text: "Map points"}
                        third_value := Value{text: "—"}
                    }
                }
                evaluation_cloud := mod.widgets.SlamCloudPanel{
                    cloud +: {reference_style: true}
                }
                historical_panel := mod.widgets.ux.Card{width: Fill height: Fill flow: Down spacing: 7.0 padding: 10.0 visible: false
                    View{width: Fill height: Fit flow: Right spacing: 10.0 align: Align{y: 0.5}
                        historical_title := Title{text: "Run charts"}
                        Filler{}
                        plot_picker := DropDown{width: 230.0 height: 30.0}
                    }
                    plot_caption := Caption{}
                    run_plot := mod.widgets.SlamEvaluationPlot{}
                    empty_chart := Caption{text: "No chart data were recorded for this run." visible: false}
                }
            }
            no_details := mod.widgets.ux.Card{width: Fill height: Fill flow: Down padding: 14.0 spacing: 8.0 visible: false
                no_details_heading := Title{text: "Run details"}
                no_details_note := Caption{text: "Select a run to inspect its data."}
            }
            batch_panel := mod.widgets.ux.Card{width: Fill height: Fill flow: Down padding: 14.0 spacing: 8.0 visible: false
                View{width: Fill height: Fit flow: Right spacing: 7.0 align: Align{y: 0.5}
                    batch_heading := Title{text: "Mapping batch experiment"}
                    Filler{}
                    refresh_batch := mod.widgets.ux.ToolButton{text: "Refresh"}
                }
                batch_status := Caption{}
                batch_config := View{width: Fill height: Fit flow: Down spacing: 8.0
                    View{width: Fill height: Fit flow: Right spacing: 8.0
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            batch_scene_label := Caption{text: "Scene"}
                            batch_scene := BatchPicker{}
                        }
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            batch_slam_label := Caption{text: "SLAM algorithm"}
                            batch_slam := BatchPicker{}
                        }
                    }
                    View{width: Fill height: Fit flow: Right spacing: 8.0
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            batch_count_label := Caption{text: "Runs"}
                            batch_count := TextInput{width: Fill height: 30.0 text: "3"}
                        }
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            batch_speed_label := Caption{text: "Simulation speed"}
                            batch_speed := BatchPicker{}
                        }
                    }
                    View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                        batch_save_maps := mod.widgets.DvizCheckBox{text: "Save maps"}
                        Filler{}
                        start_batch := mod.widgets.ux.PrimaryButton{text: "Start batch" enabled: false}
                        cancel_batch := mod.widgets.ux.ToolButton{text: "Cancel batch" enabled: false}
                    }
                }
                batch_history_heading := Title{text: "Batch history"}
                batch_history := DropDown{width: Fill height: 30.0}
                batch_result := Caption{}
                batch_runs := View{width: Fill height: Fit flow: Right spacing: 8.0 visible: false
                    batch_run_picker := DropDown{width: Fill height: 30.0}
                    open_batch_run := mod.widgets.ux.ToolButton{text: "Open run"}
                }
            }
            nav_batch_panel := mod.widgets.ux.Card{width: Fill height: Fill padding: 14.0 visible: false
                ScrollYView{width: Fill height: Fill flow: Down spacing: 8.0
                    View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                        nav_batch_heading := Title{text: "Navigation batch experiment"}
                        Filler{}
                        refresh_nav_batch := mod.widgets.ux.ToolButton{text: "Refresh"}
                    }
                    nav_batch_status := Caption{}
                    View{width: Fill height: Fit flow: Right spacing: 8.0
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            nav_batch_map_label := Caption{text: "Saved map"}
                            nav_batch_map := BatchPicker{labels: ["Loading saved maps…"]}
                        }
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            nav_batch_variant_label := Caption{text: "Parameter variant"}
                            nav_batch_variant := BatchPicker{labels: ["Loading variants…"]}
                        }
                    }
                    nav_batch_goals := Caption{}
                    View{width: Fill height: Fit flow: Right spacing: 8.0
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            nav_batch_localizer_label := Caption{text: "Localizer"}
                            nav_batch_localizer := BatchPicker{labels: ["Loading localizers…"]}
                        }
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            nav_batch_count_label := Caption{text: "Runs"}
                            nav_batch_count := TextInput{width: Fill height: 30.0 text: "3"}
                        }
                        View{width: Fill height: Fit flow: Down spacing: 3.0
                            nav_batch_speed_label := Caption{text: "Speed multiplier"}
                            nav_batch_speed := TextInput{width: Fill height: 30.0 text: "1"}
                        }
                    }
                    View{width: Fill height: Fit flow: Right spacing: 8.0
                        start_nav_batch := mod.widgets.ux.PrimaryButton{text: "Start batch" enabled: false}
                        cancel_nav_batch := mod.widgets.ux.ToolButton{text: "Cancel batch" enabled: false}
                    }
                    nav_batch_history_label := Title{text: "Batch history"}
                    nav_batch_history := BatchPicker{labels: ["Current batch"]}
                    nav_batch_result := Caption{max_lines: 8}
                    nav_batch_runs := View{width: Fill height: Fit flow: Right spacing: 8.0 visible: false
                        nav_batch_run := BatchPicker{}
                        open_nav_batch_run := mod.widgets.ux.ToolButton{text: "Open run"}
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Mapping,
    Navigation,
    Playback,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunKind {
    Preview,
    Navigation,
}

const FILTERS: [(&[LiveId], Filter); 4] = [
    (ids!(filter_all), Filter::All),
    (ids!(filter_mapping), Filter::Mapping),
    (ids!(filter_navigation), Filter::Navigation),
    (ids!(filter_playback), Filter::Playback),
];

const RUNS: [(&[LiveId], RunKind); 2] = [
    (ids!(choose_replay), RunKind::Preview),
    (ids!(choose_nav), RunKind::Navigation),
];

pub(crate) struct EvaluationPage {
    root: WidgetRef,
    cloud: CloudPanel,
    preview: ReplayFrame,
    filter: Filter,
    selected: Option<RunKind>,
    displayed: Option<RunKind>,
    nav_version: Option<(u64, u64, Option<String>)>,
    nav_trail: Arc<[[f32; 3]]>,
    nav_plan: Arc<[[f32; 3]]>,
    themed: Option<(f64, Filter, Option<RunKind>)>,
    service: live::LiveEvaluation,
}

impl EvaluationPage {
    pub(crate) fn new(cx: &Cx, root: WidgetRef) -> Self {
        Self {
            cloud: CloudPanel::new(root.widget(cx, ids!(evaluation_cloud))),
            root,
            preview: Replay::default()
                .seek(Replay::duration())
                .expect("the bundled preview contains frames"),
            filter: Filter::All,
            selected: Some(RunKind::Preview),
            displayed: None,
            nav_version: None,
            nav_trail: Arc::default(),
            nav_plan: Arc::default(),
            themed: None,
            service: live::LiveEvaluation::default(),
        }
    }

    pub(crate) fn suspend(&mut self, cx: &mut Cx) {
        self.service.suspend();
        self.cloud.suspend(cx);
    }

    pub(crate) fn sync(&mut self, cx: &mut Cx, snapshot: &SessionSnapshot) {
        let live = snapshot
            .navigation_source()
            .filter(|(_, scene)| has_navigation_data(scene));
        let show_preview = matches!(self.filter, Filter::All | Filter::Playback);
        let show_live = live.is_some() && matches!(self.filter, Filter::All | Filter::Navigation);
        self.selected = match self.selected {
            Some(RunKind::Preview) if show_preview => self.selected,
            Some(RunKind::Navigation) if show_live => self.selected,
            _ if show_preview => Some(RunKind::Preview),
            _ if show_live => Some(RunKind::Navigation),
            _ => None,
        };
        self.theme(cx);

        for (path, visible) in [
            (ids!(replay_run), show_preview),
            (ids!(nav_run), show_live),
            (ids!(empty_list), self.selected.is_none()),
            (ids!(run_details), self.selected.is_some()),
            (ids!(no_details), self.selected.is_none()),
        ] {
            self.root.widget(cx, path).set_visible(cx, visible);
        }
        let count = match (show_preview, show_live) {
            (true, true) => "2 entries",
            (false, false) => "0 entries",
            _ => "1 entry",
        };
        update_label(cx, &self.root, ids!(run_count), count);
        if self.selected.is_none() {
            let message = match self.filter {
                Filter::Mapping => "Mapping run history requires the evaluation backend.",
                Filter::Navigation => {
                    "Connect a navigation source in Navigation to inspect its trail and plan."
                }
                _ => "Select a run to inspect its data.",
            };
            update_label(cx, &self.root, ids!(no_details_note), message);
        }

        let changed_run = self.selected != self.displayed;
        if changed_run {
            self.cloud.show(cx, CloudScene::default());
            self.displayed = self.selected;
            self.nav_version = None;
            if self.selected.is_none() {
                self.cloud.suspend(cx);
            }
        }
        match (self.selected, live) {
            (Some(RunKind::Preview), _) if changed_run => self.show_preview(cx),
            (Some(RunKind::Navigation), Some((robot, scene))) => {
                let version = (snapshot.generation, scene.updated, robot.map(str::to_owned));
                if self.nav_version.as_ref() != Some(&version) {
                    self.nav_version = Some(version);
                    self.show_navigation(cx, robot, scene);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if let Some((_, filter)) = FILTERS
            .iter()
            .find(|(path, _)| self.root.button(cx, path).clicked(actions))
        {
            self.filter = *filter;
            return true;
        }
        if let Some((_, run)) = RUNS
            .iter()
            .find(|(path, _)| self.root.button(cx, path).clicked(actions))
        {
            self.selected = Some(*run);
            return true;
        }
        self.selected.is_some() && self.cloud.handle_actions(cx, actions)
    }

    fn show_preview(&self, cx: &mut Cx) {
        let root = &self.root;
        update_label(cx, root, ids!(run_name), "Bundled corridor preview");
        update_label(cx, root, ids!(run_source), "Playback · Full timeline");
        update_label(
            cx,
            root,
            ids!(run_note),
            "Synthetic LiDAR sample. Ground-truth accuracy is unavailable.",
        );
        let viewport = root.widget(cx, ids!(evaluation_cloud));
        update_label(cx, &viewport, ids!(title), "Trajectory and map");
        self.metrics(
            cx,
            [
                (
                    "Duration",
                    format!("{:.1} s", Replay::duration().as_secs_f64()),
                ),
                ("Trajectory samples", self.preview.path.len().to_string()),
                ("Map points", self.preview.map.len().to_string()),
            ],
        );
        self.cloud.show(
            cx,
            CloudScene {
                map: self.preview.map.clone(),
                scan: self.preview.scan.clone(),
                trajectory: self.preview.path.clone(),
                pose: Some(self.preview.pose),
                ..CloudScene::default()
            },
        );
    }

    fn show_navigation(&mut self, cx: &mut Cx, robot: Option<&str>, scene: &NavScene) {
        let root = &self.root;
        update_label(cx, root, ids!(run_name), "Current navigation session");
        update_label(
            cx,
            root,
            ids!(run_source),
            &format!("Navigation · {}", robot.unwrap_or("Unscoped telemetry")),
        );
        update_label(
            cx,
            root,
            ids!(run_note),
            "Blue shows the reported trail. Amber shows the current plan.",
        );
        let viewport = root.widget(cx, ids!(evaluation_cloud));
        update_label(cx, &viewport, ids!(title), "Reported trail and plan");
        self.metrics(
            cx,
            [
                ("Reported trail samples", scene.trail.len().to_string()),
                ("Trail length", path_length(&scene.trail)),
                ("Plan length", path_length(&scene.plan)),
            ],
        );
        refresh_path(&mut self.nav_trail, &scene.trail);
        refresh_path(&mut self.nav_plan, &scene.plan);
        let map = if scene.map_cloud.is_empty() {
            &scene.cloud
        } else {
            &scene.map_cloud
        };
        self.cloud.show(
            cx,
            CloudScene {
                map: map.clone(),
                scan: scene.scan_xyz.clone(),
                trajectory: self.nav_trail.clone(),
                plan: self.nav_plan.clone(),
                pose: scene
                    .pose
                    .as_ref()
                    .map(|pose| [pose.x as f32, pose.y as f32, 0.08]),
                goal: scene.goal.map(|(point, _)| [point[0], point[1], 0.08]),
                floor: scene.grid.clone(),
            },
        );
    }

    fn metrics(&self, cx: &mut Cx, metrics: [(&str, String); 3]) {
        let fields = [
            (ids!(first_label), ids!(first_value)),
            (ids!(second_label), ids!(second_value)),
            (ids!(third_label), ids!(third_value)),
        ];
        for ((label, value), (label_path, value_path)) in metrics.into_iter().zip(fields) {
            update_label(cx, &self.root, label_path, label);
            update_label(cx, &self.root, value_path, &value);
        }
    }

    fn theme(&mut self, cx: &mut Cx) {
        use Themed::{Bg, Both, Text};
        let light = frame::light_mode();
        self.cloud.theme(cx, light);
        let key = (light, self.filter, self.selected);
        if self.themed == Some(key) {
            return;
        }
        self.themed = Some(key);
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(run_list), Bg),
                (ids!(run_header), Bg),
                (ids!(no_details), Bg),
                (ids!(first_metric), Bg),
                (ids!(second_metric), Bg),
                (ids!(third_metric), Bg),
                (ids!(list_heading), Text),
                (ids!(run_count), Text),
                (ids!(replay_type), Text),
                (ids!(nav_type), Text),
                (ids!(empty_list), Text),
                (ids!(tools_heading), Text),
                (ids!(tools_note), Text),
                (ids!(run_batch), Both),
                (ids!(run_nav_batch), Both),
                (ids!(run_evo), Both),
                (ids!(export_run), Both),
                (ids!(detail_heading), Text),
                (ids!(run_name), Text),
                (ids!(run_source), Text),
                (ids!(run_note), Text),
                (ids!(no_details_heading), Text),
                (ids!(no_details_note), Text),
                (ids!(first_label), Text),
                (ids!(first_value), Text),
                (ids!(second_label), Text),
                (ids!(second_value), Text),
                (ids!(third_label), Text),
                (ids!(third_value), Text),
                (ids!(refresh_runs), Both),
                (ids!(historical_panel), Bg),
                (ids!(historical_title), Text),
                (ids!(plot_caption), Text),
                (ids!(empty_chart), Text),
                (ids!(batch_panel), Bg),
                (ids!(batch_heading), Text),
                (ids!(batch_status), Text),
                (ids!(batch_scene_label), Text),
                (ids!(batch_slam_label), Text),
                (ids!(batch_count_label), Text),
                (ids!(batch_speed_label), Text),
                (ids!(batch_history_heading), Text),
                (ids!(batch_result), Text),
                (ids!(batch_save_maps), Both),
                (ids!(start_batch), Both),
                (ids!(cancel_batch), Both),
                (ids!(refresh_batch), Both),
                (ids!(open_batch_run), Both),
                (ids!(nav_batch_panel), Bg),
                (ids!(nav_batch_heading), Text),
                (ids!(nav_batch_status), Text),
                (ids!(nav_batch_map_label), Text),
                (ids!(nav_batch_variant_label), Text),
                (ids!(nav_batch_goals), Text),
                (ids!(nav_batch_localizer_label), Text),
                (ids!(nav_batch_count_label), Text),
                (ids!(nav_batch_speed_label), Text),
                (ids!(nav_batch_history_label), Text),
                (ids!(nav_batch_result), Text),
                (ids!(refresh_nav_batch), Both),
                (ids!(start_nav_batch), Both),
                (ids!(cancel_nav_batch), Both),
                (ids!(open_nav_batch_run), Both),
            ],
            light,
        );
        for (path, filter) in FILTERS {
            frame::sync_nav_button(
                cx,
                &self.root.widget(cx, path),
                self.filter == filter,
                light,
            );
        }
        for (path, run) in RUNS {
            frame::sync_nav_button(
                cx,
                &self.root.widget(cx, path),
                self.selected == Some(run),
                light,
            );
        }
    }
}

fn has_navigation_data(scene: &NavScene) -> bool {
    scene.grid.is_some()
        || scene.pose.is_some()
        || scene.goal.is_some()
        || !scene.trail.is_empty()
        || !scene.plan.is_empty()
        || !scene.map_cloud.is_empty()
        || !scene.cloud.is_empty()
        || !scene.scan_xyz.is_empty()
}

fn path_length(points: &[[f32; 2]]) -> String {
    if points.len() < 2 {
        return "—".into();
    }
    let length: f64 = points
        .windows(2)
        .map(|pair| {
            let [x0, y0] = pair[0];
            let [x1, y1] = pair[1];
            (f64::from(x1) - f64::from(x0)).hypot(f64::from(y1) - f64::from(y0))
        })
        .sum();
    format!("{length:.2} m")
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_plugin_dviz::DvizPlugin;

    #[test]
    fn navigation_filter_reports_the_current_trail_and_plan_until_disconnect() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let root = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            DvizPlugin.register(vm);
            crate::viewport::script_mod(vm);
            crate::cloud_panel::script_mod(vm);
            script_mod(vm);
            let value = script_eval!(vm, {mod.widgets.SlamEvaluationPage{}});
            WidgetRef::script_from_value(vm, value)
        });
        let mut page = EvaluationPage::new(&cx, root.clone());
        let mut snapshot = SessionSnapshot {
            connected: true,
            ..SessionSnapshot::default()
        };
        snapshot.robot_nav.insert(
            "rover".into(),
            Arc::new(NavScene {
                trail: vec![[0.0, 0.0], [3.0, 4.0], [3.0, 6.0]],
                plan: vec![[3.0, 6.0], [3.0, 8.5]],
                ..NavScene::default()
            }),
        );
        page.sync(&mut cx, &snapshot);
        assert_eq!(root.label(&cx, ids!(run_count)).text(), "2 entries");
        let filter = root.button(&cx, ids!(filter_navigation));
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                filter.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(page.handle_actions(&mut cx, &actions));
        page.sync(&mut cx, &snapshot);
        assert!(!root.widget(&cx, ids!(replay_run)).visible());
        assert!(root.widget(&cx, ids!(nav_run)).visible());
        assert_eq!(
            root.label(&cx, ids!(run_source)).text(),
            "Navigation · rover"
        );
        assert_eq!(root.label(&cx, ids!(first_value)).text(), "3");
        assert_eq!(root.label(&cx, ids!(second_value)).text(), "7.00 m");
        assert_eq!(root.label(&cx, ids!(third_value)).text(), "2.50 m");

        snapshot.connected = false;
        page.sync(&mut cx, &snapshot);
        assert!(root.widget(&cx, ids!(no_details)).visible());
        assert!(!root.widget(&cx, ids!(run_details)).visible());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }
}
