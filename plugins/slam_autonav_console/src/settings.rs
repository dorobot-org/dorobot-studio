use dorobot_plugin_dviz::{SessionOptions, SessionSnapshot};
use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;

use crate::{
    autonav::{Connection, DEFAULT_ORIGIN},
    mapping_panel::update_label,
    service_settings::ServiceSettings,
};

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Heading = mod.widgets.DvizLabel{
        padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{font_size: 13.0}}
    }
    let Detail = mod.widgets.DvizLabel{width: Fill max_lines: 5}
    let Section = mod.widgets.ux.Card{
        width: Fill height: Fit flow: Down padding: 16.0 spacing: 12.0 visible: false
        draw_bg +: {border_radius: 13.0}
    }
    mod.widgets.SlamSettingsPage = View{width: Fill height: Fill flow: Down spacing: 10.0
        settings_heading := Heading{text: "Settings"}
        ScrollYView{width: Fill height: Fill flow: Down spacing: 10.0
            settings_general_section := Section{visible: true
                general_title := Heading{text: "General"}
                appearance := Detail{text: "Appearance"}
                general_language := Detail{text: "Change the interface language in the Studio sidebar."}
                show_numbers := mod.widgets.DvizCheckBox{text: "Show workflow numbers" active: true}
            }
            settings_storage_section := Section{
                storage_title := Heading{text: "Data & storage"}
                storage_maps := Detail{text: "Map library · No catalogue service connected"}
                storage_bags := Detail{text: "Recording source · Bundled LiDAR preview"}
                storage_runs := Detail{text: "Evaluation archive · No recording service connected"}
            }
            settings_experiment_section := Section{
                experiment_title := Heading{text: "Experiment defaults"}
                experiment_playback := Detail{text: "Playback speed · 1×"}
                experiment_batch := Detail{text: "Batch mapping, batch navigation and trajectory scoring require an experiment service."}
            }
            settings_safety_section := Section{
                safety_title := Heading{text: "Teleop & safety"}
                safety_actions := Detail{text: "E-STOP and Disarm are in the Navigation footer. The navigation bridge applies the robot's command limits."}
                safety_source := Detail{text: "Robot speed limits and watchdog settings are configured on the robot."}
            }
            settings_network_section := Section{
                network_title := Heading{text: "Network & connection"}
                autonav_connection := Detail{text: "AutoNav service detached"}
                View{width: Fill height: Fit flow: Right spacing: 6.0
                    autonav_address := TextInput{width: Fill height: 32.0 empty_text: "http://127.0.0.1:8000"}
                    autonav_attach := mod.widgets.ux.PrimaryButton{text: "Connect AutoNav"}
                    autonav_detach := mod.widgets.ux.ToolButton{text: "Disconnect AutoNav"}
                }
                network_status := Detail{text: "Disconnected"}
                network_mode := Detail{text: "Zenoh mode · peer"}
                network_endpoint := Detail{text: "Endpoint · Multicast discovery"}
                network_prefix := Detail{text: "Topic prefix · dviz"}
                settings_open_connection := mod.widgets.ux.ToolButton{text: "Open connection settings"}
            }
            settings_about_section := Section{
                about_title := Heading{text: "About"}
                about_version := Detail{text: "DoRobot Studio"}
                about_engine := Detail{text: "Native Makepad workspace · Zenoh navigation transport"}
            }
            service_settings := mod.widgets.SlamServiceSettings{}
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Section {
    #[default]
    General,
    Storage,
    Experiment,
    Safety,
    Network,
    About,
}

const SECTIONS: [(Section, &[LiveId], &[LiveId]); 6] = [
    (
        Section::General,
        ids!(settings_general_tab),
        ids!(settings_general_section),
    ),
    (
        Section::Storage,
        ids!(settings_storage_tab),
        ids!(settings_storage_section),
    ),
    (
        Section::Experiment,
        ids!(settings_experiment_tab),
        ids!(settings_experiment_section),
    ),
    (
        Section::Safety,
        ids!(settings_safety_tab),
        ids!(settings_safety_section),
    ),
    (
        Section::Network,
        ids!(settings_network_tab),
        ids!(settings_network_section),
    ),
    (
        Section::About,
        ids!(settings_about_tab),
        ids!(settings_about_section),
    ),
];

const THEMED: &[(&[LiveId], Themed)] = &[
    (ids!(settings_heading), Themed::Text),
    (ids!(settings_general_section), Themed::Bg),
    (ids!(general_title), Themed::Text),
    (ids!(appearance), Themed::Text),
    (ids!(general_language), Themed::Text),
    (ids!(show_numbers), Themed::Text),
    (ids!(settings_storage_section), Themed::Bg),
    (ids!(storage_title), Themed::Text),
    (ids!(storage_maps), Themed::Text),
    (ids!(storage_bags), Themed::Text),
    (ids!(storage_runs), Themed::Text),
    (ids!(settings_experiment_section), Themed::Bg),
    (ids!(experiment_title), Themed::Text),
    (ids!(experiment_playback), Themed::Text),
    (ids!(experiment_batch), Themed::Text),
    (ids!(settings_safety_section), Themed::Bg),
    (ids!(safety_title), Themed::Text),
    (ids!(safety_actions), Themed::Text),
    (ids!(safety_source), Themed::Text),
    (ids!(settings_network_section), Themed::Bg),
    (ids!(network_title), Themed::Text),
    (ids!(autonav_connection), Themed::Text),
    (ids!(autonav_attach), Themed::Both),
    (ids!(autonav_detach), Themed::Both),
    (ids!(network_status), Themed::Text),
    (ids!(network_mode), Themed::Text),
    (ids!(network_endpoint), Themed::Text),
    (ids!(network_prefix), Themed::Text),
    (ids!(settings_open_connection), Themed::Both),
    (ids!(settings_about_section), Themed::Bg),
    (ids!(about_title), Themed::Text),
    (ids!(about_version), Themed::Text),
    (ids!(about_engine), Themed::Text),
];

pub(crate) enum Action {
    Back,
    OpenConnection,
    AttachAutoNav(String),
    DetachAutoNav,
    ShowNumbers(bool),
    Select(Section),
}

pub(crate) struct SettingsPage {
    root: WidgetRef,
    menu: WidgetRef,
    selected: Section,
    service: ServiceSettings,
    themed: Option<(f64, u64)>,
}

impl SettingsPage {
    pub(crate) fn new(cx: &mut Cx, root: WidgetRef, menu: WidgetRef) -> Self {
        let address =
            std::env::var("DOROBOT_AUTONAV_URL").unwrap_or_else(|_| DEFAULT_ORIGIN.into());
        root.text_input(cx, ids!(autonav_address))
            .set_text(cx, &address);
        Self {
            service: ServiceSettings::new(root.widget(cx, ids!(service_settings))),
            root,
            menu,
            selected: Section::General,
            themed: None,
        }
    }

    pub(crate) fn select(&mut self, cx: &mut Cx, section: Section) {
        self.selected = section;
        for (option, _, path) in SECTIONS {
            self.root
                .widget(cx, path)
                .set_visible(cx, option == section);
        }
        self.style_menu(cx, frame::light_mode());
        self.root.redraw(cx);
    }

    fn style_menu(&self, cx: &mut Cx, light: f64) {
        for (option, tab, _) in SECTIONS {
            frame::sync_nav_button(
                cx,
                &self.menu.widget(cx, tab),
                self.selected == option,
                light,
            );
        }
        frame::sync_nav_button(cx, &self.menu.widget(cx, ids!(settings_back)), false, light);
    }

    pub(crate) fn sync(
        &mut self,
        cx: &mut Cx,
        session: &dorobot_plugin_dviz::DvizSession,
        autonav: &Connection,
    ) {
        let style = (frame::light_mode(), cx.reload_generation);
        if self.themed != Some(style) {
            self.themed = Some(style);
            frame::apply_light(cx, &self.root, THEMED, style.0);
            self.style_menu(cx, style.0);
            update_label(
                cx,
                &self.root,
                ids!(appearance),
                if style.0 > 0.5 {
                    "Appearance · Studio light theme"
                } else {
                    "Appearance · Studio dark theme"
                },
            );
            update_label(
                cx,
                &self.root,
                ids!(about_version),
                concat!("DoRobot Studio ", env!("CARGO_PKG_VERSION")),
            );
        }
        if self.selected == Section::Network {
            self.sync_network(cx, &session.options(), &session.snapshot());
            update_label(cx, &self.root, ids!(autonav_connection), &autonav.status());
            for (path, enabled) in [
                (ids!(autonav_attach), !autonav.connecting()),
                (
                    ids!(autonav_detach),
                    autonav.api.is_some() || autonav.connecting(),
                ),
            ] {
                let button = self.root.widget(cx, path);
                button.as_button().set_enabled(cx, enabled);
                if button.disabled(cx) == enabled {
                    button.set_disabled(cx, !enabled);
                }
            }
            let dviz = self.root.button(cx, ids!(settings_open_connection));
            let text = if autonav.api.is_some() {
                "Use DViz connection"
            } else {
                "Open connection settings"
            };
            if dviz.text() != text {
                dviz.set_text(cx, text);
            }
        }
        for (section, _, path) in SECTIONS {
            let show_native =
                autonav.api.is_none() || matches!(section, Section::General | Section::Network);
            self.root
                .widget(cx, path)
                .set_visible(cx, self.selected == section && show_native);
        }
        self.service.sync(cx, self.selected, autonav.api.as_ref());
    }

    fn sync_network(&self, cx: &mut Cx, options: &SessionOptions, snapshot: &SessionSnapshot) {
        let state = if snapshot.connected {
            "DViz connected"
        } else {
            "DViz disconnected"
        };
        let endpoints = if options.connect_endpoints.is_empty() {
            "Multicast discovery".to_owned()
        } else {
            options.connect_endpoints.join(", ")
        };
        for (path, text) in [
            (ids!(network_status), state.to_owned()),
            (ids!(network_mode), format!("Zenoh mode · {}", options.mode)),
            (ids!(network_endpoint), format!("Endpoint · {endpoints}")),
            (
                ids!(network_prefix),
                format!("Topic prefix · {}", options.prefix),
            ),
        ] {
            update_label(cx, &self.root, path, &text);
        }
    }

    pub(crate) fn action(&self, cx: &Cx, actions: &Actions) -> Option<Action> {
        if self.menu.button(cx, ids!(settings_back)).clicked(actions) {
            return Some(Action::Back);
        }
        if self.selected == Section::Network
            && self
                .root
                .button(cx, ids!(settings_open_connection))
                .clicked(actions)
        {
            return Some(Action::OpenConnection);
        }
        if self.selected == Section::Network {
            if self.root.button(cx, ids!(autonav_attach)).clicked(actions) {
                return Some(Action::AttachAutoNav(
                    self.root.text_input(cx, ids!(autonav_address)).text(),
                ));
            }
            if self.root.button(cx, ids!(autonav_detach)).clicked(actions) {
                return Some(Action::DetachAutoNav);
            }
        }
        if self.selected == Section::General {
            if let Some(show) = self.root.check_box(cx, ids!(show_numbers)).changed(actions) {
                return Some(Action::ShowNumbers(show));
            }
        }
        SECTIONS.iter().find_map(|(section, path, _)| {
            self.menu
                .button(cx, path)
                .clicked(actions)
                .then_some(Action::Select(*section))
        })
    }

    pub(crate) fn service_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        autonav: &Connection,
    ) -> bool {
        autonav
            .api
            .as_ref()
            .is_some_and(|api| self.service.actions(cx, actions, api))
    }
}
