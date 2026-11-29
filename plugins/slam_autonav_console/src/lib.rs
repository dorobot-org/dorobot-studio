use dorobot_plugin_dviz::{DvizNavPanel, DvizSession};
use dorobot_studio_core::api::Backend;
use dorobot_studio_plugin::*;

pub struct SlamAutonavConsolePlugin;

impl StudioPlugin for SlamAutonavConsolePlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.slam_autonav_console",
            title: "SLAM & AutoNav Console",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "slam_autonav_console",
                title: "SLAM & AutoNav Console",
                legacy_screen: None,
            }],
        }
    }

    fn register(&self, _: &mut ScriptVm) {}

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
    navigation: DvizNavPanel,
    page: Page,
}

impl Console {
    fn new(vm: &mut ScriptVm) -> Self {
        let layout = script_eval!(vm, {
            use mod.prelude.widgets.*
            use mod.widgets.*
            View{width: Fill height: Fill flow: Right spacing: 12.0 padding: 12.0
                mod.widgets.ux.Card{width: 140.0 height: Fill flow: Down spacing: 6.0 padding: 8.0
                    mapping_tab := mod.widgets.ux.SegmentButton{width: Fill text: "Mapping"}
                    navigation_tab := mod.widgets.ux.SegmentButton{width: Fill text: "Navigation"}
                }
                View{width: Fill height: Fill flow: Overlay
                    mapping_page := View{width: Fill height: Fill flow: Down
                        status := mod.widgets.DvizLabel{text: "Waiting for mapping data"}
                    }
                    navigation_page := View{width: Fill height: Fill visible: false}
                }
            }
        });
        let root = WidgetRef::script_from_value(vm, layout);
        let navigation = DvizNavPanel::create(vm, DvizSession::global());
        root.widget(vm.cx(), ids!(navigation_page))
            .borrow_mut::<View>()
            .expect("SLAM console Navigation mount is a View")
            .children
            .push((live_id!(dviz), navigation.root()));

        Self {
            root,
            navigation,
            page: Page::Mapping,
        }
    }

    fn show_page(&mut self, cx: &mut Cx, page: Page) {
        self.page = page;
        self.root
            .widget(cx, ids!(mapping_page))
            .set_visible(cx, page == Page::Mapping);
        self.root
            .widget(cx, ids!(navigation_page))
            .set_visible(cx, page == Page::Navigation);
        self.root.redraw(cx);
    }
}

impl PluginPanel for Console {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }

    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        if self.page == Page::Navigation {
            self.navigation.sync(cx, context);
        }
    }

    fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions, backend: &mut dyn Backend) -> bool {
        if self.root.button(cx, ids!(mapping_tab)).clicked(actions) {
            self.show_page(cx, Page::Mapping);
            return true;
        }
        if self.root.button(cx, ids!(navigation_tab)).clicked(actions) {
            self.show_page(cx, Page::Navigation);
            return true;
        }
        self.page == Page::Navigation && self.navigation.handle_actions(cx, actions, backend)
    }
}
