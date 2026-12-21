use dorobot_plugin_dviz::{DvizNavPanel, DvizSession, SessionOptions};
use dorobot_studio_core::{
    api::Backend,
    ui::frame::{self, Themed},
};
use dorobot_studio_plugin::*;
use std::sync::Arc;

mod nav_service;
mod service_navigation;
mod cancel;
mod cloud_panel;
mod evaluation_page;
mod mapping_client;
mod mapping_panel;
mod maps_page;
mod monitor_page;
mod playback_page;
mod plugins_page;
mod replay;
mod service_panels;
mod service_settings;
mod service_tasks;
mod settings;
mod viewport;

use nav_service::Connection;
use service_navigation::ServiceNavigation;
use cancel::NavCancellation;
use cloud_panel::CloudPanel;
use evaluation_page::EvaluationPage;
use mapping_panel::{update_label, MappingPanel};
use maps_page::MapsPage;
use monitor_page::MonitorPage;
use playback_page::PlaybackPage;
use plugins_page::PluginsPage;
use service_panels::{ServiceMonitor, ServicePlugins};
use service_tasks::ServiceTasks;
use settings::SettingsPage;
use viewport::CloudScene;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    mod.widgets.SlamSidebarButton = mod.widgets.ux.QuietButton{
        width: Fill height: 36.0 min_height: 36.0 align: Align{x: 0.0 y: 0.5}
        padding: Inset{left: 12.0 right: 10.0 top: 0.0 bottom: 0.0}
        draw_text +: {
            text_style: mod.widgets.ux.TEXT_NAV{}
            get_color: fn() {
                let ink = mix(#xD1D9E4, #x3B4A5D, self.light)
                let accent = mix(#x8DE3F2, #x00677F, self.light)
                return mix(ink, accent, max(self.on, self.hover * 0.6))
            }
        }
        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let base = mix(#x253D4D, #xE8F8FC, self.light)
                let edge = mix(#x24596D, #xBDE7F1, self.light)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 7.0)
                sdf.fill_keep(mix(#x00000000, base, max(self.on, max(self.down, self.hover * 0.5))))
                sdf.stroke(mix(#x00000000, edge, max(self.focus, self.on)), 1.0)
                sdf.box(1.0, 9.0, 2.5, self.rect_size.y - 18.0, 1.25)
                sdf.fill(mix(#x00000000, mix(#x6BD8ED, #x007C9A, self.light), self.on))
                return sdf.result
            }
        }
    }

    mod.widgets.SlamInspectorSelect = DropDown{
        width: Fill height: 32.0 margin: 0.0
        padding: Inset{left: 10.0 right: 24.0}
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() {
                let p = self.pos * self.rect_size
                let sdf = Sdf2d.viewport(p)
                let base = mix(#x242428, #xFFFFFF, self.light)
                let hover = mix(#x30343C, #xF2F6FA, self.light)
                let edge = mix(#x48484A, #xD1D1D6, self.light)
                let accent = mix(#x64B5FF, #x0060CC, self.light)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                sdf.fill_keep(mix(base, hover, max(self.hover, self.active)))
                sdf.stroke(mix(edge, accent, max(self.focus, self.active)), 1.0)
                let x = self.rect_size.x - 13.0
                let y = self.rect_size.y * 0.5
                sdf.move_to(x - 3.5, y - 2.0)
                sdf.line_to(x, y + 1.5)
                sdf.line_to(x + 3.5, y - 2.0)
                sdf.stroke(mix(#xB1BAC5, #x596879, self.light), 1.1)
                return sdf.result
            }
        }
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.ux.TEXT_BODY{}
            get_color: fn() {
                let ink = mix(#xF5F5F7, #x1C1C1E, self.light)
                return mix(ink, mix(#x96969E, #x747881, self.light), self.disabled)
            }
        }
    }
}

pub struct SlamNavConsolePlugin;

impl StudioPlugin for SlamNavConsolePlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.slam_nav_console",
            title: "SLAM Nav",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "slam_nav_console",
                title: "SLAM Nav",
                legacy_screen: None,
            }],
        }
    }

    fn register(&self, vm: &mut ScriptVm) {
        script_mod(vm);
        viewport::script_mod(vm);
        cloud_panel::script_mod(vm);
        mapping_panel::params::script_mod(vm);
        mapping_panel::script_mod(vm);
        playback_page::script_mod(vm);
        maps_page::script_mod(vm);
        evaluation_page::script_mod(vm);
        monitor_page::script_mod(vm);
        plugins_page::script_mod(vm);
        service_navigation::script_mod(vm);
        service_panels::script_mod(vm);
        service_settings::script_mod(vm);
        service_tasks::script_mod(vm);
        settings::script_mod(vm);
    }

    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        match panel {
            "slam_nav_console" => Ok(Box::new(Console::new(vm))),
            _ => Err(format!("Unknown SLAM Nav panel {panel}")),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Mapping,
    Playback,
    Maps,
    Navigation,
    Evaluation,
    Monitor,
    Plugins,
    Settings,
}

const PAGES: [(Page, &[LiveId], &[LiveId]); 8] = [
    (Page::Mapping, ids!(mapping_tab), ids!(mapping_page)),
    (Page::Playback, ids!(playback_tab), ids!(playback_page)),
    (Page::Maps, ids!(maps_tab), ids!(maps_page)),
    (
        Page::Navigation,
        ids!(navigation_tab),
        ids!(navigation_page),
    ),
    (
        Page::Evaluation,
        ids!(evaluation_tab),
        ids!(evaluation_page),
    ),
    (Page::Monitor, ids!(monitor_tab), ids!(monitor_page)),
    (Page::Plugins, ids!(plugins_tab), ids!(plugins_page)),
    (Page::Settings, ids!(settings_tab), ids!(settings_page)),
];

const WORKFLOW_NUMBERS: &[&[LiveId]] = &[
    ids!(mapping_number),
    ids!(playback_number),
    ids!(maps_number),
    ids!(navigation_number),
    ids!(evaluation_number),
];

struct Console {
    root: WidgetRef,
    mapping: MappingPanel,
    playback: PlaybackPage,
    maps: MapsPage,
    navigation: DvizNavPanel,
    nav_cloud: CloudPanel,
    service_navigation: ServiceNavigation,
    nav: Connection,
    service_tasks: ServiceTasks,
    evaluation: EvaluationPage,
    monitor: MonitorPage,
    service_monitor: ServiceMonitor,
    plugins: PluginsPage,
    service_plugins: ServicePlugins,
    settings: SettingsPage,
    session: &'static DvizSession,
    cancellation: Option<NavCancellation>,
    page: Page,
    settings_return: Page,
    nav_version: Option<(u64, u64, Option<String>)>,
    nav_trajectory: Arc<[[f32; 3]]>,
    nav_plan: Arc<[[f32; 3]]>,
    reflected_connection: Option<SessionOptions>,
    themed: Option<(f64, Page, u64)>,
}

impl Console {
    fn layout(vm: &mut ScriptVm) -> ScriptValue {
        script_eval!(vm, {
            use mod.prelude.widgets.*
            use mod.widgets.*
            let RailButton = mod.widgets.SlamSidebarButton{}
            let WorkflowButton = RailButton{padding: Inset{left: 36.0 right: 10.0}}
            let SettingsButton = RailButton{
                padding: Inset{left: 12.0 right: 4.0}
                draw_text +: {text_style: mod.widgets.ux.TEXT_NAV{font_size: 11.0}}
            }
            let WorkflowRow = View{width: Fill height: 36.0 flow: Overlay}
            let NumberColumn = View{width: 32.0 height: Fill flow: Right align: Align{y: 0.5}
                padding: Inset{left: 12.0}}
            let RailNumber = mod.widgets.DvizLabel{padding: 0.0 selectable: false
                draw_text +: {
                    text_style: mod.widgets.ux.TEXT_CHIP{}
                    get_color: fn() {return mix(#xA3BACB, #x566D81, self.light)}
                }}
            let RailRule = mod.widgets.SolidView{width: Fill height: 1.0 draw_bg +: {color: #x8FA5B440}}
            View{width: Fill height: Fill flow: Right spacing: 12.0 padding: 12.0
                sidebar := mod.widgets.ux.Card{width: 196.0 height: Fill flow: Down spacing: 10.0 padding: 12.0
                    draw_bg +: {border_radius: 12.0}
                    View{width: Fill height: Fit padding: Inset{left: 12.0 top: 5.0 bottom: 4.0}
                        rail_title := mod.widgets.DvizLabel{text: "SLAM Nav" padding: 0.0
                            draw_text +: {text_style: mod.widgets.ux.FONT_BOLD{font_size: 14.0}}}
                    }
                    RailRule{}
                    workspace_links := View{width: Fill height: Fill flow: Down spacing: 8.0
                        ScrollYView{width: Fill height: Fill flow: Down spacing: 4.0
                            WorkflowRow{
                                mapping_tab := WorkflowButton{text: "Mapping"}
                                NumberColumn{mapping_number := RailNumber{text: "01"}}
                            }
                            WorkflowRow{
                                playback_tab := WorkflowButton{text: "Playback"}
                                NumberColumn{playback_number := RailNumber{text: "02"}}
                            }
                            WorkflowRow{
                                maps_tab := WorkflowButton{text: "Maps"}
                                NumberColumn{maps_number := RailNumber{text: "03"}}
                            }
                            WorkflowRow{
                                navigation_tab := WorkflowButton{text: "Navigation"}
                                NumberColumn{navigation_number := RailNumber{text: "04"}}
                            }
                            WorkflowRow{
                                evaluation_tab := WorkflowButton{text: "Evaluation"}
                                NumberColumn{evaluation_number := RailNumber{text: "05"}}
                            }
                        }
                        RailRule{}
                        View{width: Fill height: Fit flow: Down spacing: 4.0
                            monitor_tab := WorkflowButton{text: "Monitor"}
                            plugins_tab := WorkflowButton{text: "Plugins"}
                            settings_tab := WorkflowButton{text: "Settings"}
                        }
                    }
                    settings_links := ScrollYView{width: Fill height: Fill visible: false flow: Down spacing: 4.0
                        settings_back := SettingsButton{text: "← Back"}
                        RailRule{}
                        settings_general_tab := SettingsButton{text: "General"}
                        settings_storage_tab := SettingsButton{text: "Data & storage"}
                        settings_experiment_tab := SettingsButton{text: "Experiment defaults"}
                        settings_safety_tab := SettingsButton{text: "Teleop & safety"}
                        settings_network_tab := SettingsButton{text: "Network & connection"}
                        settings_about_tab := SettingsButton{text: "About"}
                    }
                }
                View{width: Fill height: Fill flow: Down spacing: 6.0
                  service_tasks := mod.widgets.SlamServiceTasks{}
                  View{width: Fill height: Fill flow: Overlay
                    mapping_page := mod.widgets.SlamMappingPage{}
                    playback_page := mod.widgets.SlamPlaybackPage{visible: false}
                    maps_page := mod.widgets.SlamMapsPage{visible: false}
                    navigation_page := View{width: Fill height: Fill visible: false flow: Down spacing: 4.0
                        connection := mod.widgets.ux.Card{width: Fill height: Fit flow: Right spacing: 6.0 padding: 8.0 visible: false
                            nav_mode := TextInput{width: 75.0 height: 30.0 empty_text: "Mode"}
                            nav_endpoint := TextInput{width: Fill height: 30.0 empty_text: "Robot endpoint or multicast discovery"}
                            nav_prefix := TextInput{width: 90.0 height: 30.0 empty_text: "Topic prefix"}
                            nav_connect := mod.widgets.ux.PrimaryButton{text: "Connect"}
                            nav_disconnect := mod.widgets.ux.ToolButton{text: "Disconnect"}
                        }
                        connection_error := mod.widgets.DvizLabel{text: "" visible: false}
                        replay_notice := mod.widgets.ux.Card{
                            width: Fill height: Fit flow: Down padding: 14.0 spacing: 9.0 visible: false
                            replay_message := mod.widgets.DvizLabel{text: "Mapping replay is active."}
                            use_live_navigation := mod.widgets.ux.PrimaryButton{text: "Switch to live navigation"}
                        }
                        live_navigation := View{width: Fill height: Fill flow: Down spacing: 4.0
                            nav_panel := View{width: Fill height: Fill}
                        }
                        service_navigation := mod.widgets.SlamNavNavigationPage{visible: false}
                    }
                    evaluation_page := mod.widgets.SlamEvaluationPage{visible: false}
                    monitor_page := View{width: Fill height: Fill visible: false flow: Overlay
                        native_monitor := mod.widgets.SlamMonitorPage{}
                        service_monitor := mod.widgets.SlamServiceMonitor{visible: false}
                    }
                    plugins_page := View{width: Fill height: Fill visible: false flow: Overlay
                        native_plugins := mod.widgets.SlamPluginsPage{}
                        service_plugins := mod.widgets.SlamServicePlugins{visible: false}
                    }
                    settings_page := mod.widgets.SlamSettingsPage{visible: false}
                  }
                }
            }
        })
    }

    fn navigation_viewport_source(vm: &mut ScriptVm) -> ScriptValue {
        script_eval!(vm, {
            use mod.prelude.widgets.*
            use mod.widgets.*
            mod.widgets.SlamNavigationCloudPanel{}
        })
    }

    fn new(vm: &mut ScriptVm) -> Self {
        let layout = Self::layout(vm);
        let root = WidgetRef::script_from_value(vm, layout);
        let viewport = Self::navigation_viewport_source(vm);
        let viewport = WidgetRef::script_from_value(vm, viewport);
        let session = DvizSession::global();
        let navigation = DvizNavPanel::create_with_viewport(vm, session, viewport.clone());
        let mount = root.widget(vm.cx(), ids!(nav_panel));
        mount
            .borrow_mut::<View>()
            .expect("SLAM console Navigation mount is a View")
            .children
            .push((live_id!(dviz), navigation.root()));
        let cx = vm.cx_mut();
        cx.widget_tree_mark_dirty(mount.widget_uid());
        let mut nav = Connection::default();
        if let Some(address) = nav_service::configured_origin() {
            nav.attach(&address);
        }
        let settings_page = root.widget(cx, ids!(settings_page));
        let settings_links = root.widget(cx, ids!(settings_links));
        Self {
            mapping: MappingPanel::new(cx, root.widget(cx, ids!(mapping_page))),
            playback: PlaybackPage::new(cx, root.widget(cx, ids!(playback_page))),
            maps: MapsPage::new(cx, root.widget(cx, ids!(maps_page))),
            evaluation: EvaluationPage::new(cx, root.widget(cx, ids!(evaluation_page))),
            monitor: MonitorPage::new(cx, root.widget(cx, ids!(native_monitor))),
            plugins: PluginsPage::new(root.widget(cx, ids!(native_plugins))),
            service_monitor: ServiceMonitor::new(root.widget(cx, ids!(service_monitor))),
            service_tasks: ServiceTasks::new(root.widget(cx, ids!(service_tasks))),
            service_plugins: ServicePlugins::new(root.widget(cx, ids!(service_plugins))),
            service_navigation: ServiceNavigation::new(
                cx,
                root.widget(cx, ids!(service_navigation)),
            ),
            nav,
            settings: SettingsPage::new(cx, settings_page, settings_links),
            root,
            navigation,
            nav_cloud: CloudPanel::new(viewport),
            session,
            cancellation: NavCancellation::configured(),
            page: Page::Mapping,
            settings_return: Page::Mapping,
            nav_version: None,
            nav_trajectory: Arc::default(),
            nav_plan: Arc::default(),
            reflected_connection: None,
            themed: None,
        }
    }

    fn show_page(&mut self, cx: &mut Cx, page: Page) {
        if self.page == page {
            return;
        }
        self.suspend(cx);
        if page == Page::Settings {
            self.settings_return = self.page;
            self.settings.select(cx, settings::Section::General);
        }
        self.page = page;
        for (option, _, path) in PAGES {
            self.root.widget(cx, path).set_visible(cx, page == option);
        }
        self.root
            .widget(cx, ids!(workspace_links))
            .set_visible(cx, page != Page::Settings);
        self.root
            .widget(cx, ids!(settings_links))
            .set_visible(cx, page == Page::Settings);
        if page == Page::Navigation {
            self.show_navigation_source(cx);
        }
        self.root.redraw(cx);
    }

    fn show_navigation_source(&self, cx: &mut Cx) {
        let replay = self.mapping.is_replay();
        let service = self.nav.api.is_some();
        self.root
            .widget(cx, ids!(service_navigation))
            .set_visible(cx, service);
        self.root
            .widget(cx, ids!(replay_notice))
            .set_visible(cx, replay && !service);
        self.root
            .widget(cx, ids!(live_navigation))
            .set_visible(cx, !replay && !service);
        if replay || service {
            self.root
                .widget(cx, ids!(connection))
                .set_visible(cx, false);
            self.show_connection_error(cx, "");
        }
    }

    fn update_service_views(&mut self, cx: &mut Cx) {
        self.nav_cloud.suspend(cx);
        self.service_navigation.suspend(cx);
        self.service_navigation =
            ServiceNavigation::new(cx, self.root.widget(cx, ids!(service_navigation)));
        self.service_monitor.reset();
        self.service_plugins.reset();
        self.service_tasks.reset(cx);
        let service = self.nav.api.is_some();
        for (path, visible) in [
            (ids!(native_monitor), !service),
            (ids!(service_monitor), service),
            (ids!(native_plugins), !service),
            (ids!(service_plugins), service),
        ] {
            self.root.widget(cx, path).set_visible(cx, visible);
        }
        self.show_navigation_source(cx);
        self.root.redraw(cx);
    }

    fn suspend(&mut self, cx: &mut Cx) {
        match self.page {
            Page::Mapping => self.mapping.suspend(cx),
            Page::Playback => self.playback.suspend(cx),
            Page::Maps => self.maps.suspend(cx),
            Page::Navigation if self.nav.api.is_some() => self.service_navigation.suspend(cx),
            Page::Navigation => self.nav_cloud.suspend(cx),
            Page::Evaluation => self.evaluation.suspend(cx),
            Page::Monitor | Page::Plugins | Page::Settings => {}
        }
    }

    fn theme(&mut self, cx: &mut Cx, light: f64) {
        let style = (light, self.page, cx.reload_generation);
        if self.themed == Some(style) {
            return;
        }
        self.themed = Some(style);
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(sidebar), Themed::Bg),
                (ids!(rail_title), Themed::Text),
                (ids!(connection), Themed::Bg),
                (ids!(connection_error), Themed::Text),
                (ids!(replay_notice), Themed::Bg),
                (ids!(replay_message), Themed::Text),
                (ids!(use_live_navigation), Themed::Both),
                (ids!(nav_connect), Themed::Both),
                (ids!(nav_disconnect), Themed::Both),
            ],
            light,
        );
        for (page, path, _) in PAGES {
            let button = self.root.widget(cx, path);
            frame::sync_nav_button(cx, &button, self.page == page, light);
        }
        for path in WORKFLOW_NUMBERS {
            frame::apply_light(cx, &self.root, &[(path, Themed::Text)], light);
        }
    }

    fn show_workflow_numbers(&self, cx: &mut Cx, show: bool) {
        for path in WORKFLOW_NUMBERS {
            self.root.widget(cx, path).set_visible(cx, show);
        }
    }

    fn sync_nav_cloud(&mut self, cx: &mut Cx) {
        let snapshot = self.session.snapshot();
        let (enabled, result) = self
            .cancellation
            .as_mut()
            .map_or((false, None), |cancellation| {
                let result = cancellation.poll();
                (cancellation.can_cancel(&snapshot), result)
            });
        let cancel = self.root.widget(cx, ids!(cancel_goal));
        cancel.as_button().set_enabled(cx, enabled);
        if cancel.disabled(cx) == enabled {
            cancel.set_disabled(cx, !enabled);
        }
        if let Some(result) = result {
            let message = result.err().unwrap_or_else(|| "Cancel accepted".into());
            self.show_cancel_status(cx, &message);
        }
        let selected = snapshot.navigation_source();
        let version = selected.map(|(robot, nav)| (snapshot.generation, nav.updated, robot));
        let previous = self
            .nav_version
            .as_ref()
            .map(|(generation, update, robot)| (*generation, *update, robot.as_deref()));
        if version == previous {
            return;
        }
        let nav = selected.map(|(_, nav)| nav);
        let (trail, plan) = nav.map_or((&[][..], &[][..]), |nav| (&nav.trail[..], &nav.plan[..]));
        refresh_path(&mut self.nav_trajectory, trail);
        refresh_path(&mut self.nav_plan, plan);
        let scene = nav.map_or_else(CloudScene::default, |nav| CloudScene {
            map: nav.map_cloud.clone(),
            floor: nav.grid.clone(),
            scan: if nav.cloud.is_empty() {
                nav.scan_xyz.clone()
            } else {
                nav.cloud.clone()
            },
            trajectory: self.nav_trajectory.clone(),
            plan: self.nav_plan.clone(),
            pose: nav.pose.as_ref().map(|p| [p.x as f32, p.y as f32, 0.1]),
            goal: nav.goal.map(|(p, _)| [p[0], p[1], 0.08]),
        });
        self.nav_cloud.show(cx, scene);
        self.nav_version = version
            .map(|(generation, update, robot)| (generation, update, robot.map(str::to_owned)));
    }

    fn reflect_connection(&mut self, cx: &mut Cx) {
        let options = self.session.options();
        if self.reflected_connection.as_ref() == Some(&options) {
            return;
        }
        self.root
            .text_input(cx, ids!(nav_mode))
            .set_text(cx, &options.mode);
        self.root
            .text_input(cx, ids!(nav_prefix))
            .set_text(cx, &options.prefix);
        self.root
            .text_input(cx, ids!(nav_endpoint))
            .set_text(cx, &options.connect_endpoints.join(", "));
        self.reflected_connection = Some(options);
    }

    fn nav_connection_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if !self.mapping.is_replay()
            && self
                .root
                .button(cx, ids!(connection_settings))
                .clicked(actions)
        {
            let form = self.root.widget(cx, ids!(connection));
            let show = !form.visible();
            form.set_visible(cx, show);
            if !show {
                self.show_connection_error(cx, "");
            }
            self.root.redraw(cx);
            return true;
        }
        if !self.root.widget(cx, ids!(connection)).visible() {
            return false;
        }
        if self.root.button(cx, ids!(nav_connect)).clicked(actions) {
            let mut options = self.session.options();
            options.mode = self
                .root
                .text_input(cx, ids!(nav_mode))
                .text()
                .trim()
                .to_owned();
            options.prefix = self
                .root
                .text_input(cx, ids!(nav_prefix))
                .text()
                .trim()
                .to_owned();
            options.connect_endpoints = self
                .root
                .text_input(cx, ids!(nav_endpoint))
                .text()
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect();
            let result = self.session.connect(options);
            let message = result.err().unwrap_or_default();
            if !message.is_empty() {
                self.reflected_connection = None;
                self.reflect_connection(cx);
            }
            self.show_connection_error(cx, &message);
            return true;
        }
        if self.root.button(cx, ids!(nav_disconnect)).clicked(actions) {
            self.session.disconnect();
            self.show_connection_error(cx, "");
            return true;
        }
        false
    }

    fn nav_cancel_action(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if !self.root.button(cx, ids!(cancel_goal)).clicked(actions) {
            return false;
        }
        if let Some(cancellation) = &mut self.cancellation {
            let result = cancellation.request(&self.session.snapshot());
            let text = result.err().unwrap_or_else(|| "Cancel pending".into());
            self.show_cancel_status(cx, &text);
        }
        true
    }

    fn show_cancel_status(&self, cx: &mut Cx, message: &str) {
        update_label(cx, &self.root, ids!(cancel_status), message);
        self.root
            .widget(cx, ids!(cancel_status))
            .set_visible(cx, !message.is_empty());
    }

    fn show_connection_error(&self, cx: &mut Cx, message: &str) {
        update_label(cx, &self.root, ids!(connection_error), message);
        self.root
            .widget(cx, ids!(connection_error))
            .set_visible(cx, !message.is_empty());
    }
}

fn refresh_path(buffer: &mut Arc<[[f32; 3]]>, path: &[[f32; 2]]) {
    if buffer.len() != path.len() || buffer.iter().zip(path).any(|(a, b)| [a[0], a[1]] != *b) {
        *buffer = path.iter().map(|p| [p[0], p[1], 0.06]).collect();
    }
}

impl PluginPanel for Console {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }

    fn reapply_source(&self, vm: &mut ScriptVm) -> Option<ScriptValue> {
        Some(Self::layout(vm))
    }

    fn reapply(&mut self, vm: &mut ScriptVm) {
        reapply_panel_view(self, vm);
        self.navigation.reapply(vm);
        let viewport = Self::navigation_viewport_source(vm);
        self.nav_cloud.reapply(vm, viewport);
    }

    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        if self.nav.poll() {
            self.update_service_views(cx);
        }
        let light = frame::light_mode();
        self.theme(cx, light);
        let api = self.nav.api.as_ref();
        self.service_tasks.sync(cx, api);
        match self.page {
            Page::Mapping => self.mapping.sync_nav(cx, api),
            Page::Playback => self.playback.sync_nav(cx, api),
            Page::Maps => {
                self.maps.sync_nav(cx, api);
                if api.is_none() {
                    self.maps.sync(cx, &self.session.snapshot());
                    let navigation = self.root.button(cx, ids!(maps_page.open_navigation));
                    let text = if self.mapping.is_replay() {
                        "Review live navigation"
                    } else {
                        "Open Navigation"
                    };
                    if navigation.text() != text {
                        navigation.set_text(cx, text);
                    }
                }
            }
            Page::Navigation if api.is_some() => self.service_navigation.sync(cx, api.unwrap()),
            Page::Navigation if self.mapping.is_replay() => {
                if self.root.widget(cx, ids!(connection)).visible() {
                    self.reflect_connection(cx);
                }
            }
            Page::Navigation => {
                self.reflect_connection(cx);
                self.navigation.sync(cx, context);
                self.nav_cloud.theme(cx, light);
                self.sync_nav_cloud(cx);
            }
            Page::Evaluation => {
                self.evaluation.sync_nav(cx, api);
                if api.is_none() {
                    self.evaluation.sync(cx, &self.session.snapshot());
                }
            }
            Page::Monitor if api.is_some() => self.service_monitor.sync(cx, api.unwrap()),
            Page::Monitor => self.monitor.sync(cx, &self.session.snapshot()),
            Page::Plugins if api.is_some() => self.service_plugins.sync(cx, api.unwrap()),
            Page::Plugins => self.plugins.sync(cx),
            Page::Settings => self.settings.sync(cx, self.session, &self.nav),
        }
    }

    fn handle_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
    ) -> bool {
        if self.page != Page::Settings {
            for (page, tab, _) in PAGES {
                if self.root.button(cx, tab).clicked(actions) {
                    self.show_page(cx, page);
                    return true;
                }
            }
        }
        let api = self.nav.api.as_ref().map(nav_service::Api::for_actions);
        let api = api.as_ref();
        if api.is_some_and(|api| self.service_tasks.actions(cx, actions, api)) {
            return true;
        }
        match self.page {
            Page::Mapping => self.mapping.nav_actions(cx, actions, api),
            Page::Playback => self.playback.nav_actions(cx, actions, api),
            Page::Maps => {
                if self.maps.open_navigation(cx, actions, api) {
                    if let Some(api) = api {
                        if let Some(map) = self.maps.selected_saved_map(api) {
                            self.service_navigation.select_map(map);
                        }
                    }
                    self.show_page(cx, Page::Navigation);
                    true
                } else if api.is_some() {
                    self.maps.nav_actions(cx, actions, api)
                } else {
                    self.maps.handle_actions(cx, actions)
                }
            }
            Page::Navigation if api.is_some() => {
                self.service_navigation
                    .handle_actions(cx, actions, api.unwrap())
            }
            Page::Navigation if self.mapping.is_replay() => {
                if self
                    .root
                    .button(cx, ids!(use_live_navigation))
                    .clicked(actions)
                {
                    self.mapping.leave_replay(cx);
                    self.show_navigation_source(cx);
                    self.reflect_connection(cx);
                    true
                } else {
                    self.nav_connection_actions(cx, actions)
                }
            }
            Page::Navigation => {
                let connected = self.nav_connection_actions(cx, actions);
                let cancelled = self.nav_cancel_action(cx, actions);
                let viewport = self.nav_cloud.handle_actions(cx, actions);
                let navigation = self.navigation.handle_actions(cx, actions, backend);
                connected || cancelled || viewport || navigation
            }
            Page::Evaluation if api.is_some() => self.evaluation.nav_actions(cx, actions, api),
            Page::Evaluation => self.evaluation.handle_actions(cx, actions),
            Page::Monitor if api.is_some() => {
                self.service_monitor.actions(cx, actions, api.unwrap())
            }
            Page::Monitor => self.monitor.handle_actions(cx, actions),
            Page::Plugins if api.is_some() => {
                self.service_plugins.actions(cx, actions, api.unwrap())
            }
            Page::Plugins => {
                let Some(action) = self.plugins.action(cx, actions) else {
                    return false;
                };
                match action {
                    plugins_page::Action::Settings => self.show_page(cx, Page::Settings),
                    plugins_page::Action::Monitor => self.show_page(cx, Page::Monitor),
                    plugins_page::Action::Handled => {}
                }
                true
            }
            Page::Settings => {
                let Some(action) = self.settings.action(cx, actions) else {
                    return self.settings.service_actions(cx, actions, &self.nav);
                };
                match action {
                    settings::Action::Back => self.show_page(cx, self.settings_return),
                    settings::Action::OpenConnection => {
                        if self.nav.api.is_some() || self.nav.connecting() {
                            self.nav.detach();
                            self.update_service_views(cx);
                        }
                        self.show_page(cx, Page::Navigation);
                        self.root.widget(cx, ids!(connection)).set_visible(cx, true);
                        self.reflect_connection(cx);
                    }
                    settings::Action::AttachNav(address) => self.nav.attach(&address),
                    settings::Action::DetachNav => {
                        self.nav.detach();
                        self.update_service_views(cx);
                    }
                    settings::Action::ShowNumbers(show) => self.show_workflow_numbers(cx, show),
                    settings::Action::Select(section) => self.settings.select(cx, section),
                }
                true
            }
        }
    }

    fn on_disable(&mut self, cx: &mut Cx) {
        self.suspend(cx);
    }
}
