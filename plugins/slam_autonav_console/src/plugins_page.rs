use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Title = mod.widgets.DvizLabel{padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
    let Card = mod.widgets.ux.Card{width: Fill height: Fit flow: Down spacing: 8.0 padding: 14.0
        draw_bg +: {border_radius: 13.0}}
    let Text = mod.widgets.DvizLabel{width: Fill max_lines: 3}
    mod.widgets.SlamPluginsPage = View{width: Fill height: Fill flow: Down spacing: 10.0
        heading := Title{text: "Plugins"}
        View{width: Fill height: Fit flow: Right spacing: 6.0
            installed_tab := mod.widgets.ux.SegmentButton{text: "Installed"}
            market_tab := mod.widgets.ux.SegmentButton{text: "Plugin market"}
        }
        View{width: Fill height: Fill flow: Overlay
            installed := ScrollYView{width: Fill height: Fill flow: Down spacing: 10.0
                console_card := Card{
                    console_title := Title{text: "SLAM & AutoNav"}
                    console_detail := Text{text: "Native Studio plugin · Live mapping, playback, map inspection and navigation"}
                    console_settings := mod.widgets.ux.ToolButton{text: "Settings"}
                }
                dviz_card := Card{
                    dviz_title := Title{text: "DViz"}
                    dviz_detail := Text{text: "Native Studio plugin · Shared navigation transport, node graph and messages"}
                    dviz_monitor := mod.widgets.ux.ToolButton{text: "Open Monitor"}
                }
            }
            market := ScrollYView{width: Fill height: Fill flow: Down spacing: 10.0 visible: false
                market_card := Card{
                    market_title := Title{text: "SLAM Console plugin catalog"}
                    market_detail := Text{text: "The browser console catalog lists Python and web extensions. A native Studio integration is required to run them here."}
                    catalog := mod.widgets.ux.ToolButton{text: "Browse catalog"}
                }
                processing_card := Card{
                    processing_title := Title{text: "Map processing"}
                    processing_detail := Text{text: "Map merging · Dynamic object removal · Ground segmentation · 3D map evaluation"}
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Installed,
    Market,
}

pub(crate) enum Action {
    Settings,
    Monitor,
    Handled,
}

pub(crate) struct PluginsPage {
    root: WidgetRef,
    tab: Tab,
    themed: Option<(f64, u64)>,
}

impl PluginsPage {
    pub(crate) fn new(root: WidgetRef) -> Self {
        Self {
            root,
            tab: Tab::Installed,
            themed: None,
        }
    }

    pub(crate) fn sync(&mut self, cx: &mut Cx) {
        let style = (frame::light_mode(), cx.reload_generation);
        if self.themed == Some(style) {
            return;
        }
        self.themed = Some(style);
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(heading), Themed::Text),
                (ids!(console_card), Themed::Bg),
                (ids!(console_title), Themed::Text),
                (ids!(console_detail), Themed::Text),
                (ids!(console_settings), Themed::Both),
                (ids!(dviz_card), Themed::Bg),
                (ids!(dviz_title), Themed::Text),
                (ids!(dviz_detail), Themed::Text),
                (ids!(dviz_monitor), Themed::Both),
                (ids!(market_card), Themed::Bg),
                (ids!(market_title), Themed::Text),
                (ids!(market_detail), Themed::Text),
                (ids!(catalog), Themed::Both),
                (ids!(processing_card), Themed::Bg),
                (ids!(processing_title), Themed::Text),
                (ids!(processing_detail), Themed::Text),
            ],
            style.0,
        );
        self.style_tabs(cx, style.0);
    }

    fn style_tabs(&self, cx: &mut Cx, light: f64) {
        for (path, tab) in [
            (ids!(installed_tab), Tab::Installed),
            (ids!(market_tab), Tab::Market),
        ] {
            frame::sync_nav_button(cx, &self.root.widget(cx, path), self.tab == tab, light);
        }
    }

    fn select(&mut self, cx: &mut Cx, tab: Tab) {
        self.tab = tab;
        self.root
            .widget(cx, ids!(installed))
            .set_visible(cx, tab == Tab::Installed);
        self.root
            .widget(cx, ids!(market))
            .set_visible(cx, tab == Tab::Market);
        self.style_tabs(cx, frame::light_mode());
        self.root.redraw(cx);
    }

    pub(crate) fn action(&mut self, cx: &mut Cx, actions: &Actions) -> Option<Action> {
        for (path, tab) in [
            (ids!(installed_tab), Tab::Installed),
            (ids!(market_tab), Tab::Market),
        ] {
            if self.root.button(cx, path).clicked(actions) {
                self.select(cx, tab);
                return Some(Action::Handled);
            }
        }
        match self.tab {
            Tab::Installed => {
                if self
                    .root
                    .button(cx, ids!(console_settings))
                    .clicked(actions)
                {
                    return Some(Action::Settings);
                }
                if self.root.button(cx, ids!(dviz_monitor)).clicked(actions) {
                    return Some(Action::Monitor);
                }
            }
            Tab::Market => {
                if self.root.button(cx, ids!(catalog)).clicked(actions) {
                    cx.open_url(
                        "https://github.com/Leonhart999/slam-console-plugins",
                        OpenUrlInPlace::No,
                    );
                    return Some(Action::Handled);
                }
            }
        }
        None
    }
}
