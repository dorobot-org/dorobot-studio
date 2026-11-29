use dorobot_plugin_dviz::{DvizNavPanel, DvizSession, SessionOptions};
use dorobot_studio_core::{
    api::Backend,
    ui::frame::{self, Themed},
};
use dorobot_studio_plugin::*;
use std::sync::Arc;

mod cancel;
mod cloud_panel;
mod mapping_client;
mod mapping_panel;
mod replay;
mod viewport;

use cancel::NavCancellation;
use cloud_panel::CloudPanel;
use mapping_panel::{update_label, MappingPanel};
use viewport::CloudScene;

pub struct SlamAutonavConsolePlugin;

impl StudioPlugin for SlamAutonavConsolePlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.slam_autonav_console",
            title: "SLAM & AutoNav",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "slam_autonav_console",
                title: "SLAM & AutoNav Console",
                legacy_screen: None,
            }],
        }
    }

    fn register(&self, vm: &mut ScriptVm) {
        viewport::script_mod(vm);
        cloud_panel::script_mod(vm);
        mapping_panel::script_mod(vm);
    }

    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        match panel {
            "slam_autonav_console" => Ok(Box::new(Console::new(vm))),
            _ => Err(format!("Unknown SLAM & AutoNav panel {panel}")),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Mapping,
    Navigation,
}

struct Console {
    root: WidgetRef,
    mapping: MappingPanel,
    navigation: DvizNavPanel,
    nav_cloud: CloudPanel,
    session: &'static DvizSession,
    cancellation: Option<NavCancellation>,
    page: Page,
    nav_version: Option<(u64, u64, Option<String>)>,
    nav_trajectory: Arc<[[f32; 3]]>,
    nav_plan: Arc<[[f32; 3]]>,
    reflected_connection: Option<SessionOptions>,
    themed: Option<(f64, Page)>,
}

impl Console {
    fn new(vm: &mut ScriptVm) -> Self {
        let layout = script_eval!(vm, {
            use mod.prelude.widgets.*
            use mod.widgets.*
            View{width: Fill height: Fill flow: Right spacing: 12.0 padding: 12.0
                sidebar := mod.widgets.ux.Card{width: 140.0 height: Fill flow: Down spacing: 7.0 padding: 9.0
                    mapping_tab := mod.widgets.ux.SegmentButton{width: Fill text: "Mapping"}
                    navigation_tab := mod.widgets.ux.SegmentButton{width: Fill text: "Navigation"}
                }
                View{width: Fill height: Fill flow: Overlay
                    mapping_page := mod.widgets.SlamMappingPage{}
                    navigation_page := View{width: Fill height: Fill visible: false flow: Down spacing: 4.0
                        replay_notice := mod.widgets.ux.Card{
                            width: Fill height: Fit flow: Down padding: 14.0 spacing: 9.0 visible: false
                            replay_message := mod.widgets.DvizLabel{text: "Mapping replay is active."}
                            use_live_navigation := mod.widgets.ux.PrimaryButton{text: "Switch to live navigation"}
                        }
                        live_navigation := View{width: Fill height: Fill flow: Down spacing: 4.0
                            connection := mod.widgets.ux.Card{width: Fill height: Fit flow: Right spacing: 6.0 padding: 8.0 visible: false
                                nav_mode := TextInput{width: 75.0 height: 30.0 empty_text: "Mode"}
                                nav_endpoint := TextInput{width: Fill height: 30.0 empty_text: "Robot endpoint or multicast discovery"}
                                nav_prefix := TextInput{width: 90.0 height: 30.0 empty_text: "Topic prefix"}
                                nav_connect := mod.widgets.ux.PrimaryButton{text: "Connect"}
                                nav_disconnect := mod.widgets.ux.ToolButton{text: "Disconnect"}
                            }
                            connection_error := mod.widgets.DvizLabel{text: "" visible: false}
                            nav_panel := View{width: Fill height: Fill}
                        }
                    }
                }
            }
        });
        let root = WidgetRef::script_from_value(vm, layout);
        let viewport = script_eval!(vm, {
            use mod.prelude.widgets.*
            use mod.widgets.*
            mod.widgets.SlamNavigationCloudPanel{}
        });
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
        let mapping = MappingPanel::new(cx, root.widget(cx, ids!(mapping_page)));

        Self {
            root,
            mapping,
            navigation,
            nav_cloud: CloudPanel::new(viewport),
            session,
            cancellation: NavCancellation::configured(),
            page: Page::Mapping,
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
        self.page = page;
        self.root
            .widget(cx, ids!(mapping_page))
            .set_visible(cx, page == Page::Mapping);
        self.root
            .widget(cx, ids!(navigation_page))
            .set_visible(cx, page == Page::Navigation);
        if page == Page::Navigation {
            self.show_navigation_source(cx);
        }
        self.root.redraw(cx);
    }

    fn show_navigation_source(&self, cx: &mut Cx) {
        let replay = self.mapping.is_replay();
        self.root
            .widget(cx, ids!(replay_notice))
            .set_visible(cx, replay);
        self.root
            .widget(cx, ids!(live_navigation))
            .set_visible(cx, !replay);
    }

    fn suspend(&self, cx: &mut Cx) {
        match self.page {
            Page::Mapping => self.mapping.suspend(cx),
            Page::Navigation => self.nav_cloud.suspend(cx),
        }
    }

    fn theme(&mut self, cx: &mut Cx, light: f64) {
        if self.themed == Some((light, self.page)) {
            return;
        }
        self.themed = Some((light, self.page));
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(sidebar), Themed::Bg),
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
        for (path, page) in [
            (ids!(mapping_tab), Page::Mapping),
            (ids!(navigation_tab), Page::Navigation),
        ] {
            let button = self.root.widget(cx, path);
            frame::sync_nav_button(cx, &button, self.page == page, light);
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
        if self.root.button(cx, ids!(connection_settings)).clicked(actions) {
            let form = self.root.widget(cx, ids!(connection));
            let show = !form.visible();
            form.set_visible(cx, show);
            if !show {
                self.show_connection_error(cx, "");
            }
            self.root.redraw(cx);
            return true;
        }
        if self.root.button(cx, ids!(cancel_goal)).clicked(actions) {
            if let Some(cancellation) = &mut self.cancellation {
                let result = cancellation.request(&self.session.snapshot());
                let text = result.err().unwrap_or_else(|| "Cancel pending".into());
                self.show_cancel_status(cx, &text);
            }
            return true;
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

    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        let light = frame::light_mode();
        self.theme(cx, light);
        match self.page {
            Page::Mapping => self.mapping.sync(cx),
            Page::Navigation if self.mapping.is_replay() => {}
            Page::Navigation => {
                self.reflect_connection(cx);
                self.navigation.sync(cx, context);
                self.nav_cloud.theme(cx, light);
                self.sync_nav_cloud(cx);
            }
        }
    }

    fn handle_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
    ) -> bool {
        if self.root.button(cx, ids!(mapping_tab)).clicked(actions) {
            self.show_page(cx, Page::Mapping);
            return true;
        }
        if self.root.button(cx, ids!(navigation_tab)).clicked(actions) {
            self.show_page(cx, Page::Navigation);
            return true;
        }
        match self.page {
            Page::Mapping => self.mapping.handle_actions(cx, actions),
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
                    false
                }
            }
            Page::Navigation => {
                let connected = self.nav_connection_actions(cx, actions);
                let viewport = self.nav_cloud.handle_actions(cx, actions);
                let navigation = self.navigation.handle_actions(cx, actions, backend);
                connected || viewport || navigation
            }
        }
    }

    fn on_disable(&mut self, cx: &mut Cx) {
        self.suspend(cx);
    }
}
