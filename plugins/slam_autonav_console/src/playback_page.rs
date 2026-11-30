use std::time::{Duration, Instant};

use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

use crate::{
    autonav::{Api, Task},
    cloud_panel::CloudPanel,
    mapping_panel::{
        backend::{self, SlamOption, Snapshot, Stack, Stream},
        params, set_button, set_options, stack_label, update_label,
    },
    replay::Replay,
    viewport::{CameraMode, CloudScene},
};

#[path = "playback_files.rs"]
mod files;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Section = View{width: Fill height: Fit flow: Down spacing: 6.0}
    let Heading = mod.widgets.DvizLabel{padding: 0.0
        draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{font_size: 12.0}}}
    let Caption = mod.widgets.DvizLabel{width: Fill padding: 0.0 max_lines: 3
        draw_text +: {wrap: Words text_style: mod.widgets.ux.TEXT_BODY{font_size: 11.0}
            get_color: fn() {return mix(#xAAB5C6, #x506178, self.light)}}}
    let Disabled = mod.widgets.ux.ToolButton{width: Fill enabled: false
        draw_text +: {get_color: fn() {return mix(#x9EA8B6, #x6D7B8B, self.light)}}}
    let Rate = mod.widgets.ux.SegmentButton{width: Fill height: 26.0 min_height: 26.0
        padding: Inset{left: 3.0 right: 3.0 top: 0.0 bottom: 0.0}}

    mod.widgets.SlamPlaybackPage = View{width: Fill height: Fill flow: Right spacing: 12.0
        View{width: Fill height: Fill flow: Down spacing: 8.0
            playback_cloud := mod.widgets.SlamCloudPanel{
                cloud +: {reference_style: true}
            }
            playback_metrics := mod.widgets.ux.Card{
                width: Fill height: Fit flow: Right spacing: 15.0 padding: 10.0
                playback_points := Caption{width: Fit text: "Map points —"}
                playback_poses := Caption{width: Fit text: "Trajectory samples —"}
            }
        }
        playback_controls := mod.widgets.ux.Card{width: 262.0 height: Fill padding: 12.0
            ScrollYView{width: Fill height: Fill flow: Down spacing: 16.0
                Section{
                    source_heading := Heading{text: "Source"}
                    source_name := mod.widgets.DvizLabel{width: Fill padding: 0.0 text: "Bundled corridor preview"}
                    source_note := Caption{text: "Synthetic LiDAR frames · local preview"}
                    bag_controls := View{width: Fill height: Fit flow: Down spacing: 6.0 visible: false
                        bag_picker := DropDown{width: Fill labels: ["Loading ROS bags…"]}
                        refresh_bags := mod.widgets.ux.ToolButton{width: Fill text: "Refresh bags"}
                        manage_bags := mod.widgets.ux.ToolButton{width: Fill text: "Manage bags"}
                        bag_storage := Section{visible: false
                            folder_label := Caption{text: "Local ROS bag folder"}
                            bag_folder := TextInput{width: Fill height: 30.0 empty_text: "Absolute folder path"}
                            upload_name := TextInput{width: Fill height: 30.0 empty_text: "Bag name (optional)"}
                            bag_upload := mod.widgets.ux.PrimaryButton{width: Fill text: "Upload ROS bag"}
                            recycle_bag := mod.widgets.ux.ToolButton{width: Fill text: "Move selected bag to recycle bin"}
                            trashed_bags := DropDown{width: Fill labels: ["Loading recycle bin…"]}
                            restore_bag := mod.widgets.ux.ToolButton{width: Fill text: "Restore selected bag"}
                            bag_file_status := Caption{text: ""}
                        }
                    }
                    import_bag := Disabled{text: "Import ROS bag"}
                }
                Section{
                    setup_heading := Heading{text: "SLAM setup"}
                    setup_note := Caption{text: "Bag import and SLAM configuration require the playback backend."}
                    slam_config := Disabled{text: "Configure SLAM"}
                    real_slam_controls := View{width: Fill height: Fit flow: Down spacing: 6.0 visible: false
                        bag_slam_picker := DropDown{width: Fill labels: ["Waiting for SLAM algorithms…"]}
                        toggle_bag_slam := mod.widgets.ux.PrimaryButton{width: Fill text: "Start SLAM" enabled: false}
                        bag_parameters := mod.widgets.SlamParameters{}
                    }
                }
                Section{
                    transport_heading := Heading{text: "Playback"}
                    play_status := Caption{text: "Ready"}
                    scrub := Slider{width: Fill height: 34.0 min: 0.0 max: 1.0 default: 0.0
                        precision: 0.0 display_scale: 100.0 unit: "%" text: "Timeline"
                        draw_bg +: {
                            color: #xACBBD0 color_hover: #xACBBD0
                            color_focus: #xACBBD0 color_drag: #xACBBD0
                            val_color: #x2379D5 val_color_hover: #x2379D5
                            val_color_focus: #x2379D5 val_color_drag: #x2379D5
                        }
                        draw_text +: {light: instance(0.0)
                            get_color: fn() {return mix(#xD9E2EE, #x26384E, self.light)}}
                        text_input +: {draw_text +: {color: #x65788F color_hover: #x65788F}}
                    }
                    play_time := Caption{text: "0.0 s"}
                    bag_range := View{width: Fill height: Fit flow: Down spacing: 4.0 visible: false
                        range_label := Caption{text: "Playback range (seconds)"}
                        View{width: Fill height: Fit flow: Right spacing: 4.0
                            bag_begin := TextInput{width: Fill height: 28.0 empty_text: "Start"}
                            bag_end := TextInput{width: Fill height: 28.0 empty_text: "End"}
                        }
                    }
                    View{width: Fill height: Fit flow: Right spacing: 5.0
                        play_toggle := mod.widgets.ux.PrimaryButton{width: Fill text: "Play"}
                        playback_restart := mod.widgets.ux.ToolButton{width: Fill text: "Restart"}
                    }
                    raw_scans := mod.widgets.DvizCheckBox{text: "Save raw scans" visible: false}
                    speed_label := Caption{text: "Speed"}
                    View{width: Fill height: Fit flow: Right spacing: 4.0
                        speed_half := Rate{text: "0.5×"}
                        speed_normal := Rate{text: "1×"}
                        speed_double := Rate{text: "2×"}
                        speed_quad := Rate{text: "4×"}
                        speed_oct := Rate{text: "8×" visible: false}
                    }
                }
                Section{
                    output_heading := Heading{text: "Map output"}
                    save_note := Caption{text: "Map saving requires a SLAM run."}
                    save_map := Disabled{text: "Save map"}
                    bag_save_controls := View{width: Fill height: Fit flow: Down spacing: 6.0 visible: false
                        bag_map_name := TextInput{width: Fill height: 30.0 empty_text: "Map name"}
                        save_bag_map := mod.widgets.ux.ToolButton{width: Fill text: "Save map" enabled: false}
                    }
                }
            }
        }
    }
}

const SPEEDS: [(&[LiveId], f64); 5] = [
    (ids!(speed_half), 0.5),
    (ids!(speed_normal), 1.0),
    (ids!(speed_double), 2.0),
    (ids!(speed_quad), 4.0),
    (ids!(speed_oct), 8.0),
];

pub(crate) struct PlaybackPage {
    root: WidgetRef,
    cloud: CloudPanel,
    replay: Replay,
    clock: PlaybackClock,
    rendered_position: Option<Duration>,
    themed: Option<(f64, f64)>,
    online: Option<OnlinePlayback>,
}

impl PlaybackPage {
    pub(crate) fn new(cx: &Cx, root: WidgetRef) -> Self {
        Self {
            cloud: CloudPanel::new(root.widget(cx, ids!(playback_cloud))),
            root,
            replay: Replay::default(),
            clock: PlaybackClock::default(),
            rendered_position: None,
            themed: None,
            online: None,
        }
    }

    fn initialize_view(&mut self, cx: &mut Cx) {
        if self.themed.is_none() {
            let viewport = self.root.widget(cx, ids!(playback_cloud));
            update_label(cx, &viewport, ids!(title), "Playback point cloud");
            self.cloud.set_camera_mode(cx, CameraMode::Follow);
        }
    }

    fn sync(&mut self, cx: &mut Cx) {
        self.initialize_view(cx);
        self.clock.advance(Instant::now());
        self.theme(cx, self.clock.rate);
        self.render(cx);
    }

    pub(crate) fn sync_autonav(&mut self, cx: &mut Cx, api: Option<&Api>) {
        let Some(api) = api else {
            if self.online.take().is_some() {
                self.set_online_visibility(cx, false);
                self.replay = Replay::default();
                self.rendered_position = None;
                for path in [
                    ids!(play_toggle),
                    ids!(playback_restart),
                    ids!(speed_half),
                    ids!(speed_normal),
                    ids!(speed_double),
                    ids!(speed_quad),
                ] {
                    self.root.button(cx, path).set_enabled(cx, true);
                }
                self.root
                    .button(cx, ids!(playback_restart))
                    .set_text(cx, "Restart");
                update_label(
                    cx,
                    &self.root,
                    ids!(source_name),
                    "Bundled corridor preview",
                );
                update_label(
                    cx,
                    &self.root,
                    ids!(source_note),
                    "Synthetic LiDAR frames · local preview",
                );
                update_label(
                    cx,
                    &self.root,
                    ids!(setup_note),
                    "Bag import and SLAM configuration require the playback backend.",
                );
                update_label(
                    cx,
                    &self.root,
                    ids!(save_note),
                    "Map saving requires a SLAM run.",
                );
            }
            self.sync(cx);
            return;
        };
        self.initialize_view(cx);
        if self
            .online
            .as_ref()
            .is_none_or(|online| online.connection != api.id())
        {
            self.online = Some(OnlinePlayback {
                connection: api.id(),
                ..OnlinePlayback::default()
            });
            set_options(
                cx,
                &self.root.drop_down(cx, ids!(bag_picker)),
                std::iter::empty(),
                "Loading ROS bags…",
            );
            set_options(
                cx,
                &self.root.drop_down(cx, ids!(bag_slam_picker)),
                std::iter::empty(),
                "Waiting for SLAM algorithms…",
            );
            self.set_online_visibility(cx, true);
            self.clock.pause(Instant::now());
            self.cloud.show(cx, CloudScene::default());
        }
        let online = self.online.as_mut().unwrap();
        if online.stream.is_none() {
            online.stream = Some(Stream::start(api));
            online.refresh(api);
        }
        online.snapshot = online.stream.as_ref().unwrap().snapshot();
        if let Some(result) = online.list_task.poll() {
            match result {
                Ok(list) => online.set_bags(cx, &self.root, list),
                Err(error) => online.error = Some(error),
            }
        }
        if let Some(result) = online.command.poll() {
            online.error = result.err();
        }
        online.sync_files(cx, &self.root, api);
        online.render(cx, &self.root);
        let parameter_context = online.parameter_context(cx, &self.root);
        online.parameters.sync(
            cx,
            &self.root.widget(cx, ids!(bag_parameters)),
            api,
            parameter_context,
        );
        self.cloud.show(cx, online.snapshot.scene.clone());
        let rate = online.rate();
        self.theme(cx, rate);
    }

    fn set_online_visibility(&self, cx: &mut Cx, online: bool) {
        for path in [
            ids!(bag_controls),
            ids!(real_slam_controls),
            ids!(bag_save_controls),
            ids!(speed_oct),
        ] {
            self.root.widget(cx, path).set_visible(cx, online);
        }
        for path in [
            ids!(import_bag),
            ids!(slam_config),
            ids!(save_map),
            ids!(scrub),
        ] {
            self.root.widget(cx, path).set_visible(cx, !online);
        }
        if !online {
            for path in [ids!(bag_range), ids!(raw_scans)] {
                self.root.widget(cx, path).set_visible(cx, false);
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
            return if self.online.is_none() {
                self.handle_actions(cx, actions)
            } else {
                self.cloud.handle_actions(cx, actions)
            };
        };
        let cloud_changed = self.cloud.handle_actions(cx, actions);
        self.online
            .as_mut()
            .filter(|online| online.connection == api.id() && online.stream.is_some())
            .is_some_and(|online| online.actions(cx, &self.root, actions, api))
            || cloud_changed
    }

    pub(crate) fn suspend(&mut self, cx: &mut Cx) {
        if let Some(online) = &mut self.online {
            online.stream = None;
        }
        self.clock.pause(Instant::now());
        self.cloud.suspend(cx);
    }

    fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        let now = Instant::now();
        let timeline = self.root.slider(cx, ids!(scrub));
        let changed = if self.root.button(cx, ids!(play_toggle)).clicked(actions) {
            self.clock.toggle(now);
            true
        } else if self
            .root
            .button(cx, ids!(playback_restart))
            .clicked(actions)
        {
            self.clock.seek(Duration::ZERO, now);
            true
        } else if let Some(fraction) = timeline
            .slided(actions)
            .or_else(|| timeline.end_slide(actions))
        {
            if fraction.is_finite() {
                self.clock.pause(now);
                self.clock
                    .seek(Replay::duration().mul_f64(fraction.clamp(0.0, 1.0)), now);
            }
            true
        } else if timeline.start_slide(actions) {
            self.clock.pause(now);
            true
        } else if let Some((_, rate)) = SPEEDS
            .iter()
            .find(|(path, _)| self.root.button(cx, path).clicked(actions))
        {
            self.clock.set_rate(*rate, now);
            true
        } else {
            false
        };
        self.cloud.handle_actions(cx, actions) || changed
    }

    fn render(&mut self, cx: &mut Cx) {
        let position = self.clock.position;
        let duration = Replay::duration();
        if self
            .rendered_position
            .is_some_and(|previous| position < previous)
        {
            self.replay = Replay::default();
        }
        if let Some(frame) = self.replay.seek(position) {
            self.rendered_position = Some(position);
            update_label(
                cx,
                &self.root,
                ids!(playback_points),
                &format!("Map points · {}", frame.map.len()),
            );
            update_label(
                cx,
                &self.root,
                ids!(playback_poses),
                &format!("Trajectory samples · {}", frame.path.len()),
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

        let (status, action) = if self.clock.last_tick.is_some() {
            ("Playing", "Pause")
        } else if position == duration {
            ("Complete", "Play again")
        } else if position.is_zero() {
            ("Ready", "Play")
        } else {
            ("Paused", "Resume")
        };
        update_label(cx, &self.root, ids!(play_status), status);
        update_label(
            cx,
            &self.root,
            ids!(play_time),
            &format!(
                "{:.1} s / {:.1} s",
                position.as_secs_f64(),
                duration.as_secs_f64()
            ),
        );
        let toggle = self.root.button(cx, ids!(play_toggle));
        if toggle.text() != action {
            toggle.set_text(cx, action);
        }
        self.root
            .slider(cx, ids!(scrub))
            .set_value(cx, position.as_secs_f64() / duration.as_secs_f64());
    }

    fn theme(&mut self, cx: &mut Cx, selected_rate: f64) {
        use Themed::{Bg, Both, Text};
        let light = frame::light_mode();
        self.cloud.theme(cx, light);
        if self.themed == Some((light, selected_rate)) {
            return;
        }
        self.themed = Some((light, selected_rate));
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(playback_metrics), Bg),
                (ids!(playback_controls), Bg),
                (ids!(playback_points), Text),
                (ids!(playback_poses), Text),
                (ids!(source_heading), Text),
                (ids!(source_name), Text),
                (ids!(source_note), Text),
                (ids!(import_bag), Both),
                (ids!(setup_heading), Text),
                (ids!(setup_note), Text),
                (ids!(slam_config), Both),
                (ids!(transport_heading), Text),
                (ids!(play_status), Text),
                (ids!(scrub), Text),
                (ids!(play_time), Text),
                (ids!(play_toggle), Both),
                (ids!(playback_restart), Both),
                (ids!(speed_label), Text),
                (ids!(output_heading), Text),
                (ids!(save_note), Text),
                (ids!(save_map), Both),
                (ids!(refresh_bags), Both),
                (ids!(manage_bags), Both),
                (ids!(folder_label), Text),
                (ids!(bag_upload), Both),
                (ids!(recycle_bag), Both),
                (ids!(restore_bag), Both),
                (ids!(bag_file_status), Text),
                (ids!(raw_scans), Both),
                (ids!(toggle_bag_slam), Both),
                (ids!(range_label), Text),
                (ids!(save_bag_map), Both),
            ],
            light,
        );
        params::Editor::theme(cx, &self.root.widget(cx, ids!(bag_parameters)), light);
        for (path, rate) in SPEEDS {
            frame::sync_nav_button(
                cx,
                &self.root.widget(cx, path),
                selected_rate == rate,
                light,
            );
        }
    }
}

#[derive(Default, Deserialize)]
struct BagList {
    roots: Vec<String>,
    bags: Vec<Bag>,
}

#[derive(Deserialize)]
struct Bag {
    name: String,
    path: String,
    duration: f64,
    supported: bool,
    #[serde(default)]
    slams: HashMap<String, BagSlam>,
    sensor: Option<Sensor>,
}

#[derive(Deserialize)]
struct Sensor {
    start_offset: Option<f64>,
}

#[derive(Deserialize)]
struct BagSlam {
    ok: bool,
}

impl Bag {
    fn fits(&self, slam: &str) -> bool {
        self.supported && self.slams.get(slam).is_some_and(|entry| entry.ok)
    }

    fn start_offset(&self) -> f64 {
        self.sensor
            .as_ref()
            .and_then(|sensor| sensor.start_offset)
            .unwrap_or(0.0)
    }
}

struct OnlinePlayback {
    connection: u64,
    stream: Option<Stream>,
    snapshot: Snapshot,
    list: BagList,
    list_task: Task<BagList>,
    command: Task<()>,
    slams: Vec<SlamOption>,
    rate: f64,
    range_bag: Option<String>,
    bag_files: files::BagFiles,
    files_changed: bool,
    selected_after_change: Option<String>,
    save_scans: bool,
    parameters: params::Editor,
    error: Option<String>,
}

impl Default for OnlinePlayback {
    fn default() -> Self {
        Self {
            connection: 0,
            stream: None,
            snapshot: Snapshot::default(),
            list: BagList::default(),
            list_task: Task::default(),
            command: Task::default(),
            slams: Vec::new(),
            rate: 1.0,
            range_bag: None,
            bag_files: files::BagFiles::default(),
            files_changed: false,
            selected_after_change: None,
            save_scans: false,
            parameters: params::Editor::default(),
            error: None,
        }
    }
}

impl OnlinePlayback {
    fn refresh(&mut self, api: &Api) {
        let api = api.clone();
        if self.list_task.spawn(move || api.get("/api/playback/bags")) {
            self.error = None;
        }
    }

    fn set_bags(&mut self, cx: &mut Cx, root: &WidgetRef, list: BagList) {
        let picker = root.drop_down(cx, ids!(bag_picker));
        let selected = self
            .list
            .bags
            .get(picker.selected_item())
            .map(|bag| bag.path.as_str());
        let index_of = |path: &str| list.bags.iter().position(|bag| bag.path == path);
        let after_change = self.selected_after_change.as_deref().and_then(index_of);
        if after_change.is_some() {
            self.selected_after_change = None;
        }
        let index = after_change
            .or_else(|| selected.and_then(index_of))
            .unwrap_or(0);
        set_options(
            cx,
            &picker,
            list.bags.iter().map(|bag| {
                if bag.supported {
                    bag.name.clone()
                } else {
                    format!("{} (storage unavailable)", bag.name)
                }
            }),
            "No ROS bags found",
        );
        picker.set_selected_item(cx, index);
        self.list = list;
    }

    fn sync_files(&mut self, cx: &mut Cx, root: &WidgetRef, api: &Api) {
        let storage_ready = self.snapshot.connected && !self.snapshot.mapping.playback.active();
        let bag = self.recyclable_bag(cx, root);
        if let Some(change) = self
            .bag_files
            .sync(cx, root, api, storage_ready, bag.as_deref())
        {
            self.selected_after_change = change.selected;
            self.files_changed = true;
        }
        if self.files_changed && !self.list_task.busy() {
            self.refresh(api);
            self.files_changed = false;
        }
    }

    fn recyclable_bag(&self, cx: &Cx, root: &WidgetRef) -> Option<String> {
        if self
            .snapshot
            .active_slam()
            .is_some_and(|slam| slam.origin.as_deref() == Some("playback"))
        {
            return None;
        }
        self.bag(cx, root).map(|bag| bag.path.clone())
    }

    fn supports_scans(&self, cx: &Cx, root: &WidgetRef) -> bool {
        self.slam(cx, root).is_some_and(|stack| {
            self.snapshot
                .mapping
                .playback
                .scan_slams
                .contains(&stack.name)
        })
    }

    fn bag(&self, cx: &Cx, root: &WidgetRef) -> Option<&Bag> {
        let playback = &self.snapshot.mapping.playback;
        if playback.active() {
            return self
                .list
                .bags
                .iter()
                .find(|bag| Some(bag.path.as_str()) == playback.bag.as_deref());
        }
        self.list
            .bags
            .get(root.drop_down(cx, ids!(bag_picker)).selected_item())
    }

    fn rate(&self) -> f64 {
        let playback = &self.snapshot.mapping.playback;
        if playback.active() {
            return playback.rate.unwrap_or(self.rate);
        }
        self.rate
    }

    fn ready(&self) -> bool {
        self.snapshot.connected && !self.command.busy() && !self.parameters.saving()
    }

    fn sim_active(&self) -> bool {
        self.snapshot.sim().is_some_and(Stack::active)
            || self.snapshot.stack("sim_gui").is_some_and(Stack::active)
    }

    fn slam(&self, cx: &Cx, root: &WidgetRef) -> Option<&Stack> {
        self.snapshot.active_slam().or_else(|| {
            let selected = self
                .slams
                .get(root.drop_down(cx, ids!(bag_slam_picker)).selected_item())?;
            self.snapshot.stack(&selected.name)
        })
    }

    fn parameter_context(&self, cx: &Cx, root: &WidgetRef) -> Option<params::Context> {
        if !self.snapshot.connected {
            return None;
        }
        let stack = self.slam(cx, root)?;
        let bag = self.bag(cx, root)?;
        let option = self.slams.iter().find(|option| option.name == stack.name)?;
        (option.config && bag.fits(&stack.name)).then(|| params::Context {
            stack: stack.name.clone(),
            bag: Some(bag.path.clone()),
        })
    }

    fn slam_action(&self, cx: &Cx, root: &WidgetRef) -> Option<&Stack> {
        let stack = self.slam(cx, root)?;
        if !self.ready() || stack.state == "stopping" || self.snapshot.mapping.playback.active() {
            return None;
        }
        if stack.running() {
            return (stack.origin.as_deref() == Some("playback")).then_some(stack);
        }
        (!self.sim_active() && self.bag(cx, root).is_some_and(|bag| bag.fits(&stack.name)))
            .then_some(stack)
    }

    fn can_play(&self, cx: &Cx, root: &WidgetRef) -> bool {
        let playback = &self.snapshot.mapping.playback;
        self.ready()
            && (playback.state == "running"
                || (!playback.active() && self.play_blocker(cx, root).is_none()))
    }

    fn play_blocker(&self, cx: &Cx, root: &WidgetRef) -> Option<&'static str> {
        let playback = &self.snapshot.mapping.playback;
        if !self.snapshot.connected {
            return Some("Connecting to AutoNav playback…");
        }
        if !playback.available {
            return Some("ROS bag playback is unavailable.");
        }
        if self.sim_active() {
            return Some("Stop the simulation before playing a ROS bag.");
        }
        let Some(bag) = self.bag(cx, root) else {
            return Some("Select a ROS bag.");
        };
        if !bag.supported {
            return Some("The ROS bag's storage plugin is unavailable.");
        }
        if !self
            .snapshot
            .active_slam()
            .is_some_and(|slam| slam.running() && slam.origin.as_deref() == Some("playback"))
        {
            return Some("Start a compatible SLAM algorithm for this bag.");
        }
        if !self.slam(cx, root).is_some_and(|slam| bag.fits(&slam.name)) {
            return Some("The running SLAM algorithm is incompatible with this bag.");
        }
        if playback.needs_slam_restart {
            return Some("Stop and start SLAM before replaying this bag.");
        }
        if !playback.slam_ready {
            return Some("Waiting for SLAM to subscribe to the bag's point cloud.");
        }
        None
    }

    fn can_save(&self) -> bool {
        self.ready()
            && self.snapshot.can_save()
            && self
                .snapshot
                .active_slam()
                .is_some_and(|slam| slam.origin.as_deref() == Some("playback"))
    }

    fn render(&mut self, cx: &mut Cx, root: &WidgetRef) {
        let playback = &self.snapshot.mapping.playback;
        let active_slam = self.snapshot.active_slam();
        let slams: Vec<_> = self
            .snapshot
            .mapping
            .slam_options
            .iter()
            .filter(|option| option.supports("bag") && self.snapshot.stack(&option.name).is_some())
            .cloned()
            .collect();
        let slam_picker = root.drop_down(cx, ids!(bag_slam_picker));
        if slams != self.slams {
            set_options(
                cx,
                &slam_picker,
                slams.iter().map(SlamOption::label),
                "No SLAM algorithms",
            );
            self.slams = slams;
        }
        let bag_picker = root.drop_down(cx, ids!(bag_picker));
        if let Some(index) = playback
            .active()
            .then_some(playback.bag.as_deref())
            .flatten()
            .and_then(|path| self.list.bags.iter().position(|bag| bag.path == path))
        {
            bag_picker.set_selected_item(cx, index);
        }
        bag_picker.set_disabled_items(
            cx,
            vec![active_slam.is_some() || playback.active(); self.list.bags.len()],
        );
        let bag = self.bag(cx, root);
        let unavailable: Vec<_> = self
            .slams
            .iter()
            .map(|slam| active_slam.is_some() || bag.is_some_and(|bag| !bag.fits(&slam.name)))
            .collect();
        if let Some(index) =
            active_slam.and_then(|stack| self.slams.iter().position(|slam| slam.name == stack.name))
        {
            slam_picker.set_selected_item(cx, index);
        } else if unavailable.get(slam_picker.selected_item()) == Some(&true) {
            if let Some(index) = unavailable.iter().position(|&disabled| !disabled) {
                slam_picker.set_selected_item(cx, index);
            }
        }
        slam_picker.set_disabled_items(cx, unavailable);
        if self.range_bag.as_deref() != bag.map(|bag| bag.path.as_str()) {
            let (path, begin, end) = bag
                .map(|bag| {
                    (
                        Some(bag.path.clone()),
                        bag.start_offset().to_string(),
                        format!("{:.3}", bag.duration),
                    )
                })
                .unwrap_or_default();
            root.text_input(cx, ids!(bag_begin)).set_text(cx, &begin);
            root.text_input(cx, ids!(bag_end)).set_text(cx, &end);
            self.range_bag = path;
        }
        let bag = self.bag(cx, root);
        root.widget(cx, ids!(bag_range))
            .set_visible(cx, bag.is_some() && !playback.active());
        let source = if playback.active() {
            playback.name.as_deref().or(playback.bag.as_deref())
        } else {
            bag.map(|bag| bag.name.as_str())
        };
        update_label(
            cx,
            root,
            ids!(source_name),
            source.unwrap_or("AutoNav ROS bags"),
        );
        let source_note = if self.list_task.busy() {
            "Loading ROS bags…".to_owned()
        } else if self.list.bags.is_empty() {
            if self.list.roots.is_empty() {
                "No bags reported by AutoNav.".to_owned()
            } else {
                format!("No bags in {}", self.list.roots.join(", "))
            }
        } else {
            format!("{} ROS bags", self.list.bags.len())
        };
        update_label(cx, root, ids!(source_note), &source_note);
        set_button(
            cx,
            root,
            ids!(refresh_bags),
            "Refresh bags",
            !self.list_task.busy(),
        );

        let setup = match active_slam {
            Some(stack) if stack.origin.as_deref() != Some("playback") => {
                "SLAM is running outside Playback."
            }
            Some(_) if playback.slam_ready => "SLAM is ready for bag messages.",
            Some(_) => "Waiting for SLAM to subscribe.",
            None => "Choose an algorithm compatible with the selected bag.",
        };
        update_label(cx, root, ids!(setup_note), setup);
        set_button(
            cx,
            root,
            ids!(toggle_bag_slam),
            &stack_label(active_slam, "SLAM"),
            self.slam_action(cx, root).is_some(),
        );
        set_button(
            cx,
            root,
            ids!(play_toggle),
            if playback.state == "running" {
                if playback.paused { "Resume" } else { "Pause" }
            } else {
                "Play"
            },
            self.can_play(cx, root),
        );
        set_button(
            cx,
            root,
            ids!(playback_restart),
            "Stop",
            self.ready() && playback.state == "running",
        );
        for (button, rate) in SPEEDS {
            root.button(cx, button).set_enabled(
                cx,
                self.ready() && playback.state != "stopping" && playback.rates.contains(&rate),
            );
        }
        let recording_supported = self.supports_scans(cx, root);
        let scan_widget = root.widget(cx, ids!(raw_scans));
        scan_widget.set_visible(cx, recording_supported || playback.scans);
        let disabled = !self.ready() || playback.active() || !recording_supported;
        if scan_widget.disabled(cx) != disabled {
            scan_widget.set_disabled(cx, disabled);
        }
        let checkbox = root.check_box(cx, ids!(raw_scans));
        let scans = if playback.active() {
            playback.scans
        } else {
            self.save_scans
        };
        if checkbox.active(cx) != scans {
            checkbox.set_active(cx, scans, Animate::No);
        }
        let status = if let Some(error) = self.error.as_deref().or(self.snapshot.error.as_deref()) {
            error
        } else if self.command.busy() {
            "Sending request…"
        } else if playback.catching_up {
            "Bag ended · SLAM processing remaining scans"
        } else if playback.state == "stopping" {
            "Stopping"
        } else if playback.state == "running" {
            if playback.paused { "Paused" } else { "Playing" }
        } else {
            self.play_blocker(cx, root).unwrap_or("Ready")
        };
        update_label(cx, root, ids!(play_status), status);
        let time = if playback.active() || playback.finished {
            format!("{:.1} s / {:.1} s", playback.position, playback.duration)
        } else {
            bag.map(|bag| format!("{:.1} s total", bag.duration))
                .unwrap_or_default()
        };
        update_label(cx, root, ids!(play_time), &time);
        let scene = &self.snapshot.scene;
        update_label(
            cx,
            root,
            ids!(playback_points),
            &format!("Map points · {}", scene.map.len()),
        );
        update_label(
            cx,
            root,
            ids!(playback_poses),
            &format!("Trajectory samples · {}", scene.trajectory.len()),
        );
        let save = self.snapshot.mapping.save.message();
        let save_note = if !save.is_empty() {
            &save
        } else if self.can_save() && self.snapshot.mapping.save_mode.as_deref() == Some("dump") {
            "Saving ends this SLAM session so it can write its optimized map."
        } else if self.can_save() {
            "Save the current SLAM map to the library."
        } else {
            "Map saving requires an initialized playback SLAM run."
        };
        update_label(cx, root, ids!(save_note), save_note);
        set_button(cx, root, ids!(save_bag_map), "Save map", self.can_save());
    }

    fn actions(&mut self, cx: &mut Cx, root: &WidgetRef, actions: &Actions, api: &Api) -> bool {
        if self.snapshot.connected
            && self
                .parameters
                .actions(cx, &root.widget(cx, ids!(bag_parameters)), actions, api)
        {
            return true;
        }
        let storage_ready = self.snapshot.connected && !self.snapshot.mapping.playback.active();
        let bag = self.recyclable_bag(cx, root);
        if self
            .bag_files
            .actions(cx, root, actions, api, storage_ready, bag.as_deref())
        {
            return true;
        }
        if root.button(cx, ids!(refresh_bags)).clicked(actions) {
            self.refresh(api);
            return true;
        }
        if !self.ready() {
            return false;
        }
        let api = api.clone();
        let playback = &self.snapshot.mapping.playback;
        if !playback.active() && self.supports_scans(cx, root) {
            if let Some(active) = root.check_box(cx, ids!(raw_scans)).changed(actions) {
                self.save_scans = active;
                return true;
            }
        }
        if root.button(cx, ids!(toggle_bag_slam)).clicked(actions) {
            if let Some(stack) = self.slam_action(cx, root).cloned() {
                let bag = self.bag(cx, root).map(|bag| bag.path.clone());
                return self.submit(move || {
                    backend::set_stack(
                        &api,
                        &stack.name,
                        stack.running(),
                        "playback",
                        None,
                        bag.as_deref(),
                    )
                });
            }
        }
        if root.button(cx, ids!(play_toggle)).clicked(actions) && self.can_play(cx, root) {
            if playback.state == "running" {
                let paused = if playback.paused { "false" } else { "true" };
                return self.submit(move || transport(&api, "pause", &[("paused", paused)]));
            }
            if let Some(bag) = self.bag(cx, root) {
                let path = bag.path.clone();
                let duration = bag.duration;
                let begin = root.text_input(cx, ids!(bag_begin)).text();
                let end = root.text_input(cx, ids!(bag_end)).text();
                let rate = self.rate;
                let save_scans = self.save_scans && self.supports_scans(cx, root);
                return self.submit(move || {
                    start_bag(&api, &path, rate, &begin, &end, duration, save_scans)
                });
            }
        }
        if root.button(cx, ids!(playback_restart)).clicked(actions) && playback.state == "running" {
            return self.submit(move || transport(&api, "stop", &[]));
        }
        if root.button(cx, ids!(save_bag_map)).clicked(actions) && self.can_save() {
            let name = root.text_input(cx, ids!(bag_map_name)).text();
            return self.submit(move || backend::save(&api, &name));
        }
        if let Some((_, rate)) = SPEEDS.iter().find(|(path, rate)| {
            playback.rates.contains(rate) && root.button(cx, path).clicked(actions)
        }) {
            self.rate = *rate;
            if playback.state == "running" {
                let rate = rate.to_string();
                return self.submit(move || transport(&api, "rate", &[("rate", &rate)]));
            }
            return true;
        }
        root.drop_down(cx, ids!(bag_picker))
            .changed(actions)
            .is_some()
            || root
                .drop_down(cx, ids!(bag_slam_picker))
                .changed(actions)
                .is_some()
    }

    fn submit(&mut self, command: impl FnOnce() -> Result<(), String> + Send + 'static) -> bool {
        self.error = None;
        self.command.spawn(command)
    }
}

fn transport(api: &Api, action: &str, query: &[(&str, &str)]) -> Result<(), String> {
    api.post::<Value>(&format!("/api/playback/{action}"), query, None)
        .map(|_| ())
}

fn start_bag(
    api: &Api,
    path: &str,
    rate: f64,
    begin: &str,
    end: &str,
    duration: f64,
    save_scans: bool,
) -> Result<(), String> {
    let parse = |input: &str, default: f64| -> Result<f64, String> {
        let input = input.trim();
        if input.is_empty() {
            Ok(default)
        } else {
            input
                .parse::<f64>()
                .map_err(|_| "Enter the playback range in seconds.".to_owned())
        }
    };
    let begin = parse(begin, 0.0)?;
    let end = parse(end, duration)?;
    if !begin.is_finite()
        || !end.is_finite()
        || begin < 0.0
        || end <= begin
        || end > duration + 0.05
    {
        return Err("Choose a playback range inside the bag's duration.".into());
    }
    let rate = rate.to_string();
    let begin = begin.to_string();
    let mut query = vec![("bag", path), ("rate", &rate), ("begin", &begin)];
    let end_value = end.to_string();
    if end < duration - 0.05 {
        query.push(("end", &end_value));
    }
    if save_scans {
        query.push(("save_scans", "true"));
    }
    transport(api, "start", &query)
}

struct PlaybackClock {
    position: Duration,
    last_tick: Option<Instant>,
    rate: f64,
}

impl Default for PlaybackClock {
    fn default() -> Self {
        Self {
            position: Duration::ZERO,
            last_tick: None,
            rate: 1.0,
        }
    }
}

impl PlaybackClock {
    fn advance(&mut self, now: Instant) {
        if let Some(last) = self.last_tick {
            self.seek(
                self.position + now.duration_since(last).mul_f64(self.rate),
                now,
            );
        }
    }

    fn seek(&mut self, position: Duration, now: Instant) {
        self.position = position.min(Replay::duration());
        if self.position == Replay::duration() {
            self.last_tick = None;
        } else if self.last_tick.is_some() {
            self.last_tick = Some(now);
        }
    }

    fn pause(&mut self, now: Instant) {
        self.advance(now);
        self.last_tick = None;
    }

    fn set_rate(&mut self, rate: f64, now: Instant) {
        self.advance(now);
        self.rate = rate;
    }

    fn toggle(&mut self, now: Instant) {
        if self.last_tick.is_some() {
            self.pause(now);
        } else {
            if self.position == Replay::duration() {
                self.position = Duration::ZERO;
            }
            self.last_tick = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_transport_sends_bag_ranges_and_live_controls_to_the_service() {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            thread,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..5 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                requests.push(request);
                let mut header = String::new();
                loop {
                    header.clear();
                    if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                        break;
                    }
                }
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                )
                .unwrap();
            }
            requests
        });

        let bag = "/bags/Indoor office & stairs";
        backend::set_stack(&api, "mapping_fastlio", false, "playback", None, Some(bag)).unwrap();
        start_bag(&api, bag, 2.0, "1.5", "10", 20.0, true).unwrap();
        transport(&api, "pause", &[("paused", "true")]).unwrap();
        transport(&api, "rate", &[("rate", "4")]).unwrap();
        transport(&api, "stop", &[]).unwrap();

        let requests: Vec<_> = server
            .join()
            .unwrap()
            .iter()
            .map(|line| {
                let mut parts = line.split_ascii_whitespace();
                assert_eq!(parts.next(), Some("POST"));
                let url =
                    url::Url::parse(&format!("http://localhost{}", parts.next().unwrap())).unwrap();
                let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                (url.path().to_owned(), query)
            })
            .collect();
        assert_eq!(requests[0].0, "/api/stacks/mapping_fastlio/start");
        assert_eq!(requests[0].1["origin"], "playback");
        assert_eq!(requests[0].1["bag"], bag);
        assert_eq!(requests[1].0, "/api/playback/start");
        assert_eq!(requests[1].1["bag"], bag);
        assert_eq!(requests[1].1["rate"], "2");
        assert_eq!(requests[1].1["begin"], "1.5");
        assert_eq!(requests[1].1["end"], "10");
        assert_eq!(requests[1].1["save_scans"], "true");
        assert_eq!(requests[2].0, "/api/playback/pause");
        assert_eq!(requests[2].1["paused"], "true");
        assert_eq!(requests[3].0, "/api/playback/rate");
        assert_eq!(requests[3].1["rate"], "4");
        assert_eq!(requests[4].0, "/api/playback/stop");
        assert!(requests[4].1.is_empty());
    }

    #[test]
    fn playback_clock_preserves_elapsed_time_when_rate_changes_or_pauses() {
        let start = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.toggle(start);
        clock.set_rate(2.0, start + Duration::from_secs(1));
        clock.pause(start + Duration::from_secs(2));
        clock.advance(start + Duration::from_secs(6));
        assert_eq!(clock.position, Duration::from_secs(3));
        clock.toggle(start + Duration::from_secs(6));
        clock.advance(start + Duration::from_secs(7));
        assert_eq!(clock.position, Duration::from_secs(5));
    }

    #[test]
    fn playback_clock_stops_at_the_tail_and_restarts_from_the_first_frame() {
        let start = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.toggle(start);
        let end = start + Replay::duration() + Duration::from_secs(1);
        clock.advance(end);
        assert_eq!(clock.position, Replay::duration());
        assert!(clock.last_tick.is_none());
        clock.toggle(end);
        assert!(clock.position.is_zero());
        clock.advance(end + Duration::from_secs(1));
        assert_eq!(clock.position, Duration::from_secs(1));
    }
}
