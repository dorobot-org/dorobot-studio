use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;
use std::time::Instant;
use std::{path::Path, sync::Arc};

use crate::nav_service::{Api, Task};
use dorobot_studio_core::i18n::Language;

#[path = "mapping_runtime.rs"]
mod runtime;
use crate::cloud_panel::CloudPanel;
use crate::mapping_client::{MappingClient, MappingSnapshot, MappingStatus};
use crate::replay::Replay;
use crate::viewport::CloudScene;
use runtime::{Event as RunEvent, MappingRuntime};

#[path = "service_mapping.rs"]
pub(crate) mod backend;
#[path = "mapping_drive.rs"]
mod drive;
#[path = "slam_parameters.rs"]
pub(crate) mod params;

use backend::{NamedOption, SlamOption, Snapshot, Stack, Stream};
use drive::DrivePad;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let DrivePadBase = #(DrivePad::register_widget(vm))
    let Heading = mod.widgets.DvizLabel{padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
    let Rule = mod.widgets.SolidView{width: Fill height: 1.0 draw_bg +: {color: #xC9D2DF60}}

    mod.widgets.SlamMappingPage = View{width: Fill height: Fill flow: Down spacing: 10.0
        View{width: Fill height: Fit flow: Down spacing: 3.0
            mapping_title := mod.widgets.DvizLabel{text: "Mapping"
                draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
            mapping_summary := mod.widgets.DvizLabel{text: "Waiting for mapping data"}
        }
        View{width: Fill height: Fill flow: Right spacing: 10.0
            mapping_viewport := mod.widgets.SlamCloudPanel{}
            mapping_inspector := mod.widgets.ux.Card{
                width: 276.0 height: Fill flow: Down padding: Inset{left: 14.0 right: 6.0 top: 14.0 bottom: 14.0}
                draw_bg +: {border_radius: 13.0}
                native_mapping := ScrollYView{width: Fill height: Fill flow: Down spacing: 8.0 padding: Inset{right: 8.0}
                    local_mapping := View{visible: false width: Fill height: Fit flow: Down spacing: 8.0
                        local_title := Heading{text: "Local mapping"}
                        local_algorithm_label := mod.widgets.DvizLabel{text: "SLAM algorithm"}
                        local_algorithm := mod.widgets.SlamInspectorSelect{labels: ["FAST-LIO", "Super-LIO"]}
                        local_source_label := mod.widgets.DvizLabel{text: "Data source"}
                        local_source := mod.widgets.SlamInspectorSelect{labels: ["Recording", "Live sensors"]}
                        local_name_row := View{width: Fill height: Fit flow: Down spacing: 4.0
                            local_name_label := mod.widgets.DvizLabel{text: "Map name (optional)"}
                            local_name := TextInput{width: Fill height: 30.0 empty_text: "Auto"}
                        }
                        local_confirm_row := View{width: Fill height: Fit flow: Down spacing: 4.0 visible: false
                            local_notice := mod.widgets.DvizLabel{width: Fill max_lines: 5 text: ""
                                draw_text +: {wrap: Words}}
                            local_confirm := TextInput{width: Fill height: 30.0 empty_text: "LIVE…"}
                        }
                        View{width: Fill height: Fit flow: Right spacing: 6.0
                            local_start := mod.widgets.ux.PrimaryButton{width: Fill text: "Start SLAM" enabled: false}
                            local_stop := mod.widgets.ux.ToolButton{width: Fill text: "Stop & save" enabled: false}
                        }
                        local_status := mod.widgets.DvizLabel{width: Fill max_lines: 7 text: ""
                            draw_text +: {wrap: Words text_style: mod.widgets.ux.TEXT_BODY{font_size: 10.0}}}
                        Rule{}
                    }
                    source_title := Heading{text: "Mapping source"}
                    endpoint_label := mod.widgets.DvizLabel{text: "Publisher endpoint"}
                    mapping_endpoint := TextInput{width: Fill height: 32.0 empty_text: "tcp/<robot>:7461"}
                    robot_label := mod.widgets.DvizLabel{text: "Robot ID"}
                    mapping_robot := TextInput{width: Fill height: 32.0 text: "tracer"}
                    live_connect := mod.widgets.ux.PrimaryButton{width: Fill text: "Connect live"}
                    mapping_disconnect := mod.widgets.ux.ToolButton{width: Fill text: "Disconnect"}
                    start_replay := mod.widgets.ux.ToolButton{width: Fill text: "Play demo replay"}
                    source_details := mod.widgets.DvizLabel{width: Fill max_lines: 5 text: ""}
                }
                service_mapping := View{width: Fill height: Fill visible: false
                    ScrollYView{width: Fill height: Fill flow: Down spacing: 8.0 padding: Inset{right: 8.0}
                        sim_heading := Heading{text: "Simulation"}
                        scene_picker := mod.widgets.SlamInspectorSelect{labels: ["Loading scenes…"]}
                        sim_toggle := mod.widgets.ux.PrimaryButton{width: Fill text: "Start simulation" enabled: false}
                        scene_import_open := mod.widgets.ux.ToolButton{width: Fill text: "Import scene" enabled: false}
                        scene_import_fields := View{width: Fill height: Fit flow: Down spacing: 5.0 visible: false
                            scene_import_name := TextInput{width: Fill height: 30.0 empty_text: "Scene name"}
                            scene_import_path := TextInput{width: Fill height: 30.0 empty_text: "Absolute .sdf or .zip path"}
                            scene_spawn_label := mod.widgets.DvizLabel{width: Fill text: "Spawn x, y, z (m) and yaw (°)"}
                            scene_import_spawn := TextInput{width: Fill height: 30.0 empty_text: "0, 0, 0.1, 0"}
                            scene_import_submit := mod.widgets.ux.PrimaryButton{width: Fill text: "Upload scene"}
                            scene_import_status := mod.widgets.DvizLabel{width: Fill max_lines: 3 text: "" draw_text +: {wrap: Words}}
                        }
                        Rule{}
                        slam_heading := Heading{text: "SLAM algorithm"}
                        slam_picker := mod.widgets.SlamInspectorSelect{labels: ["Waiting for SLAM algorithms…"]}
                        slam_toggle := mod.widgets.ux.PrimaryButton{width: Fill text: "Start SLAM" enabled: false}
                        mapping_parameters := mod.widgets.SlamParameters{}
                        Rule{}
                        manual_drive := DrivePadBase{width: Fill height: Fit flow: Down spacing: 8.0
                            drive_title := Heading{text: "Simulation drive"}
                            drive_status := mod.widgets.DvizLabel{width: Fill max_lines: 4 text: ""
                                draw_text +: {wrap: Words text_style: mod.widgets.ux.TEXT_BODY{font_size: 10.0}}}
                            drive_unlock := mod.widgets.ux.ToolButton{width: Fill text: "Unlock teleop" visible: false enabled: false}
                            View{width: Fill height: Fit flow: Right spacing: 8.0
                                drive_forward := mod.widgets.ux.ToolButton{width: Fill text: "Forward" enabled: false}
                                drive_reverse := mod.widgets.ux.ToolButton{width: Fill text: "Reverse" enabled: false}
                            }
                            View{width: Fill height: Fit flow: Right spacing: 8.0
                                drive_left := mod.widgets.ux.ToolButton{width: Fill text: "Turn left" enabled: false}
                                drive_right := mod.widgets.ux.ToolButton{width: Fill text: "Turn right" enabled: false}
                            }
                        }
                        route_heading := Heading{text: "Waypoint route"}
                        route_toggle := mod.widgets.ux.ToolButton{width: Fill text: "Start waypoint route" enabled: false}
                        route_status := mod.widgets.DvizLabel{width: Fill text: "" visible: false}
                        Rule{}
                        save_heading := Heading{text: "Map output"}
                        map_name := TextInput{width: Fill height: 32.0 empty_text: "Map name"}
                        nav_save := mod.widgets.ux.ToolButton{width: Fill text: "Save map" enabled: false}
                        nav_note := mod.widgets.DvizLabel{width: Fill max_lines: 5 text: "" visible: false
                            draw_text +: {wrap: Words}}
                    }
                }
            }
        }
    }
}

pub(crate) struct MappingPanel {
    pub(crate) offline: bool,
    root: WidgetRef,
    cloud: CloudPanel,
    source: Source,
    displayed: Option<Arc<MappingSnapshot>>,
    themed: Option<(f64, u64)>,
    online: Option<OnlineMapping>,
    local: LocalMapping,
}

#[derive(Default)]
struct LocalMapping {
    runtime: MappingRuntime,
    expected_run: Option<String>,
    message: String,
    labels: Option<(Language, u64)>,
    live: bool,
    odom: Option<Instant>,
}

#[derive(Default)]
struct OnlineMapping {
    connection: u64,
    stream: Option<Stream>,
    snapshot: Snapshot,
    presets: Vec<NamedOption>,
    slams: Vec<SlamOption>,
    list_task: Task<Vec<NamedOption>>,
    command: Task<()>,
    parameters: params::Editor,
    import_open: bool,
    import_task: Task<NamedOption>,
    import_status: String,
    error: Option<String>,
}

enum Source {
    Idle,
    Live(MappingClient),
    Replay { started: Instant, replay: Replay },
}

impl MappingPanel {
    pub(crate) fn new(cx: &Cx, root: WidgetRef) -> Self {
        let cloud = CloudPanel::new(root.widget(cx, ids!(mapping_viewport)));
        Self {
            offline: false,
            root,
            cloud,
            source: Source::Idle,
            displayed: None,
            themed: None,
            online: None,
            local: LocalMapping::default(),
        }
    }

    pub(crate) fn local_active(&self) -> bool {
        self.local.runtime.active()
    }

    pub(crate) fn suspend(&mut self, cx: &mut Cx) {
        // A confirmation is valid only while this panel remains in view.
        if self.local.runtime.configured() {
            self.root
                .text_input(cx, ids!(local_confirm))
                .set_text(cx, "");
        }
        self.set_drive_source(cx, None);
        if let Some(online) = &mut self.online {
            online.stream = None;
        }
        self.cloud.suspend(cx);
    }

    pub(crate) fn is_replay(&self) -> bool {
        matches!(self.source, Source::Replay { .. })
    }

    pub(crate) fn leave_replay(&mut self, cx: &mut Cx) {
        if self.is_replay() {
            self.select(cx, Source::Idle);
        }
    }

    fn theme(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        let style = (light, cx.reload_generation);
        self.cloud.theme(cx, light);
        if self.themed != Some(style) {
            self.themed = Some(style);
            frame::apply_light(
                cx,
                &self.root,
                &[
                    (ids!(mapping_title), Themed::Text),
                    (ids!(mapping_summary), Themed::Text),
                    (ids!(local_title), Themed::Text),
                    (ids!(local_algorithm_label), Themed::Text),
                    (ids!(local_source_label), Themed::Text),
                    (ids!(local_name_label), Themed::Text),
                    (ids!(local_notice), Themed::Text),
                    (ids!(local_status), Themed::Text),
                    (ids!(local_source), Themed::Both),
                    (ids!(local_algorithm), Themed::Both),
                    (ids!(local_start), Themed::Both),
                    (ids!(local_stop), Themed::Both),
                    (ids!(source_title), Themed::Text),
                    (ids!(endpoint_label), Themed::Text),
                    (ids!(robot_label), Themed::Text),
                    (ids!(source_details), Themed::Text),
                    (ids!(mapping_inspector), Themed::Bg),
                    (ids!(live_connect), Themed::Both),
                    (ids!(mapping_disconnect), Themed::Both),
                    (ids!(start_replay), Themed::Both),
                    (ids!(sim_heading), Themed::Text),
                    (ids!(scene_picker), Themed::Both),
                    (ids!(slam_heading), Themed::Text),
                    (ids!(slam_picker), Themed::Both),
                    (ids!(drive_title), Themed::Text),
                    (ids!(drive_status), Themed::Text),
                    (ids!(drive_unlock), Themed::Both),
                    (ids!(drive_forward), Themed::Both),
                    (ids!(drive_reverse), Themed::Both),
                    (ids!(drive_left), Themed::Both),
                    (ids!(drive_right), Themed::Both),
                    (ids!(route_heading), Themed::Text),
                    (ids!(route_status), Themed::Text),
                    (ids!(save_heading), Themed::Text),
                    (ids!(sim_toggle), Themed::Both),
                    (ids!(scene_import_open), Themed::Both),
                    (ids!(scene_spawn_label), Themed::Text),
                    (ids!(scene_import_submit), Themed::Both),
                    (ids!(scene_import_status), Themed::Text),
                    (ids!(slam_toggle), Themed::Both),
                    (ids!(route_toggle), Themed::Both),
                    (ids!(nav_save), Themed::Both),
                    (ids!(nav_note), Themed::Text),
                ],
                light,
            );
            params::Editor::theme(cx, &self.root.widget(cx, ids!(mapping_parameters)), light);
        }
    }

    fn sync(&mut self, cx: &mut Cx) {
        self.theme(cx);
        match &mut self.source {
            Source::Idle => {}
            Source::Replay { started, replay } => {
                if let Some(frame) = replay.seek(started.elapsed()) {
                    let detail = if frame.finished {
                        "Demo replay complete"
                    } else {
                        "Demo replay"
                    };
                    update_label(
                        cx,
                        &self.root,
                        ids!(mapping_summary),
                        &format!(
                            "{detail} · {} map points · {} trajectory samples",
                            frame.map.len(),
                            frame.path.len(),
                        ),
                    );
                    self.cloud.show(
                        cx,
                        CloudScene {
                            map: frame.map,
                            scan: frame.scan,
                            trajectory: frame.path,
                            pose: Some(frame.pose),
                            ..CloudScene::default()
                        },
                    );
                }
            }
            Source::Live(client) => {
                let status = client.status();
                let local = self.local.expected_run.is_some();
                let zh = local && matches!(self.local.labels, Some((Language::Chinese, _)));
                let status_text = match status {
                    MappingStatus::Live if local && !self.local.live => {
                        if zh {
                            "录制回放"
                        } else {
                            "Recorded mapping"
                        }
                    }
                    MappingStatus::Live if zh => "实车点云预览",
                    MappingStatus::Connecting | MappingStatus::Waiting if zh => "等待本次点云",
                    MappingStatus::Recovering if zh => "正在恢复预览",
                    MappingStatus::Stale if zh => "预览数据已中断",
                    MappingStatus::Error if zh => "预览连接失败",
                    MappingStatus::Connecting => "Connecting to the mapping publisher",
                    MappingStatus::Waiting => "Waiting for a mapping run",
                    MappingStatus::Live => "Mapping live",
                    MappingStatus::Recovering => "Recovering map snapshot",
                    MappingStatus::Stale => "Mapping stream is stale",
                    MappingStatus::Error => "Mapping connection failed",
                };
                if let Some(snapshot) = client.snapshot() {
                    if self
                        .local
                        .expected_run
                        .as_ref()
                        .is_some_and(|id| id != &snapshot.identity.run_id)
                    {
                        if self.displayed.take().is_some() {
                            self.cloud.show(cx, CloudScene::default());
                        }
                        update_label(
                            cx,
                            &self.root,
                            ids!(mapping_summary),
                            "Waiting for this mapping run",
                        );
                        return;
                    }
                    let run: String = snapshot.identity.run_id.chars().take(12).collect();
                    update_label(
                        cx,
                        &self.root,
                        ids!(mapping_summary),
                        &format!(
                            "{status_text} · {} · {} / {} {}",
                            snapshot.identity.robot_id,
                            snapshot.map.len(),
                            snapshot.metadata.point_budget,
                            if zh { "个预览点" } else { "map points" },
                        ),
                    );
                    update_label(
                        cx,
                        &self.root,
                        ids!(source_details),
                        &format!(
                            "{} · {}\nRun {run} · Revision {}\nScan {:.1} Hz · Odometry {:.1} Hz\nVoxel {:.2} m · Updated {:.1} s ago",
                            snapshot.metadata.profile,
                            snapshot.identity.frame,
                            snapshot.identity.revision,
                            snapshot.metadata.cloud_hz,
                            snapshot.metadata.odom_hz,
                            snapshot.metadata.voxel_size,
                            snapshot.age().as_secs_f32(),
                        ),
                    );
                    let changed = self
                        .displayed
                        .as_ref()
                        .is_none_or(|previous| !Arc::ptr_eq(previous, &snapshot));
                    if changed {
                        self.cloud.show(
                            cx,
                            CloudScene {
                                map: snapshot.map.clone(),
                                scan: snapshot.scan.clone(),
                                trajectory: snapshot.path.clone(),
                                pose: snapshot.pose.as_ref().map(|pose| pose.position),
                                ..CloudScene::default()
                            },
                        );
                        self.displayed = Some(snapshot);
                    }
                } else {
                    update_label(cx, &self.root, ids!(mapping_summary), status_text);
                    update_label(
                        cx,
                        &self.root,
                        ids!(source_details),
                        &client.last_error().unwrap_or_default(),
                    );
                    if self.displayed.take().is_some() {
                        self.cloud.show(cx, CloudScene::default());
                    }
                }
            }
        }
    }

    pub(crate) fn sync_nav(&mut self, cx: &mut Cx, api: Option<&Api>, language: Language) {
        // A new Nav connection must never hide the stop button of an owned run.
        let api = api.filter(|_| !self.local.runtime.active());
        let Some(api) = api else {
            if self.online.take().is_some() {
                self.set_drive_source(cx, None);
                self.root
                    .widget(cx, ids!(native_mapping))
                    .set_visible(cx, true);
                self.root
                    .widget(cx, ids!(service_mapping))
                    .set_visible(cx, false);
                self.displayed = None;
                self.cloud.show(cx, CloudScene::default());
                update_label(
                    cx,
                    &self.root,
                    ids!(mapping_summary),
                    "Waiting for mapping data",
                );
            }
            if self.local.runtime.configured() {
                self.sync_local(cx, language);
            } else if self.offline {
                self.show_preview_inputs(cx, false);
                update_label(
                    cx,
                    &self.root,
                    ids!(source_details),
                    if language == Language::Chinese {
                        "未配置离线建图启动器"
                    } else {
                        "Offline mapping launcher unavailable"
                    },
                );
            }
            self.sync(cx);
            return;
        };
        if self
            .online
            .as_ref()
            .is_none_or(|online| online.connection != api.id())
        {
            self.online = Some(OnlineMapping {
                connection: api.id(),
                ..OnlineMapping::default()
            });
            set_options(
                cx,
                &self.root.drop_down(cx, ids!(scene_picker)),
                std::iter::empty(),
                "Loading scenes…",
            );
            set_options(
                cx,
                &self.root.drop_down(cx, ids!(slam_picker)),
                std::iter::empty(),
                "Waiting for SLAM algorithms…",
            );
            self.root
                .widget(cx, ids!(native_mapping))
                .set_visible(cx, false);
            self.root
                .widget(cx, ids!(service_mapping))
                .set_visible(cx, true);
            self.cloud.show(cx, CloudScene::default());
        }
        self.theme(cx);
        let online = self.online.as_mut().unwrap();
        if online.stream.is_none() {
            online.stream = Some(Stream::start(api));
            let api = api.clone();
            online
                .list_task
                .spawn(move || api.get("/api/mapping/presets"));
        }
        online.snapshot = online.stream.as_ref().unwrap().snapshot();
        if let Some(result) = online.list_task.poll() {
            match result {
                Ok(presets) => {
                    let picker = self.root.drop_down(cx, ids!(scene_picker));
                    let selected = online
                        .presets
                        .get(picker.selected_item())
                        .map(|preset| &preset.name);
                    let index = selected
                        .and_then(|name| presets.iter().position(|preset| &preset.name == name))
                        .unwrap_or(0);
                    set_options(
                        cx,
                        &picker,
                        presets.iter().map(NamedOption::label),
                        "No simulation scenes",
                    );
                    picker.set_selected_item(cx, index);
                    online.presets = presets;
                }
                Err(error) => online.error = Some(error),
            }
        }
        if let Some(result) = online.command.poll() {
            online.error = result.err();
        }
        online.sync_import(cx, &self.root);
        online.render(cx, &self.root);
        let parameter_context = online.parameter_context(cx, &self.root);
        online.parameters.sync(
            cx,
            &self.root.widget(cx, ids!(mapping_parameters)),
            api,
            parameter_context,
        );
        self.cloud.show(cx, online.snapshot.scene.clone());
        let drive = online
            .ready()
            .then(|| online.stream.as_ref().unwrap().manual_drive(api));
        self.set_drive_source(cx, drive);
    }

    fn set_drive_source(&self, cx: &mut Cx, source: Option<backend::DriveSource>) {
        if let Some(mut pad) = self
            .root
            .widget(cx, ids!(manual_drive))
            .borrow_mut::<DrivePad>()
        {
            pad.set_source(cx, source);
        }
    }

    pub(crate) fn nav_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        api: Option<&Api>,
    ) -> bool {
        if self.local.runtime.active() {
            return self.handle_actions(cx, actions);
        }
        let Some(api) = api else {
            return if self.online.is_none() {
                self.handle_actions(cx, actions)
            } else {
                self.cloud.handle_actions(cx, actions)
            };
        };
        let cloud_changed = self.cloud.handle_actions(cx, actions);
        let Some(online) = self
            .online
            .as_mut()
            .filter(|online| online.connection == api.id() && online.stream.is_some())
        else {
            return cloud_changed;
        };
        if online.snapshot.connected
            && online.parameters.actions(
                cx,
                &self.root.widget(cx, ids!(mapping_parameters)),
                actions,
                api,
            )
        {
            return true;
        }
        if online.import_actions(cx, &self.root, actions, api) {
            return true;
        }
        if !online.ready() {
            return cloud_changed;
        }
        if self.root.button(cx, ids!(drive_unlock)).clicked(actions)
            && online
                .stream
                .as_ref()
                .is_some_and(|stream| stream.manual_drive(api).can_unlock())
        {
            online.error = None;
            let api = api.for_actions();
            online.command.spawn(move || {
                api.post::<serde_json::Value>("/api/teleop/unlock", &[], None)
                    .map(|_| ())
            });
            return true;
        }
        let api = api.clone();
        let preset = online
            .preset(cx, &self.root)
            .map(|entry| entry.name.clone());
        let stack = [
            (ids!(sim_toggle), online.sim_action(), preset),
            (ids!(slam_toggle), online.slam_action(cx, &self.root), None),
            (
                ids!(route_toggle),
                online.route_action(cx, &self.root),
                None,
            ),
        ]
        .into_iter()
        .find_map(|(button, stack, preset)| {
            let stack = stack?;
            self.root
                .button(cx, button)
                .clicked(actions)
                .then_some((stack.clone(), preset))
        });
        if let Some((stack, preset)) = stack {
            if let Some(mut pad) = self
                .root
                .widget(cx, ids!(manual_drive))
                .borrow_mut::<DrivePad>()
            {
                pad.release(cx);
            }
            online.error = None;
            online.command.spawn(move || {
                backend::set_stack(
                    &api,
                    &stack.name,
                    stack.running(),
                    "mapping",
                    preset.as_deref(),
                    None,
                )
            });
            return true;
        }
        if online.can_save() && self.root.button(cx, ids!(nav_save)).clicked(actions) {
            let name = self.root.text_input(cx, ids!(map_name)).text();
            online.error = None;
            online.command.spawn(move || backend::save(&api, &name));
            return true;
        }
        cloud_changed
            || self
                .root
                .drop_down(cx, ids!(scene_picker))
                .changed(actions)
                .is_some()
            || self
                .root
                .drop_down(cx, ids!(slam_picker))
                .changed(actions)
                .is_some()
    }

    fn start_local(&mut self, cx: &mut Cx) {
        let algorithm = match self
            .root
            .drop_down(cx, ids!(local_algorithm))
            .selected_item()
        {
            0 => "fast_lio",
            1 => "super_lio",
            _ => return,
        };
        let confirm = self.root.text_input(cx, ids!(local_confirm));
        let source = match self.root.drop_down(cx, ids!(local_source)).selected_item() {
            0 => "replay",
            1 if !self.offline && !self.local.runtime.demo() && confirm.text().trim() == "LIVE" => {
                "live"
            }
            _ => return,
        };
        confirm.set_text(cx, "");
        let name = self.root.text_input(cx, ids!(local_name)).text();
        if let Err(error) = self.local.runtime.start(algorithm, source, name.trim()) {
            self.local.message = error;
            return;
        }
        self.local.expected_run = None;
        self.local.live = source == "live";
        self.local.odom = None;
        self.select(cx, Source::Idle);
        self.local.message = if source == "live" {
            "Starting sensor capture…"
        } else {
            "Opening recording…"
        }
        .into();
    }

    fn show_preview_inputs(&self, cx: &mut Cx, visible: bool) {
        for id in [
            ids!(source_title),
            ids!(endpoint_label),
            ids!(mapping_endpoint),
            ids!(robot_label),
            ids!(mapping_robot),
            ids!(live_connect),
            ids!(mapping_disconnect),
        ] {
            self.root.widget(cx, id).set_visible(cx, visible);
        }
    }

    fn sync_local(&mut self, cx: &mut Cx, language: Language) {
        let zh = language == Language::Chinese;
        let tr = |en, cn| if zh { cn } else { en };
        self.root
            .widget(cx, ids!(local_mapping))
            .set_visible(cx, true);
        let key = (language, cx.reload_generation);
        if self.local.labels != Some(key) {
            self.local.labels = Some(key);
            for (id, text) in [
                (ids!(local_title), tr("Local mapping", "本机建图")),
                (ids!(source_title), tr("External preview", "外部建图预览")),
                (ids!(endpoint_label), tr("Publisher endpoint", "发布端地址")),
                (ids!(robot_label), tr("Robot ID", "机器人 ID")),
                (ids!(local_algorithm_label), tr("SLAM algorithm", "建图算法")),
                (ids!(local_source_label), tr("Data source", "数据来源")),
                (ids!(local_name_label), tr("Map name (optional)", "地图名称（可选）")),
                (ids!(local_notice), tr("At the robot, confirm it is stationary and the LiDAR is exclusively available. Type LIVE.", "请在车旁确认车辆已停稳、雷达由本机独占，再输入 LIVE。")),
            ] {
                update_label(cx, &self.root, id, text);
            }
            let source = self.root.drop_down(cx, ids!(local_source));
            let selected = source.selected_item();
            source.set_labels(
                cx,
                vec![
                    tr("Recording", "录制数据").into(),
                    tr("Live sensors", "实车雷达与 IMU").into(),
                ],
            );
            source.set_selected_item(cx, selected);
        }
        while let Some(event) = self.local.runtime.poll() {
            self.local.message = match event {
                RunEvent::Ready {
                    endpoint,
                    robot,
                    run_id,
                } => {
                    self.local.expected_run = Some(run_id);
                    match MappingClient::connect(&endpoint, &robot) {
                        Ok(client) => {
                            self.select(cx, Source::Live(client));
                            String::new()
                        }
                        Err(error) => {
                            self.local.runtime.stop();
                            error
                        }
                    }
                }
                RunEvent::Status(message) if message == "odom_ok" || message == "odom_waiting" => {
                    self.local.odom = (message == "odom_ok").then(Instant::now);
                    String::new()
                }
                RunEvent::Status(message) => message,
                RunEvent::Saved(path) => {
                    self.source = Source::Idle;
                    self.local.expected_run = None;
                    let count = self.displayed.as_ref().map_or(0, |s| s.map.len());
                    let text = if count == 0 {
                        tr("Map saved without preview", "地图已保存，未收到点云预览").to_owned()
                    } else if zh {
                        format!("建图完成 · 预览点数 {count}")
                    } else {
                        format!("Mapping complete · {count} preview points")
                    };
                    update_label(cx, &self.root, ids!(mapping_summary), &text);
                    update_label(cx, &self.root, ids!(source_details), "");
                    format!("{}\n{path}", tr("Saved", "已保存"))
                }
                RunEvent::Failed(error) => {
                    self.source = Source::Idle;
                    self.local.expected_run = None;
                    update_label(
                        cx,
                        &self.root,
                        ids!(mapping_summary),
                        tr("Map not confirmed", "未确认地图保存成功"),
                    );
                    format!("{} · {error}", tr("Failed", "失败"))
                }
            };
        }
        let busy = self.local.runtime.active();
        let stopping = self.local.runtime.stopping();
        let live = self.root.drop_down(cx, ids!(local_source)).selected_item() == 1;
        let demo = self.offline || self.local.runtime.demo();
        let confirmed = !live
            || (!demo && self.root.text_input(cx, ids!(local_confirm)).text().trim() == "LIVE");
        self.root
            .drop_down(cx, ids!(local_algorithm))
            .set_disabled_items(cx, vec![busy; 2]);
        self.root
            .drop_down(cx, ids!(local_source))
            .set_disabled_items(cx, vec![busy, busy || demo]);
        self.root
            .widget(cx, ids!(local_confirm_row))
            .set_visible(cx, live && !busy && !demo);
        self.root
            .widget(cx, ids!(local_name_row))
            .set_visible(cx, !busy);
        set_button(
            cx,
            &self.root,
            ids!(local_start),
            if busy {
                tr("Mapping…", "建图中…")
            } else {
                tr("Start SLAM", "开始建图")
            },
            !busy && confirmed,
        );
        set_button(
            cx,
            &self.root,
            ids!(local_stop),
            tr("Stop & save", "停止并保存"),
            busy && !stopping,
        );
        self.show_preview_inputs(cx, !busy && !self.offline);
        self.root
            .widget(cx, ids!(start_replay))
            .set_visible(cx, !busy);
        for (id, text) in [
            (ids!(live_connect), tr("Connect live", "连接预览")),
            (ids!(mapping_disconnect), tr("Disconnect", "断开连接")),
            (ids!(start_replay), tr("Play demo replay", "播放演示数据")),
        ] {
            set_button(cx, &self.root, id, text, !busy);
        }
        let message = if stopping {
            tr("Finishing map…", "正在停止并核实地图…")
        } else if self.local.expected_run.is_some() {
            let current = matches!(&self.source, Source::Live(client)
                if client.status() == MappingStatus::Live && client.snapshot().is_some_and(|snapshot|
                    Some(&snapshot.identity.run_id) == self.local.expected_run.as_ref() && !snapshot.map.is_empty()));
            if !current {
                tr(
                    "Waiting for current point cloud…",
                    "等待本次建图的点云更新…",
                )
            } else if !self.local.live {
                tr("Recording · no hardware", "录制回放 · 未连接实车")
            } else if self
                .local
                .odom
                .is_some_and(|t| t.elapsed().as_secs_f32() < 1.5)
            {
                tr(
                    "Odometry updating · 5 min limit",
                    "里程计持续更新 · 最长 5 分钟",
                )
            } else {
                tr("Odometry not ready", "里程计未就绪或已中断")
            }
        } else {
            &self.local.message
        };
        update_label(cx, &self.root, ids!(local_status), message);
    }

    fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if self.local.runtime.configured() {
            if self.local.runtime.active() {
                if self.root.button(cx, ids!(local_stop)).clicked(actions) {
                    self.local.runtime.stop();
                    return true;
                }
                return self.cloud.handle_actions(cx, actions);
            }
            if self
                .root
                .drop_down(cx, ids!(local_source))
                .changed(actions)
                .is_some()
            {
                self.root
                    .text_input(cx, ids!(local_confirm))
                    .set_text(cx, "");
                return true;
            }
            if self.root.button(cx, ids!(local_start)).clicked(actions) {
                self.start_local(cx);
                return true;
            }
        }
        if !self.offline && self.root.button(cx, ids!(live_connect)).clicked(actions) {
            let endpoint = self.root.text_input(cx, ids!(mapping_endpoint)).text();
            let robot = self.root.text_input(cx, ids!(mapping_robot)).text();
            match MappingClient::connect(&endpoint, &robot) {
                Ok(client) => self.select(cx, Source::Live(client)),
                Err(error) => {
                    self.select(cx, Source::Idle);
                    update_label(cx, &self.root, ids!(source_details), &error);
                }
            }
            return true;
        }
        if self
            .root
            .button(cx, ids!(mapping_disconnect))
            .clicked(actions)
        {
            self.select(cx, Source::Idle);
            return true;
        }
        if self.root.button(cx, ids!(start_replay)).clicked(actions) {
            self.select(
                cx,
                Source::Replay {
                    started: Instant::now(),
                    replay: Replay::default(),
                },
            );
            return true;
        }
        self.cloud.handle_actions(cx, actions)
    }

    fn select(&mut self, cx: &mut Cx, source: Source) {
        self.local.message.clear();
        self.source = source;
        self.displayed = None;
        self.cloud.show(cx, CloudScene::default());
        update_label(cx, &self.root, ids!(source_details), "");
        update_label(
            cx,
            &self.root,
            ids!(mapping_summary),
            "Waiting for mapping data",
        );
        self.sync(cx);
    }
}

impl OnlineMapping {
    fn render(&mut self, cx: &mut Cx, root: &WidgetRef) {
        let slams: Vec<_> = self
            .snapshot
            .mapping
            .slam_options
            .iter()
            .filter(|option| option.supports("sim") && self.snapshot.stack(&option.name).is_some())
            .cloned()
            .collect();
        let slam_picker = root.drop_down(cx, ids!(slam_picker));
        if slams != self.slams {
            set_options(
                cx,
                &slam_picker,
                slams.iter().map(SlamOption::label),
                "No SLAM algorithms",
            );
            self.slams = slams;
        }
        let active_slam = self.snapshot.active_slam();
        if let Some(index) =
            active_slam.and_then(|stack| self.slams.iter().position(|slam| slam.name == stack.name))
        {
            slam_picker.set_selected_item(cx, index);
        }
        slam_picker.set_disabled_items(cx, vec![active_slam.is_some(); self.slams.len()]);
        let sim = self.snapshot.sim();
        let scene_picker = root.drop_down(cx, ids!(scene_picker));
        if let Some(index) = sim.filter(|stack| stack.active()).and_then(|stack| {
            self.presets
                .iter()
                .position(|preset| Some(preset.name.as_str()) == stack.preset.as_deref())
        }) {
            scene_picker.set_selected_item(cx, index);
        }
        scene_picker
            .set_disabled_items(cx, vec![sim.is_some_and(Stack::active); self.presets.len()]);
        let route = self.snapshot.stack(&self.snapshot.mapping.stacks.waypoints);
        for (path, stack, enabled, name) in [
            (
                ids!(sim_toggle),
                sim,
                self.sim_action().is_some(),
                "simulation",
            ),
            (
                ids!(slam_toggle),
                active_slam,
                self.slam_action(cx, root).is_some(),
                "SLAM",
            ),
            (
                ids!(route_toggle),
                route,
                self.route_action(cx, root).is_some(),
                "waypoint route",
            ),
        ] {
            set_button(cx, root, path, &stack_label(stack, name), enabled);
        }
        set_button(cx, root, ids!(nav_save), "Save map", self.can_save());
        let mapping = &self.snapshot.mapping;
        let summary = if !self.snapshot.connected {
            "Connecting to Nav mapping".to_owned()
        } else if mapping.initialized {
            let run = mapping.run.as_deref().unwrap_or("Unrecorded run");
            format!(
                "{} · {} map voxels · {:.1} m · {} · {run}",
                mapping.algorithm.as_deref().unwrap_or("SLAM"),
                mapping.voxels,
                mapping.length,
                mapping.frame
            )
        } else if active_slam.is_some() {
            "Waiting for SLAM initialization".to_owned()
        } else {
            "Nav mapping · Waiting for SLAM".to_owned()
        };
        update_label(cx, root, ids!(mapping_summary), &summary);
        let route_progress = mapping
            .waypoints
            .as_ref()
            .and_then(|waypoints| {
                waypoints
                    .total
                    .map(|total| format!("Waypoints {} / {total}", waypoints.done))
            })
            .unwrap_or_default();
        update_label(cx, root, ids!(route_status), &route_progress);
        root.widget(cx, ids!(route_status))
            .set_visible(cx, !route_progress.is_empty());

        let save = mapping.save.message();
        let note = self
            .error
            .as_deref()
            .or(self.snapshot.error.as_deref())
            .unwrap_or_else(|| {
                if self.command.busy() {
                    "Sending request…"
                } else if !save.is_empty() {
                    &save
                } else if mapping.playback.active() {
                    "Stop bag playback before starting a new simulation run."
                } else if mapping.save_mode.as_deref() == Some("dump") && mapping.initialized {
                    "Saving ends this SLAM session so it can write its optimized map."
                } else {
                    ""
                }
            });
        update_label(cx, root, ids!(nav_note), note);
        root.widget(cx, ids!(nav_note))
            .set_visible(cx, !note.is_empty());
    }

    fn can_import(&self) -> bool {
        self.ready()
            && !self.list_task.busy()
            && !self.snapshot.sim().is_some_and(Stack::active)
            && !self.snapshot.stack("sim_gui").is_some_and(Stack::active)
    }

    fn sync_import(&mut self, cx: &mut Cx, root: &WidgetRef) {
        if let Some(result) = self.import_task.poll() {
            match result {
                Ok(scene) => {
                    self.import_status = format!("Imported {}", scene.label());
                    self.presets.retain(|preset| preset.name != scene.name);
                    self.presets.push(scene);
                    let picker = root.drop_down(cx, ids!(scene_picker));
                    picker.set_labels(cx, self.presets.iter().map(NamedOption::label).collect());
                    picker.set_selected_item(cx, self.presets.len() - 1);
                }
                Err(error) => self.import_status = error,
            }
        }
        root.widget(cx, ids!(scene_import_fields))
            .set_visible(cx, self.import_open);
        let can_import = self.can_import();
        set_button(
            cx,
            root,
            ids!(scene_import_open),
            if self.import_open {
                "Hide scene import"
            } else {
                "Import scene"
            },
            can_import || self.import_open,
        );
        set_button(
            cx,
            root,
            ids!(scene_import_submit),
            "Upload scene",
            can_import,
        );
        update_label(cx, root, ids!(scene_import_status), &self.import_status);
    }

    fn import_actions(
        &mut self,
        cx: &mut Cx,
        root: &WidgetRef,
        actions: &Actions,
        api: &Api,
    ) -> bool {
        if root.button(cx, ids!(scene_import_open)).clicked(actions) {
            self.import_open = !self.import_open;
            return true;
        }
        if self.can_import() && root.button(cx, ids!(scene_import_submit)).clicked(actions) {
            let name = root.text_input(cx, ids!(scene_import_name)).text();
            let path = root.text_input(cx, ids!(scene_import_path)).text();
            let spawn = root.text_input(cx, ids!(scene_import_spawn)).text();
            let api = api.clone();
            self.import_status = "Uploading scene…".into();
            return self.import_task.spawn(move || {
                backend::import_scene(&api, name.trim(), Path::new(path.trim()), &spawn)
            });
        }
        false
    }

    fn parameter_context(&self, cx: &Cx, root: &WidgetRef) -> Option<params::Context> {
        if !self.snapshot.connected {
            return None;
        }
        if self
            .snapshot
            .active_slam()
            .is_some_and(|stack| stack.origin.as_deref() == Some("playback"))
        {
            return None;
        }
        let selected = self
            .slams
            .get(root.drop_down(cx, ids!(slam_picker)).selected_item())?;
        selected.config.then(|| params::Context {
            stack: selected.name.clone(),
            bag: None,
        })
    }

    fn preset(&self, cx: &Cx, root: &WidgetRef) -> Option<&NamedOption> {
        self.presets
            .get(root.drop_down(cx, ids!(scene_picker)).selected_item())
    }

    fn ready(&self) -> bool {
        self.snapshot.connected
            && !self.command.busy()
            && !self.import_task.busy()
            && !self.parameters.saving()
    }

    fn sim_action(&self) -> Option<&Stack> {
        let stack = self.snapshot.sim()?;
        (self.ready()
            && stack.state != "stopping"
            && (stack.running()
                || (!self.snapshot.mapping.playback.active()
                    && !self
                        .snapshot
                        .active_slam()
                        .is_some_and(|slam| slam.origin.as_deref() == Some("playback")))))
        .then_some(stack)
    }

    fn slam_action(&self, cx: &Cx, root: &WidgetRef) -> Option<&Stack> {
        if !self.ready() {
            return None;
        }
        if let Some(stack) = self.snapshot.active_slam() {
            return (stack.running() && stack.origin.as_deref() != Some("playback"))
                .then_some(stack);
        }
        let selected = self
            .slams
            .get(root.drop_down(cx, ids!(slam_picker)).selected_item())?;
        (self.snapshot.sim().is_some_and(Stack::running)
            && !self.snapshot.mapping.playback.active())
        .then(|| self.snapshot.stack(&selected.name))
        .flatten()
    }

    fn route_action(&self, cx: &Cx, root: &WidgetRef) -> Option<&Stack> {
        let stack = self
            .snapshot
            .stack(&self.snapshot.mapping.stacks.waypoints)?;
        (self.ready()
            && stack.state != "stopping"
            && (stack.running()
                || (self.snapshot.sim().is_some_and(Stack::running)
                    && self.snapshot.mapping.initialized
                    && !self.snapshot.mapping.playback.active()
                    && self.preset(cx, root).is_some_and(|preset| preset.waypoints))))
        .then_some(stack)
    }

    fn can_save(&self) -> bool {
        self.ready()
            && self.snapshot.can_save()
            && !self
                .snapshot
                .active_slam()
                .is_some_and(|slam| slam.origin.as_deref() == Some("playback"))
    }
}

pub(crate) fn set_options(
    cx: &mut Cx,
    picker: &DropDownRef,
    labels: impl Iterator<Item = String>,
    empty: &str,
) {
    let mut labels: Vec<_> = labels.collect();
    if labels.is_empty() {
        labels.push(empty.to_owned());
    }
    picker.set_selected_item(cx, 0);
    picker.set_labels(cx, labels);
}

pub(crate) fn set_button(
    cx: &mut Cx,
    root: &WidgetRef,
    path: &[LiveId],
    text: &str,
    enabled: bool,
) {
    let button = root.button(cx, path);
    if button.text() != text {
        button.set_text(cx, text);
    }
    button.set_enabled(cx, enabled);
}

pub(crate) fn stack_label(stack: Option<&Stack>, label: &str) -> String {
    match stack.map(|stack| stack.state.as_str()) {
        Some("running") => format!("Stop {label}"),
        Some("stopping") => format!("Stopping {label}…"),
        _ => format!("Start {label}"),
    }
}

pub(crate) fn update_label(cx: &mut Cx, root: &WidgetRef, path: &[LiveId], message: &str) {
    let label = root.label(cx, path);
    if label.text() != message {
        label.set_text(cx, message);
    }
}
