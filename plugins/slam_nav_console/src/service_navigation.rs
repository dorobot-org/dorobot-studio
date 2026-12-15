pub(crate) mod assets;
mod service;
mod waypoints;

use std::sync::Arc;
use std::time::{Duration, Instant};

use dorobot_plugin_dviz::{
    DvizMap2DWidgetRefExt, GridLayer, NavCommand, NavScene, Pose2D, ToolKind,
};
use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;

use crate::nav_service::{segment, Api, Task};
use crate::cloud_panel::CloudPanel;
use crate::mapping_panel::update_label;
use crate::viewport::CloudScene;

use assets::{load_cloud_at, load_costmap, load_grid_at};
use service::{Command, Localizer, SavedMap, Status, Variants};
use waypoints::{Editor as WaypointEditor, Waypoint, MAX_WAYPOINTS};

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Card = mod.widgets.ux.Card{draw_bg +: {border_radius: 13.0}}
    let Row = View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}}
    let Step = View{width: Fill height: Fit flow: Down spacing: 8.0}
    let Field = View{width: Fill height: Fit flow: Down spacing: 4.0}
    let Body = mod.widgets.DvizLabel{padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{}}}
    let Note = Body{width: Fill max_lines: 4 draw_text +: {get_color: fn() {return mix(#xA9B5C6, #x66758D, self.light)}}}
    let Title = mod.widgets.DvizLabel{padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
    let Rule = mod.widgets.SolidView{width: Fill height: 1.0 draw_bg +: {color: #xC9D2DF60}}
    let Selector = mod.widgets.SlamInspectorSelect{}
    let Tool = mod.widgets.ux.ToolButton{}
    let Primary = mod.widgets.ux.PrimaryButton{width: Fill}
    let Segment = mod.widgets.ux.SegmentButton{width: Fill}
    let Space = View{width: Fill height: 1.0}
    let Dot = mod.widgets.SolidView{width: 7.0 height: 4.0}

    mod.widgets.SlamNavNavigationPage = View{width: Fill height: Fill flow: Down spacing: 9.0
        navigation_title := mod.widgets.DvizLabel{text: "Navigation" draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
        View{width: Fill height: Fill flow: Right spacing: 9.0
            grid_card := Card{width: Fill height: Fill flow: Down spacing: 5.0 padding: 8.0
                Row{
                    grid_title := Title{text: "2D occupancy grid"}
                    Space{}
                    grid_fit := Tool{text: "Fit"}
                }
                Row{
                    costmap_label := Body{text: "Costmap"}
                    costmap_choice := Selector{labels: ["Off", "Global", "Local"] selected_item: 2}
                }
                grid_view := mod.widgets.DvizMap2D{reference_style: true}
                Row{
                    Dot{draw_bg +: {color: #x0891B2}} legend_robot := Body{text: "Robot"}
                    Dot{draw_bg +: {color: #xEC284E}} legend_scan := Body{text: "Laser"}
                    Dot{draw_bg +: {color: #x109C57}} legend_goal := Body{text: "Goal"}
                }
                Row{
                    Dot{draw_bg +: {color: #x2563EB}} legend_global := Body{text: "Global path"}
                    Dot{draw_bg +: {color: #xED782B}} legend_local := Body{text: "Local path"}
                }
            }
            cloud_panel := mod.widgets.SlamNavigationCloudPanel{}
            steps_card := Card{width: 276.0 height: Fill padding: Inset{left: 14.0 right: 6.0 top: 14.0 bottom: 14.0}
                ScrollYView{width: Fill height: Fill flow: Down spacing: 12.0 padding: Inset{right: 8.0}
                    Step{
                        map_heading := Title{text: "Choose a map"}
                        nav_map_choice := Selector{labels: ["Loading saved maps…"]}
                        map_details := Note{text: "" visible: false}
                        asset_status := Note{text: "" visible: false}
                    }
                    Rule{}
                    Step{
                        Row{sim_heading := Title{text: "Simulation"} Space{} sim_state := Body{text: "—"}}
                        sim_details := Note{text: "" visible: false}
                        sim_toggle := Primary{text: "Start simulation" enabled: false}
                        sim_restart := Tool{width: Fill text: "Restart simulation from map" visible: false}
                    }
                    Rule{}
                    Step{
                        Row{nav_heading := Title{text: "Start navigation"} Space{} nav_state := Body{text: "—"}}
                        Field{
                            variant_label := Body{text: "Parameter variant"}
                            variant_choice := Selector{labels: ["Service default"]}
                        }
                        Field{
                            localizer_label := Body{text: "Localizer"}
                            localizer_choice := Selector{labels: ["AMCL", "Ground truth"]}
                        }
                        nav_toggle := Primary{text: "Start navigation" enabled: false}
                        nav_details := Note{text: "" visible: false}
                    }
                    Rule{}
                    Step{
                        goal_heading := Title{text: "Initial pose & goal"}
                        Row{
                            pose_tool := Segment{text: "Set initial pose" enabled: false}
                            goal_tool := Segment{text: "Pick goal" enabled: false}
                        }
                        cancel_goal := Tool{width: Fill text: "Cancel goal" enabled: false}
                        goal_details := Note{text: "" visible: false}
                        Field{
                            speed_label := Body{text: "Speed multiplier"}
                            Row{
                                speed_slider := Slider{width: Fill height: 32.0 min: 0.5 max: 4.0 default: 1.0 step: 0.25 text: ""}
                                speed_apply := Tool{width: 76.0 text: "Apply" enabled: false}
                            }
                        }
                        speed_status := Note{text: "" visible: false}
                    }
                    Rule{}
                    Step{
                        waypoints_heading := Title{text: "Waypoints"}
                        Row{
                            waypoint_pick := Segment{text: "Add waypoint" enabled: false}
                            waypoint_clear := Tool{width: 76.0 text: "Clear" enabled: false}
                        }
                        Row{
                            waypoint_choice := Selector{labels: ["No waypoints"]}
                            waypoint_remove := Tool{width: 76.0 text: "Remove" enabled: false}
                        }
                        Row{
                            waypoint_save := Tool{width: Fill text: "Save" enabled: false}
                            waypoint_reload := Tool{width: Fill text: "Reload" enabled: false}
                        }
                        waypoint_status := Note{text: "No saved waypoints loaded"}
                        waypoint_run := Primary{text: "Run waypoints" enabled: false}
                        mission_status := Note{text: "" visible: false}
                    }
                }
            }
        }
        footer := Card{width: Fill height: Fit flow: Down spacing: 2.0 padding: 6.0
            service_status := Body{width: Fill text: "Connecting to the Nav service…"}
            action_status := Note{text: "" visible: false}
        }
    }
}

const THEMED: &[(&[LiveId], Themed)] = &[
    (ids!(navigation_title), Themed::Text),
    (ids!(grid_card), Themed::Bg),
    (ids!(grid_title), Themed::Text),
    (ids!(costmap_label), Themed::Text),
    (ids!(costmap_choice), Themed::Both),
    (ids!(grid_fit), Themed::Both),
    (ids!(legend_robot), Themed::Text),
    (ids!(legend_scan), Themed::Text),
    (ids!(legend_goal), Themed::Text),
    (ids!(legend_global), Themed::Text),
    (ids!(legend_local), Themed::Text),
    (ids!(steps_card), Themed::Bg),
    (ids!(map_heading), Themed::Text),
    (ids!(nav_map_choice), Themed::Both),
    (ids!(map_details), Themed::Text),
    (ids!(asset_status), Themed::Text),
    (ids!(sim_heading), Themed::Text),
    (ids!(sim_state), Themed::Text),
    (ids!(sim_details), Themed::Text),
    (ids!(sim_toggle), Themed::Both),
    (ids!(sim_restart), Themed::Both),
    (ids!(nav_heading), Themed::Text),
    (ids!(nav_state), Themed::Text),
    (ids!(variant_label), Themed::Text),
    (ids!(variant_choice), Themed::Both),
    (ids!(localizer_label), Themed::Text),
    (ids!(localizer_choice), Themed::Both),
    (ids!(nav_toggle), Themed::Both),
    (ids!(nav_details), Themed::Text),
    (ids!(goal_heading), Themed::Text),
    (ids!(pose_tool), Themed::Both),
    (ids!(goal_tool), Themed::Both),
    (ids!(cancel_goal), Themed::Both),
    (ids!(goal_details), Themed::Text),
    (ids!(speed_label), Themed::Text),
    (ids!(speed_apply), Themed::Both),
    (ids!(speed_status), Themed::Text),
    (ids!(waypoints_heading), Themed::Text),
    (ids!(waypoint_pick), Themed::Both),
    (ids!(waypoint_clear), Themed::Both),
    (ids!(waypoint_choice), Themed::Both),
    (ids!(waypoint_remove), Themed::Both),
    (ids!(waypoint_save), Themed::Both),
    (ids!(waypoint_reload), Themed::Both),
    (ids!(waypoint_status), Themed::Text),
    (ids!(waypoint_run), Themed::Both),
    (ids!(mission_status), Themed::Text),
    (ids!(footer), Themed::Bg),
    (ids!(service_status), Themed::Text),
    (ids!(action_status), Themed::Text),
];

const STATUS_INTERVAL: Duration = Duration::from_millis(300);
const STATUS_MAX_AGE: Duration = Duration::from_secs(2);
const CATALOG_INTERVAL: Duration = Duration::from_secs(8);
const ASSET_RETRY: Duration = Duration::from_secs(4);

type CloudPoints = Arc<[[f32; 3]]>;

#[derive(Default)]
struct MapAssets {
    map: Option<SavedMap>,
    grid: Option<GridLayer>,
    cloud: Option<CloudPoints>,
    grid_task: Task<GridLayer>,
    cloud_task: Task<CloudPoints>,
    grid_poll: Option<Instant>,
    cloud_poll: Option<Instant>,
    grid_error: Option<String>,
    cloud_error: Option<String>,
}

impl MapAssets {
    fn sync(&mut self, api: &Api, map: Option<SavedMap>, now: Instant) -> bool {
        let mut changed = self.map != map;
        if changed {
            *self = Self {
                map,
                ..Self::default()
            };
        }
        if let Some(result) = self.grid_task.poll() {
            match result {
                Ok(grid) => {
                    self.grid = Some(grid);
                    self.grid_error = None;
                    changed = true;
                }
                Err(error) => self.grid_error = Some(error),
            }
        }
        if let Some(result) = self.cloud_task.poll() {
            match result {
                Ok(cloud) => {
                    self.cloud = Some(cloud);
                    self.cloud_error = None;
                    changed = true;
                }
                Err(error) => self.cloud_error = Some(error),
            }
        }
        if let Some(map) = &self.map {
            let base = format!("/api/navigation/maps/{}", segment(&map.name));
            if self.grid.is_none() && due(self.grid_poll, now, ASSET_RETRY) {
                if let Some(grid) = map.grid.clone() {
                    let api = api.clone();
                    let path = format!("{base}/grid.png");
                    if self
                        .grid_task
                        .spawn(move || load_grid_at(&api, &path, &grid))
                    {
                        self.grid_poll = Some(now);
                    }
                }
            }
            if map.has_cloud && self.cloud.is_none() && due(self.cloud_poll, now, ASSET_RETRY) {
                let api = api.clone();
                let path = format!("{base}/cloud");
                if self.cloud_task.spawn(move || load_cloud_at(&api, &path)) {
                    self.cloud_poll = Some(now);
                }
            }
        }
        changed
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CostLayer {
    Off,
    Global,
    #[default]
    Local,
}

impl CostLayer {
    fn selection(self, status: &Status) -> Option<(&'static str, u64)> {
        match self {
            Self::Off => None,
            Self::Global => Some(("global", status.costmaps.global?)),
            Self::Local => Some(("local", status.costmaps.local?)),
        }
    }
}

#[derive(Default)]
struct CostOverlay {
    key: Option<(String, &'static str)>,
    observed_version: Option<u64>,
    task: Task<GridLayer>,
    grid: Option<GridLayer>,
    last_poll: Option<Instant>,
}

impl CostOverlay {
    fn sync(
        &mut self,
        api: &Api,
        map: &str,
        selected: Option<(&'static str, u64)>,
        now: Instant,
    ) -> bool {
        let key = selected.map(|(kind, _)| (map.to_owned(), kind));
        let version = selected.map(|(_, version)| version);
        // A returned PNG can be newer than the last status response. Only a
        // rollback in the reported versions signals a restarted service.
        let mut changed = self.key != key || (version.is_some() && self.observed_version > version);
        if changed {
            *self = Self {
                key,
                ..Self::default()
            };
        }
        self.observed_version = version;
        if let Some((kind, version)) = selected {
            if let Some(Ok(grid)) = self.task.poll() {
                if self
                    .grid
                    .as_ref()
                    .is_none_or(|current| current.generation != grid.generation)
                {
                    self.grid = Some(grid);
                    changed = true;
                }
            }
            if self
                .grid
                .as_ref()
                .is_none_or(|grid| grid.generation < version)
                && due(self.last_poll, now, STATUS_INTERVAL)
            {
                let api = api.clone();
                if self.task.spawn(move || load_costmap(&api, kind)) {
                    self.last_poll = Some(now);
                }
            }
        }
        changed
    }
}

#[derive(Default)]
struct ServiceState {
    attachment: u64,
    active: bool,
    status: Option<Status>,
    status_received: Option<Instant>,
    status_poll: Option<Instant>,
    status_task: Task<Status>,
    status_error: Option<String>,
    maps: Vec<SavedMap>,
    catalog_poll: Option<Instant>,
    catalog_task: Task<Vec<SavedMap>>,
    catalog_error: Option<String>,
    variants: Variants,
    variant_poll: Option<Instant>,
    variant_task: Task<Variants>,
    command: Task<()>,
    command_message: String,
    asset: MapAssets,
    cost: CostOverlay,
}

impl ServiceState {
    fn fresh(&self, now: Instant) -> Option<&Status> {
        self.status.as_ref().filter(|_| {
            self.status_received
                .is_some_and(|updated| now.duration_since(updated) < STATUS_MAX_AGE)
        })
    }

    fn poll(&mut self, api: &Api, now: Instant) -> bool {
        if let Some(result) = self.command.poll() {
            self.command_message = match result {
                Ok(()) => "Request accepted".to_owned(),
                Err(error) => error,
            };
            self.status_poll = None;
        }
        let mut changed = false;
        if let Some(result) = self.status_task.poll() {
            changed = true;
            match result {
                Ok(status) => {
                    self.status = Some(status);
                    self.status_received = Some(now);
                    self.status_error = None;
                }
                Err(error) => {
                    self.status_received = None;
                    self.status_error = Some(error);
                }
            }
        }
        if !self.command.busy() && due(self.status_poll, now, STATUS_INTERVAL) {
            let api = api.clone();
            if self
                .status_task
                .spawn(move || api.get("/api/navigation/status"))
            {
                self.status_poll = Some(now);
            }
        }
        if let Some(result) = self.catalog_task.poll() {
            match result {
                Ok(maps) => {
                    self.maps = maps;
                    self.catalog_error = None;
                }
                Err(error) => self.catalog_error = Some(error),
            }
        }
        if due(self.catalog_poll, now, CATALOG_INTERVAL) {
            let api = api.clone();
            if self
                .catalog_task
                .spawn(move || api.get("/api/navigation/maps"))
            {
                self.catalog_poll = Some(now);
            }
        }
        if let Some(Ok(variants)) = self.variant_task.poll() {
            self.variants = variants;
        }
        if self.variants.variants.is_empty() && due(self.variant_poll, now, CATALOG_INTERVAL) {
            let api = api.clone();
            if self
                .variant_task
                .spawn(move || api.get("/api/navigation/variants"))
            {
                self.variant_poll = Some(now);
            }
        }
        changed
    }
}

fn due(last: Option<Instant>, now: Instant, period: Duration) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= period)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickMode {
    InitialPose,
    Goal,
    Waypoint,
}

impl PickMode {
    fn tool_kind(self) -> ToolKind {
        match self {
            Self::InitialPose => ToolKind::PoseEstimate,
            Self::Goal | Self::Waypoint => ToolKind::Goal,
        }
    }
}

const PICK_BUTTONS: &[(&[LiveId], PickMode)] = &[
    (ids!(pose_tool), PickMode::InitialPose),
    (ids!(goal_tool), PickMode::Goal),
    (ids!(waypoint_pick), PickMode::Waypoint),
];

pub(crate) struct ServiceNavigation {
    root: WidgetRef,
    cloud: CloudPanel,
    service: ServiceState,
    selected: String,
    map_labels: Vec<String>,
    variant: String,
    variant_labels: Vec<String>,
    localizer: Localizer,
    cost_layer: CostLayer,
    speed_draft: Option<f64>,
    speed_range: [f64; 2],
    visible_telemetry: bool,
    rendered_map: String,
    scene_version: u64,
    tool: Option<PickMode>,
    waypoints: WaypointEditor,
    rendered_waypoints: u64,
    waypoint_labels: Vec<String>,
    themed: Option<(f64, u64)>,
}

impl ServiceNavigation {
    pub(crate) fn new(cx: &Cx, root: WidgetRef) -> Self {
        let cloud = CloudPanel::new(root.widget(cx, ids!(cloud_panel)));
        Self {
            root,
            cloud,
            service: ServiceState::default(),
            selected: String::new(),
            map_labels: Vec::new(),
            variant: String::new(),
            variant_labels: Vec::new(),
            localizer: Localizer::default(),
            cost_layer: CostLayer::default(),
            speed_draft: None,
            speed_range: [0.5, 4.0],
            visible_telemetry: false,
            rendered_map: String::new(),
            scene_version: 0,
            tool: None,
            waypoints: WaypointEditor::default(),
            rendered_waypoints: 0,
            waypoint_labels: Vec::new(),
            themed: None,
        }
    }

    pub(crate) fn select_map(&mut self, map: &str) {
        self.selected = map.to_owned();
        self.service.catalog_poll = None;
        self.service.asset = MapAssets::default();
    }

    pub(crate) fn suspend(&mut self, cx: &mut Cx) {
        self.cloud.suspend(cx);
        self.set_tool(cx, None);
        self.service.active = false;
        self.service.status_received = None;
        self.service.status_task = Task::default();
        self.service.status_poll = None;
        self.service.catalog_poll = None;
        self.service.cost = CostOverlay::default();
    }

    fn effective_map_name(&self) -> &str {
        if let Some(status) = self
            .service
            .status
            .as_ref()
            .filter(|status| status.active())
        {
            return status.map.as_deref().unwrap_or_default();
        }
        self.service
            .maps
            .iter()
            .find(|map| map.name == self.selected)
            .map(|map| map.name.as_str())
            .or_else(|| self.service.maps.first().map(|map| map.name.as_str()))
            .unwrap_or("")
    }

    fn effective_map(&self) -> Option<&SavedMap> {
        let name = self.effective_map_name();
        self.service.maps.iter().find(|map| map.name == name)
    }

    pub(crate) fn sync(&mut self, cx: &mut Cx, api: &Api) {
        let light = frame::light_mode();
        let theme = (light, cx.reload_generation);
        if self.themed != Some(theme) {
            frame::apply_light(cx, &self.root, THEMED, light);
            self.root
                .widget(cx, ids!(cloud_panel.solid_model))
                .set_visible(cx, false);
            self.themed = Some(theme);
        }
        self.cloud.theme(cx, light);
        let origin_changed = self.service.attachment != api.id();
        if origin_changed {
            self.service = ServiceState {
                attachment: api.id(),
                ..ServiceState::default()
            };
            self.speed_draft = None;
            self.variant.clear();
            self.waypoints = WaypointEditor::default();
            self.set_tool(cx, None);
        }
        let resumed = !self.service.active;
        self.service.active = true;
        let now = Instant::now();
        let status_changed = self.service.poll(api, now);
        if !self.service.variants.variants.contains(&self.variant) {
            self.variant.clone_from(&self.service.variants.default);
        }
        let map_name = self.effective_map_name().to_owned();
        self.waypoints.set_map(&map_name);
        if let Some(result) = self.waypoints.poll() {
            self.service.command_message = result.err().unwrap_or_default();
        }
        let map_changed = self.rendered_map != map_name;
        if map_changed {
            self.set_tool(cx, None);
        }
        let map = self.effective_map().cloned();
        let assets_changed = self.service.asset.sync(api, map, now);
        let status_for_map = self
            .service
            .fresh(now)
            .filter(|status| status.running() && status.map.as_deref() == Some(&map_name));
        let selected_cost = status_for_map.and_then(|status| self.cost_layer.selection(status));
        let visible_telemetry = status_for_map.is_some();
        let cost_changed = self.service.cost.sync(api, &map_name, selected_cost, now);
        if status_changed && (visible_telemetry || self.visible_telemetry)
            || assets_changed
            || cost_changed
            || map_changed
            || origin_changed
            || resumed
            || self.visible_telemetry != visible_telemetry
            || self.rendered_waypoints != self.waypoints.revision
        {
            self.visible_telemetry = visible_telemetry;
            self.rendered_map = map_name;
            self.rendered_waypoints = self.waypoints.revision;
            self.render_scene(cx, now, map_changed || origin_changed);
        }
        self.refresh_controls(cx, now);
    }

    fn render_scene(&mut self, cx: &mut Cx, now: Instant, fit: bool) {
        let status = self
            .service
            .fresh(now)
            .filter(|status| status.running() && status.map.as_deref() == Some(&self.rendered_map));
        let pose = status.and_then(|status| status.pose.as_ref());
        let goal = status
            .and_then(|status| status.goal.as_ref())
            .filter(|goal| matches!(goal.state.as_str(), "pending" | "active" | "canceling"));
        let draft = self.waypoints.goals();
        let preview = !draft.is_empty()
            && !status.is_some_and(Status::mission_running)
            && (goal.is_none() || self.tool == Some(PickMode::Waypoint));
        let draft_path: Vec<_> = preview
            .then(|| draft.iter().map(|waypoint| waypoint.position()).collect())
            .unwrap_or_default();
        let marker = if preview {
            draft.get(self.waypoints.selected()).copied()
        } else {
            goal.map(|goal| Waypoint {
                x: goal.x,
                y: goal.y,
                yaw: goal.yaw,
            })
        };
        let scan = status
            .map(|status| status.scan.as_slice())
            .unwrap_or_default();
        let global = status
            .map(|status| status.global_path.as_slice())
            .unwrap_or_default();
        let global = if preview {
            draft_path.as_slice()
        } else {
            global
        };
        let local = status
            .map(|status| status.local_path.as_slice())
            .unwrap_or_default();
        let grid = self.service.asset.grid.clone();
        self.scene_version = self.scene_version.wrapping_add(1);
        let xy = |points: &[[f32; 3]]| points.iter().map(|&[x, y, _]| [x, y]).collect();
        let map = self.root.dviz_map2_d(cx, ids!(grid_view));
        update_label(
            cx,
            &self.root,
            ids!(legend_goal),
            if preview { "Waypoint" } else { "Goal" },
        );
        update_label(
            cx,
            &self.root,
            ids!(legend_global),
            if preview {
                "Waypoint order"
            } else {
                "Global path"
            },
        );
        map.set_scene(
            cx,
            &NavScene {
                grid: grid.clone(),
                costmap: self.service.cost.grid.clone(),
                pose: pose.map(|pose| Pose2D {
                    x: pose.x,
                    y: pose.y,
                    yaw: pose.yaw,
                }),
                goal: marker.map(|goal| {
                    (
                        [goal.x as f32, goal.y as f32],
                        [0.4 * goal.yaw.cos() as f32, 0.4 * goal.yaw.sin() as f32],
                    )
                }),
                scan: xy(scan),
                plan: xy(global),
                trail: xy(local),
                updated: self.scene_version,
                ..NavScene::default()
            },
        );
        if fit {
            map.fit(cx);
        }
        self.cloud.show(
            cx,
            CloudScene {
                map: self.service.asset.cloud.clone().unwrap_or_default(),
                floor: grid,
                scan: scan.into(),
                plan: global.into(),
                trajectory: local.into(),
                pose: pose.map(|pose| [pose.x as f32, pose.y as f32, pose.z as f32]),
                goal: marker.map(Waypoint::position),
            },
        );
    }

    fn refresh_controls(&mut self, cx: &mut Cx, now: Instant) {
        let status = self.service.fresh(now);
        let active = self.service.status.as_ref().is_some_and(Status::active);
        let map = self.effective_map();
        let map_name = self.effective_map_name();
        let mut controls =
            Controls::new(status, map, self.service.asset.grid.is_some(), self.busy());
        controls.cancel = !self.service.command.busy() && status.is_some_and(can_cancel);
        let waypoint_controls = WaypointControls::new(&controls, map, &self.waypoints);
        let mission_status = status
            .and_then(|status| status.mission.as_ref())
            .map(|mission| {
                if mission.running() {
                    format!(
                        "Mission in progress · {} / {}",
                        mission.index.saturating_add(1).min(mission.total),
                        mission.total
                    )
                } else {
                    format!(
                        "Mission {} · {} waypoints",
                        display_state(&mission.state).to_lowercase(),
                        mission.total
                    )
                }
            })
            .unwrap_or_default();
        let waypoint_mission = status
            .and_then(|status| status.mission.as_ref())
            .is_some_and(|mission| mission.running() && mission.total > 1);
        let mut map_labels: Vec<_> = self
            .service
            .maps
            .iter()
            .map(|map| map.name.clone())
            .collect();
        if !map_name.is_empty() && !map_labels.iter().any(|name| name == map_name) {
            map_labels.push(map_name.to_owned());
        }
        if map_labels.is_empty() {
            map_labels.push(
                if active {
                    "Active map unavailable"
                } else if self.service.catalog_poll.is_none() || self.service.catalog_task.busy() {
                    "Loading saved maps…"
                } else {
                    "No saved maps"
                }
                .to_owned(),
            );
        }
        let map_index = map_labels
            .iter()
            .position(|name| name == map_name)
            .unwrap_or(0);
        let map_detail = map
            .and_then(|map| map.grid.as_ref().map(|grid| (map, grid)))
            .map(|(map, grid)| {
                let width = grid.width as f32 * grid.resolution;
                let height = grid.height as f32 * grid.resolution;
                let cloud = match &self.service.asset.cloud {
                    Some(points) => format!("{} points", points.len()),
                    None if map.has_cloud => "3D point cloud".to_owned(),
                    None => "Occupancy grid only".to_owned(),
                };
                format!(
                    "{width:.1} × {height:.1} m · {:.3} m/cell\n{cloud}",
                    grid.resolution
                )
            })
            .unwrap_or_default();
        let asset_status = if let Some(error) = &self.service.catalog_error {
            format!("Saved maps: {error}")
        } else if let Some(error) = &self.service.asset.grid_error {
            format!("Occupancy grid: {error}")
        } else if let Some(error) = &self.service.asset.cloud_error {
            format!("Point cloud: {error}")
        } else if self.service.asset.grid_task.busy() || self.service.asset.cloud_task.busy() {
            "Loading map assets…".to_owned()
        } else {
            String::new()
        };
        let mut variant_labels = self.service.variants.variants.clone();
        let variant = self
            .service
            .status
            .as_ref()
            .filter(|status| status.active())
            .and_then(|status| status.variant.as_deref())
            .unwrap_or(&self.variant);
        if !variant.is_empty() && !variant_labels.iter().any(|name| name == variant) {
            variant_labels.push(variant.to_owned());
        }
        if variant_labels.is_empty() {
            variant_labels.push("Service default".to_owned());
        }
        let variant_index = variant_labels
            .iter()
            .position(|name| name == variant)
            .unwrap_or(0);
        let localizer = match self
            .service
            .status
            .as_ref()
            .filter(|status| status.active())
            .and_then(|s| s.localizer.as_deref())
        {
            Some("gt") => Localizer::GroundTruth,
            Some("amcl") => Localizer::Amcl,
            _ => self.localizer,
        };

        let sim_running = status.is_some_and(|status| status.sim_running);
        let sim_state = status
            .map_or("—", |status| {
                display_state(
                    if matches!(status.sim.job.as_str(), "restarting" | "stopping") {
                        &status.sim.job
                    } else {
                        &status.sim.state
                    },
                )
            })
            .to_owned();
        let sim_details = simulation_detail(status, map);
        let nav_state = status
            .map_or("—", |status| display_state(&status.state))
            .to_owned();
        let nav_details = navigation_detail(status, map);
        let speed = status.and_then(|status| status.speed.clone());
        let nav_running = status.is_some_and(Status::running);
        let goal_state = status
            .and_then(|status| status.goal.as_ref())
            .map(|goal| {
                format!(
                    "{} · x {:.2} · y {:.2} · {:.0}°",
                    display_state(&goal.state),
                    goal.x,
                    goal.y,
                    goal.yaw.to_degrees()
                )
            })
            .unwrap_or_default();
        let service_status = match (&self.service.status_error, status) {
            (Some(error), _) => format!("Nav · {error}"),
            (_, Some(status)) => telemetry_line(status),
            _ if self.service.command.busy() => "Nav · Sending request…".to_owned(),
            _ => "Connecting to the Nav service…".to_owned(),
        };
        let action_status = self.service.command_message.clone();

        self.sync_selectors(
            cx,
            map_labels,
            map_index,
            variant_labels,
            variant_index,
            localizer,
        );
        for (path, disabled) in [
            (
                ids!(nav_map_choice) as &[LiveId],
                active || self.busy() || self.service.maps.is_empty(),
            ),
            (
                ids!(variant_choice),
                active || self.busy() || self.service.variants.variants.is_empty(),
            ),
            (ids!(localizer_choice), active || self.busy()),
            (ids!(speed_slider), !controls.speed),
        ] {
            let widget = self.root.widget(cx, path);
            if widget.disabled(cx) != disabled {
                widget.set_disabled(cx, disabled);
            }
        }
        set_text(
            &self.root,
            cx,
            ids!(sim_toggle),
            if sim_running {
                "Stop simulation"
            } else {
                "Start simulation"
            },
        );
        set_text(
            &self.root,
            cx,
            ids!(cancel_goal),
            if waypoint_mission {
                "Cancel mission"
            } else {
                "Cancel goal"
            },
        );
        set_text(
            &self.root,
            cx,
            ids!(nav_toggle),
            if active {
                "Stop navigation"
            } else {
                "Start navigation"
            },
        );
        self.root
            .widget(cx, ids!(sim_restart))
            .set_visible(cx, controls.restart_sim);
        for (path, enabled) in [
            (ids!(sim_toggle) as &[LiveId], controls.toggle_sim),
            (ids!(sim_restart), controls.restart_sim),
            (ids!(nav_toggle), controls.toggle_nav),
            (ids!(pose_tool), controls.pose),
            (ids!(goal_tool), controls.goal),
            (ids!(cancel_goal), controls.cancel),
        ] {
            self.root.button(cx, path).set_enabled(cx, enabled);
        }
        let map_tool = self.root.dviz_map2_d(cx, ids!(grid_view)).tool();
        let wanted = self.tool.filter(|mode| {
            Some(mode.tool_kind()) == map_tool
                && match mode {
                    PickMode::InitialPose => controls.pose,
                    PickMode::Goal => controls.goal,
                    PickMode::Waypoint => waypoint_controls.pick,
                }
        });
        self.set_tool(cx, wanted);
        let goal_details = match wanted {
            Some(PickMode::InitialPose) => "Drag on the map to set the initial pose and heading.",
            Some(PickMode::Goal) => "Click to place a goal or drag to choose its heading.",
            _ => &goal_state,
        };
        self.refresh_waypoints(cx, waypoint_controls, &mission_status);
        let mut speed_text = String::new();
        if let Some(speed) = &speed {
            if speed.available() {
                if self.speed_range != speed.range {
                    self.speed_range = speed.range;
                    let [min, max] = speed.range;
                    let mut slider = self.root.widget(cx, ids!(speed_slider));
                    script_apply_eval!(cx, slider, {min: #(min) max: #(max)});
                }
                let scale = self.speed_draft.unwrap_or(speed.scale);
                let slider = self.root.slider(cx, ids!(speed_slider));
                if !slider.has_text_focus(cx)
                    && slider
                        .value()
                        .is_none_or(|shown| (shown - scale).abs() > 0.001)
                {
                    slider.set_value(cx, scale);
                }
                let limit = speed
                    .max_v
                    .filter(|_| speed.scale > 0.0)
                    .map(|v| v / speed.scale * scale);
                speed_text = limit.map_or_else(
                    || format!("{scale:.2}×"),
                    |limit| format!("{scale:.2}× · {limit:.2} m/s"),
                );
                if nav_running && !speed.applied {
                    speed_text.push_str(" · Waiting for Nav2");
                }
            }
            if let Some(error) = &speed.error {
                if !speed_text.is_empty() {
                    speed_text.push('\n');
                }
                speed_text.push_str(error);
            }
        }
        let speed_changed = self
            .speed_draft
            .zip(speed.as_ref())
            .is_some_and(|(draft, speed)| (draft - speed.scale).abs() > 0.001);
        self.root
            .button(cx, ids!(speed_apply))
            .set_enabled(cx, controls.speed && speed_changed);
        update_label(cx, &self.root, ids!(sim_state), &sim_state);
        update_label(cx, &self.root, ids!(nav_state), &nav_state);
        update_label(cx, &self.root, ids!(service_status), &service_status);
        for (path, message) in [
            (ids!(map_details) as &[LiveId], map_detail.as_str()),
            (ids!(asset_status), asset_status.as_str()),
            (ids!(sim_details), sim_details.as_str()),
            (ids!(nav_details), nav_details.as_str()),
            (ids!(goal_details), goal_details),
            (ids!(speed_status), speed_text.as_str()),
            (ids!(action_status), action_status.as_str()),
        ] {
            update_label(cx, &self.root, path, message);
            self.root
                .widget(cx, path)
                .set_visible(cx, !message.is_empty());
        }
    }

    fn sync_selectors(
        &mut self,
        cx: &mut Cx,
        map_labels: Vec<String>,
        map_index: usize,
        variant_labels: Vec<String>,
        variant_index: usize,
        localizer: Localizer,
    ) {
        let maps = self.root.drop_down(cx, ids!(nav_map_choice));
        if self.map_labels != map_labels {
            self.map_labels = map_labels;
            maps.set_labels(cx, self.map_labels.clone());
        }
        maps.set_selected_item(cx, map_index);
        let variants = self.root.drop_down(cx, ids!(variant_choice));
        if self.variant_labels != variant_labels {
            self.variant_labels = variant_labels;
            variants.set_labels(cx, self.variant_labels.clone());
        }
        variants.set_selected_item(cx, variant_index);
        self.root
            .drop_down(cx, ids!(localizer_choice))
            .set_selected_item(cx, usize::from(localizer == Localizer::GroundTruth));
    }

    fn refresh_waypoints(&mut self, cx: &mut Cx, controls: WaypointControls, mission_status: &str) {
        let goals = self.waypoints.goals();
        let mut labels: Vec<_> = goals
            .iter()
            .enumerate()
            .map(|(index, goal)| {
                format!(
                    "{}. {:.2}, {:.2} · {:.0}°",
                    index + 1,
                    goal.x,
                    goal.y,
                    goal.yaw.to_degrees()
                )
            })
            .collect();
        if labels.is_empty() {
            labels.push("No waypoints".to_owned());
        }
        let choice = self.root.drop_down(cx, ids!(waypoint_choice));
        if self.waypoint_labels != labels {
            self.waypoint_labels = labels;
            choice.set_labels(cx, self.waypoint_labels.clone());
        }
        choice.set_selected_item(cx, self.waypoints.selected());
        let list = self.root.widget(cx, ids!(waypoint_choice));
        if list.disabled(cx) != goals.is_empty() {
            list.set_disabled(cx, goals.is_empty());
        }
        for (path, enabled) in [
            (ids!(waypoint_pick) as &[LiveId], controls.pick),
            (ids!(waypoint_clear), controls.edit_list),
            (ids!(waypoint_remove), controls.edit_list),
            (ids!(waypoint_save), controls.save),
            (ids!(waypoint_reload), controls.reload),
            (ids!(waypoint_run), controls.run),
        ] {
            self.root.button(cx, path).set_enabled(cx, enabled);
        }
        let picking = self.tool == Some(PickMode::Waypoint);
        set_text(
            &self.root,
            cx,
            ids!(waypoint_pick),
            if picking {
                "Finish picking"
            } else {
                "Add waypoint"
            },
        );
        let run_button = if goals.is_empty() {
            "Run waypoints".to_owned()
        } else {
            format!(
                "Run {} waypoint{}",
                goals.len(),
                if goals.len() == 1 { "" } else { "s" }
            )
        };
        set_text(&self.root, cx, ids!(waypoint_run), &run_button);
        let status = if picking {
            "Click to add waypoints or drag to choose their heading.".to_owned()
        } else {
            self.waypoints.summary()
        };
        update_label(cx, &self.root, ids!(waypoint_status), &status);
        update_label(cx, &self.root, ids!(mission_status), mission_status);
        self.root
            .widget(cx, ids!(mission_status))
            .set_visible(cx, !mission_status.is_empty());
    }

    fn busy(&self) -> bool {
        self.service.command.busy() || self.waypoints.busy()
    }

    fn set_tool(&mut self, cx: &mut Cx, tool: Option<PickMode>) {
        let map = self.root.dviz_map2_d(cx, ids!(grid_view));
        let kind = tool.map(PickMode::tool_kind);
        if map.tool() != kind {
            map.set_tool(cx, kind);
        }
        if self.tool == tool {
            return;
        }
        self.tool = tool;
        let light = frame::light_mode();
        for &(path, kind) in PICK_BUTTONS {
            frame::sync_nav_button(cx, &self.root.widget(cx, path), tool == Some(kind), light);
        }
    }

    pub(crate) fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions, api: &Api) -> bool {
        if !self.service.active || self.service.attachment != api.id() {
            return false;
        }
        let mut changed = self.cloud.handle_actions(cx, actions);
        let grid = self.root.dviz_map2_d(cx, ids!(grid_view));
        if self.root.button(cx, ids!(grid_fit)).clicked(actions) {
            grid.fit(cx);
            changed = true;
        }
        if let Some(index) = self
            .root
            .drop_down(cx, ids!(costmap_choice))
            .changed(actions)
        {
            self.cost_layer = match index {
                1 => CostLayer::Global,
                2 => CostLayer::Local,
                _ => CostLayer::Off,
            };
            changed = true;
        }
        let active = self.service.status.as_ref().is_some_and(Status::active);
        if !active && !self.busy() {
            if let Some(index) = self
                .root
                .drop_down(cx, ids!(nav_map_choice))
                .changed(actions)
            {
                if let Some(map) = self.service.maps.get(index) {
                    self.selected.clone_from(&map.name);
                    changed = true;
                }
            }
            if let Some(index) = self
                .root
                .drop_down(cx, ids!(variant_choice))
                .changed(actions)
            {
                if let Some(variant) = self.service.variants.variants.get(index) {
                    self.variant.clone_from(variant);
                    changed = true;
                }
            }
            if let Some(index) = self
                .root
                .drop_down(cx, ids!(localizer_choice))
                .changed(actions)
            {
                self.localizer = if index == 1 {
                    Localizer::GroundTruth
                } else {
                    Localizer::Amcl
                };
                changed = true;
            }
        }
        let now = Instant::now();
        let Some(status) = self.service.fresh(now) else {
            return changed;
        };
        let map = self.effective_map().cloned();
        let map = map.as_ref();
        let mut controls = Controls::new(
            Some(status),
            map,
            self.service.asset.grid.is_some(),
            self.busy(),
        );
        controls.cancel = !self.service.command.busy() && can_cancel(status);
        let waypoints = WaypointControls::new(&controls, map, &self.waypoints);
        let speed = status.speed.as_ref();
        let slider = self.root.slider(cx, ids!(speed_slider));
        if controls.speed
            && (slider.slided(actions).is_some() || slider.end_slide(actions).is_some())
        {
            self.speed_draft = slider.value();
            changed = true;
        }
        let clicked = |cx: &Cx, path: &[LiveId]| self.root.button(cx, path).clicked(actions);
        for &(path, mode) in PICK_BUTTONS {
            let enabled = match mode {
                PickMode::InitialPose => controls.pose,
                PickMode::Goal => controls.goal,
                PickMode::Waypoint => waypoints.pick,
            };
            if enabled && clicked(cx, path) {
                self.set_tool(cx, (self.tool != Some(mode)).then_some(mode));
                return true;
            }
        }
        let same_map = map.is_some_and(|map| map.name == self.rendered_map);
        if same_map && !self.busy() {
            if let Some(index) = self
                .root
                .drop_down(cx, ids!(waypoint_choice))
                .changed(actions)
            {
                self.waypoints.select(index);
                return true;
            }
            if waypoints.edit_list && clicked(cx, ids!(waypoint_clear)) {
                self.waypoints.clear();
                return true;
            }
            if waypoints.edit_list && clicked(cx, ids!(waypoint_remove)) {
                self.waypoints.remove_selected();
                return true;
            }
            if waypoints.reload && clicked(cx, ids!(waypoint_reload)) && self.waypoints.load(api) {
                self.set_tool(cx, None);
                self.service.command_message = "Loading saved waypoints…".to_owned();
                return true;
            }
            if waypoints.save && clicked(cx, ids!(waypoint_save)) && self.waypoints.save(api) {
                self.set_tool(cx, None);
                self.service.command_message = "Saving waypoints…".to_owned();
                return true;
            }
        }
        let command = if same_map && waypoints.run && clicked(cx, ids!(waypoint_run)) {
            Some(Command::Mission(self.waypoints.goals().to_vec()))
        } else if controls.toggle_sim && clicked(cx, ids!(sim_toggle)) {
            if status.sim_running {
                Some(Command::StopSimulation)
            } else {
                map.map(|map| Command::StartSimulation(map.name.clone()))
            }
        } else if controls.restart_sim && clicked(cx, ids!(sim_restart)) {
            map.map(|map| Command::RestartSimulation(map.name.clone()))
        } else if controls.toggle_nav && clicked(cx, ids!(nav_toggle)) {
            if status.running() {
                Some(Command::StopNavigation)
            } else {
                map.map(|map| Command::StartNavigation {
                    map: map.name.clone(),
                    variant: self.variant.clone(),
                    localizer: self.localizer,
                })
            }
        } else if controls.cancel && clicked(cx, ids!(cancel_goal)) {
            Some(Command::Cancel)
        } else if controls.speed && clicked(cx, ids!(speed_apply)) {
            self.speed_draft
                .zip(speed)
                .filter(|(value, speed)| {
                    (speed.range[0]..=speed.range[1]).contains(value)
                        && (*value - speed.scale).abs() > 0.001
                })
                .map(|(value, _)| Command::Speed(value))
        } else if let Some(pick) = grid.sent(actions) {
            let start = map.and_then(|map| map.grid.as_ref());
            let command = match pick {
                NavCommand::InitialPose { x, y, yaw }
                    if controls.pose
                        && self.tool == Some(PickMode::InitialPose)
                        && start.is_some_and(|grid| grid.contains(x, y))
                        && yaw.is_finite() =>
                {
                    Some(Command::InitialPose { x, y, yaw })
                }
                NavCommand::Goal { x, y, yaw }
                    if controls.goal
                        && self.tool == Some(PickMode::Goal)
                        && start.is_some_and(|grid| grid.contains(x, y)) =>
                {
                    let yaw = yaw
                        .or_else(|| status.pose.as_ref().map(|pose| pose.yaw))
                        .unwrap_or(0.0);
                    yaw.is_finite().then_some(Command::Goal { x, y, yaw })
                }
                NavCommand::Goal { x, y, yaw }
                    if same_map && waypoints.pick && self.tool == Some(PickMode::Waypoint) =>
                {
                    let yaw = yaw
                        .or_else(|| status.pose.as_ref().map(|pose| pose.yaw))
                        .unwrap_or(0.0);
                    if start.is_some_and(|grid| grid.contains(x, y)) && yaw.is_finite() {
                        self.waypoints.add(Waypoint { x, y, yaw });
                        self.service.command_message.clear();
                    } else {
                        self.service.command_message =
                            "Choose a waypoint inside the occupancy grid".to_owned();
                    }
                    self.set_tool(
                        cx,
                        (self.waypoints.goals().len() < MAX_WAYPOINTS)
                            .then_some(PickMode::Waypoint),
                    );
                    return true;
                }
                _ => None,
            };
            if command.is_none() && (controls.pose || controls.goal) {
                self.service.command_message =
                    "Choose a point inside the active occupancy grid".to_owned();
                changed = true;
            }
            command
        } else {
            None
        };
        if let Some(command) = command {
            if matches!(command, Command::Speed(_)) {
                self.speed_draft = None;
            }
            let api = api.clone();
            if self.service.command.spawn(move || command.send(&api)) {
                self.service.status_received = None;
                self.service.status_task = Task::default();
                self.service.command_message = "Sending request…".to_owned();
                self.set_tool(cx, None);
                return true;
            }
        }
        changed
    }
}

#[derive(Default)]
struct Controls {
    toggle_sim: bool,
    restart_sim: bool,
    toggle_nav: bool,
    pose: bool,
    goal: bool,
    cancel: bool,
    speed: bool,
    edit_waypoints: bool,
    pick_waypoints: bool,
}

impl Controls {
    fn new(status: Option<&Status>, map: Option<&SavedMap>, loaded_grid: bool, busy: bool) -> Self {
        let Some(status) = status.filter(|_| !busy) else {
            return Self::default();
        };
        let can_switch_sim = !status.active() && !status.sim.switching();
        let has_scene = map.is_some_and(|map| map.preset.is_some());
        let startable = matches!(status.state.as_str(), "idle" | "exited");
        let map_matches = map.is_some_and(|map| status.map.as_deref() == Some(map.name.as_str()));
        Self {
            toggle_sim: can_switch_sim && (status.sim_running || has_scene),
            restart_sim: can_switch_sim
                && status.sim_running
                && has_scene
                && (status.sim.origin.as_deref() != Some("navigation")
                    || map.is_some_and(|map| status.scene_mismatch(map))),
            toggle_nav: status.running()
                || (startable
                    && status.sim_running
                    && !status.sim.switching()
                    && map.is_some_and(|map| map.grid.is_some() && !status.scene_mismatch(map))),
            pose: loaded_grid && map_matches && status.can_pose(),
            goal: loaded_grid && map_matches && status.can_goal() && !status.mission_running(),
            cancel: can_cancel(status),
            speed: status.speed.as_ref().is_some_and(|speed| speed.available()),
            edit_waypoints: map.is_some() && !status.mission_running(),
            pick_waypoints: loaded_grid && map.is_some() && !status.mission_running(),
        }
    }
}

fn can_cancel(status: &Status) -> bool {
    status.running()
        && (status.mission_running() || status.goal.as_ref().is_some_and(|goal| goal.cancelable()))
}

struct WaypointControls {
    pick: bool,
    edit_list: bool,
    save: bool,
    reload: bool,
    run: bool,
}

impl WaypointControls {
    fn new(controls: &Controls, map: Option<&SavedMap>, editor: &WaypointEditor) -> Self {
        let goals = editor.goals();
        let grid = map.and_then(|map| map.grid.as_ref());
        let valid = !goals.is_empty()
            && goals.len() <= MAX_WAYPOINTS
            && grid.is_some_and(|grid| {
                goals
                    .iter()
                    .all(|goal| goal.yaw.is_finite() && grid.contains(goal.x, goal.y))
            });
        Self {
            pick: controls.pick_waypoints && goals.len() < MAX_WAYPOINTS,
            edit_list: controls.edit_waypoints && !goals.is_empty(),
            save: controls.edit_waypoints && valid,
            reload: controls.edit_waypoints,
            run: controls.goal && valid,
        }
    }
}

fn simulation_detail(status: Option<&Status>, map: Option<&SavedMap>) -> String {
    let Some(status) = status else {
        return String::new();
    };
    if let Some(error) = &status.sim.error {
        return error.clone();
    }
    let world = if status.sim_running {
        status.sim_preset.as_deref()
    } else {
        map.and_then(|map| map.preset.as_deref())
    };
    let mut details = world
        .map(|world| format!("Scene {world}"))
        .unwrap_or_else(|| {
            if map.is_some() {
                "This map has no assigned simulation scene".to_owned()
            } else {
                String::new()
            }
        });
    if status.sim_running {
        if let Some(origin) = &status.sim.origin {
            let origin = match origin.as_str() {
                "mapping" => "Mapping",
                "navigation" => "Navigation",
                "monitor" => "Monitor",
                other => other,
            };
            if !details.is_empty() {
                details.push_str(" · ");
            }
            details.push_str(&format!("Started in {origin}"));
        }
    }
    details
}

fn navigation_detail(status: Option<&Status>, map: Option<&SavedMap>) -> String {
    let Some(status) = status else {
        return String::new();
    };
    if status.running() {
        if !status.tf_ok {
            return "Waiting for map localization".to_owned();
        }
        if !status.ready {
            return "Waiting for Nav2 to accept goals".to_owned();
        }
        return "Nav2 ready".to_owned();
    }
    if status.active() {
        return String::new();
    }
    if let Some(exit) = status.exit_code.filter(|code| *code > 0) {
        return format!("Nav2 exited with code {exit}");
    }
    let Some(map) = map else {
        return "Choose a saved map".to_owned();
    };
    if !status.sim_running {
        return "Start simulation to enable Nav2".to_owned();
    }
    if status.scene_mismatch(map) {
        return "The running scene differs from the selected map".to_owned();
    }
    String::new()
}

fn telemetry_line(status: &Status) -> String {
    let mut summary = format!(
        "Nav connected · Nav2 {}",
        display_state(&status.state).to_lowercase()
    );
    if !status.running() {
        return summary;
    }
    if let Some(pose) = &status.pose {
        summary.push_str(&format!(
            " · Pose {:.2}, {:.2} m · {:.0}°",
            pose.x,
            pose.y,
            pose.yaw.to_degrees()
        ));
    }
    if let Some(age) = status.age {
        summary.push_str(&format!(" · TF {age:.1} s"));
    }
    if let Some(error) = &status.error {
        summary.push_str(&format!(" · {error}"));
    } else {
        summary.push_str(&format!(
            " · Laser {} · Global {} · Local {}",
            status.scan.len(),
            status.global_path.len(),
            status.local_path.len()
        ));
    }
    summary
}

fn display_state(state: &str) -> &str {
    match state {
        "idle" => "Idle",
        "starting" => "Starting",
        "running" => "Running",
        "stopping" => "Stopping",
        "restarting" => "Restarting",
        "exited" => "Exited",
        "pending" => "Pending",
        "active" => "Active",
        "canceling" => "Canceling",
        "canceled" => "Canceled",
        "succeeded" => "Succeeded",
        "aborted" => "Aborted",
        "rejected" => "Rejected",
        "" => "—",
        other => other,
    }
}

fn set_text(root: &WidgetRef, cx: &mut Cx, path: &[LiveId], text: &str) {
    let button = root.button(cx, path);
    if button.text() != text {
        button.set_text(cx, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_plugin_dviz::DvizMapAction;
    use dviz_protocol::{Grid2DHeader, GridKind};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn native_simulation_click_posts_only_to_the_active_service() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let other = Api::new("http://127.0.0.1:1").unwrap();
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let root = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            dorobot_plugin_dviz::DvizPlugin.register(vm);
            crate::script_mod(vm);
            crate::viewport::script_mod(vm);
            crate::cloud_panel::script_mod(vm);
            script_mod(vm);
            let value = script_eval!(vm, { mod.widgets.SlamNavNavigationPage{} });
            let root = WidgetRef::script_from_value(vm, value);
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
            root
        });
        let mut page = ServiceNavigation::new(&cx, root.clone());
        page.service.attachment = api.id();
        page.service.active = true;
        page.service.status = Some(
            serde_json::from_value(serde_json::json!({
                "state": "idle", "sim": { "state": "idle", "job": "idle" },
            }))
            .unwrap(),
        );
        page.service.maps = vec![SavedMap {
            name: "office".to_owned(),
            preset: Some("office".to_owned()),
            has_cloud: false,
            grid: Some(assets::SavedGrid {
                width: 2,
                height: 2,
                resolution: 1.0,
                origin: [0.0; 3],
            }),
        }];
        page.service.asset.grid = Some(GridLayer {
            header: Grid2DHeader {
                width: 2,
                height: 2,
                resolution: 1.0,
                origin: [0.0; 3],
                kind: GridKind::Occupancy,
            },
            cells: Arc::new(vec![0; 4]),
            generation: 0,
        });
        page.rendered_map = "office".to_owned();
        page.waypoints.set_map("office");
        page.refresh_controls(&mut cx, Instant::now());
        assert_eq!(
            root.drop_down(&cx, ids!(nav_map_choice)).selected_label(),
            "office"
        );
        let button = root.button(&cx, ids!(sim_toggle));
        assert!(!button.is_empty());
        let click = cx.capture_actions(|cx| {
            cx.widget_action(
                button.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            );
        });
        assert!(!page.handle_actions(&mut cx, &click, &api));
        page.service.status_received = Some(Instant::now());
        assert!(!page.handle_actions(&mut cx, &click, &other));
        let pick_button = click_button(&mut cx, &root, ids!(waypoint_pick));
        assert!(page.handle_actions(&mut cx, &pick_button, &api));
        let grid = root.dviz_map2_d(&cx, ids!(grid_view));
        for x in [0.5, 1.0] {
            let pick = cx.capture_actions(|cx| {
                cx.widget_action(
                    grid.widget_uid(),
                    DvizMapAction::Send(NavCommand::Goal {
                        x,
                        y: 1.0,
                        yaw: Some(0.25),
                    }),
                )
            });
            assert!(page.handle_actions(&mut cx, &pick, &api));
        }
        assert_eq!(
            page.waypoints
                .goals()
                .iter()
                .map(|goal| goal.x)
                .collect::<Vec<_>>(),
            [0.5, 1.0]
        );
        let run = click_button(&mut cx, &root, ids!(waypoint_run));
        assert!(!page.handle_actions(&mut cx, &run, &api), "Nav2 is idle");
        let clear = click_button(&mut cx, &root, ids!(waypoint_clear));
        assert!(page.handle_actions(&mut cx, &clear, &api));
        assert!(page.waypoints.goals().is_empty());
        assert!(page.handle_actions(&mut cx, &click, &api));
        assert!(!page.handle_actions(&mut cx, &click, &api));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("Expected one simulation request: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = String::new();
        let mut reader = BufReader::new(&mut stream);
        reader.read_line(&mut request).unwrap();
        assert_eq!(
            request.trim(),
            "POST /api/navigation/sim/start?name=office HTTP/1.1"
        );
        loop {
            request.clear();
            if reader.read_line(&mut request).unwrap() == 0 || request == "\r\n" {
                break;
            }
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
        page.suspend(&mut cx);
        assert!(!page.handle_actions(&mut cx, &click, &api));
        assert!(root.widget(&cx, ids!(estop)).is_empty());
    }

    fn click_button(cx: &mut Cx, root: &WidgetRef, path: &[LiveId]) -> ActionsBuf {
        let button = root.button(cx, path);
        assert!(!button.is_empty());
        cx.capture_actions(|cx| {
            cx.widget_action(
                button.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        })
    }
}
