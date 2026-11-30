use crate::{
    autonav::{Api, Task},
    mapping_panel::update_label,
    settings::Section,
};
use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;
use serde_json::{json, Value};

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Text = mod.widgets.DvizLabel{width: Fill max_lines: 80}
    let Tool = mod.widgets.ux.ToolButton{}
    mod.widgets.SlamServiceSettings = mod.widgets.ux.Card{
        width: Fill height: Fit flow: Down spacing: 8.0 padding: 14.0 visible: false
        draw_bg +: {border_radius: 11.0}
        settings_service_title := mod.widgets.DvizLabel{text: "AutoNav service"
            draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
        service_config_summary := Text{}
        service_config_editor := View{width: Fill height: Fit flow: Down spacing: 8.0 visible: false
            service_config_pick := DropDown{width: Fill labels: ["Waiting for settings"]}
            service_config_default := Text{}
            service_config_value := TextInput{width: Fill height: 64.0 is_multiline: true}
            View{width: Fill height: Fit flow: Right spacing: 7.0
                service_config_save := Tool{text: "Save setting"}
                service_config_reset := Tool{text: "Reset selected setting"}
            }
        }
        View{width: Fill height: Fit flow: Right spacing: 7.0
            service_config_refresh := Tool{text: "Refresh"}
            service_config_export := Tool{text: "Show settings backup" visible: false}
            service_config_test := Tool{text: "Test network" visible: false}
            service_config_update := Tool{text: "Check for updates" visible: false}
        }
        service_config_result := Text{}
        service_backup_editor := View{width: Fill height: Fit flow: Down spacing: 6.0 visible: false
            backup_hint := Text{text: "Copy this YAML to keep a backup, or paste a backup to replace the AutoNav overrides."}
            service_config_backup := TextInput{width: Fill height: 150.0 is_multiline: true empty_text: "Paste an AutoNav YAML backup"}
            backup_restore := Tool{text: "Restore settings from YAML"}
        }
    }
}

const THEMED: &[(&[LiveId], Themed)] = &[
    (ids!(settings_service_title), Themed::Text),
    (ids!(service_config_summary), Themed::Text),
    (ids!(service_config_default), Themed::Text),
    (ids!(service_config_save), Themed::Both),
    (ids!(service_config_reset), Themed::Both),
    (ids!(service_config_refresh), Themed::Both),
    (ids!(service_config_export), Themed::Both),
    (ids!(service_config_test), Themed::Both),
    (ids!(service_config_update), Themed::Both),
    (ids!(service_config_result), Themed::Text),
    (ids!(backup_hint), Themed::Text),
    (ids!(backup_restore), Themed::Both),
];

enum Reply {
    Read { fields: Value, extra: Value },
    Write(Value),
    Message(String),
    Backup(String),
}

pub(crate) struct ServiceSettings {
    root: WidgetRef,
    task: Task<Reply>,
    section: Option<Section>,
    attachment: Option<u64>,
    fields: Value,
    keys: Vec<String>,
    ready: bool,
    themed: Option<(f64, u64)>,
}

impl ServiceSettings {
    pub fn new(root: WidgetRef) -> Self {
        Self {
            root,
            task: Task::default(),
            section: None,
            attachment: None,
            fields: Value::Null,
            keys: Vec::new(),
            ready: false,
            themed: None,
        }
    }

    pub fn sync(&mut self, cx: &mut Cx, section: Section, api: Option<&Api>) {
        let visible = api.is_some() && section != Section::General;
        self.root.set_visible(cx, visible);
        let attachment = api.map(Api::id);
        if self.attachment != attachment {
            *self = Self::new(self.root.clone());
            self.attachment = attachment;
        }
        let Some(api) = api.filter(|_| visible) else {
            return;
        };
        let theme = (frame::light_mode(), cx.reload_generation);
        if self.themed != Some(theme) {
            let mut root = self.root.clone();
            let light = theme.0;
            script_apply_eval!(cx, root, {draw_bg +: {light: #(light)}});
            frame::apply_light(cx, &self.root, THEMED, light);
            self.themed = Some(theme);
        }
        if self.section != Some(section) {
            self.section = Some(section);
            self.clear(cx);
        }
        let title = match section {
            Section::General => "AutoNav service",
            Section::Storage => "Data & storage",
            Section::Experiment => "Experiment defaults",
            Section::Safety => "Teleop & safety",
            Section::Network => "AutoNav server configuration",
            Section::About => "AutoNav runtime",
        };
        update_label(cx, &self.root, ids!(settings_service_title), title);
        if let Some(result) = self.task.poll() {
            match result {
                Ok(Reply::Read { fields, extra }) => {
                    self.set_fields(cx, fields);
                    let note = match section {
                        Section::Storage => storage_summary(&extra),
                        Section::Network => network_summary(&extra),
                        Section::About => about_summary(&extra),
                        _ => "The AutoNav service validates changes. Updated values may require a service restart.".into(),
                    };
                    update_label(cx, &self.root, ids!(service_config_summary), &note);
                }
                Ok(Reply::Write(data)) => {
                    let restart = data["pending_restart"] == true;
                    self.set_fields(cx, data);
                    update_label(
                        cx,
                        &self.root,
                        ids!(service_config_result),
                        if restart {
                            "Settings saved. Restart AutoNav to apply them."
                        } else {
                            "Settings saved."
                        },
                    );
                }
                Ok(Reply::Message(text)) => {
                    update_label(cx, &self.root, ids!(service_config_result), &text)
                }
                Ok(Reply::Backup(text)) => self
                    .root
                    .text_input(cx, ids!(service_config_backup))
                    .set_text(cx, &text),
                Err(error) => update_label(cx, &self.root, ids!(service_config_result), &error),
            }
        }
        if !self.ready && !self.task.busy() {
            self.load(api, section);
        }
        for (path, visible) in [
            (ids!(service_config_editor), !self.keys.is_empty()),
            (ids!(service_config_export), section == Section::Storage),
            (ids!(service_config_test), section == Section::Network),
            (ids!(service_config_update), section == Section::About),
        ] {
            self.root.widget(cx, path).set_visible(cx, visible);
        }
        let writable =
            self.fields["writable"] == true && !self.task.busy() && self.selected(cx).is_some();
        for (path, enabled) in [
            (ids!(service_config_save), writable),
            (ids!(service_config_reset), writable),
            (
                ids!(backup_restore),
                section == Section::Storage && self.fields["writable"] == true && !self.task.busy(),
            ),
        ] {
            let widget = self.root.widget(cx, path);
            widget.as_button().set_enabled(cx, enabled);
            if widget.disabled(cx) == enabled {
                widget.set_disabled(cx, !enabled);
            }
        }
    }

    fn clear(&mut self, cx: &mut Cx) {
        self.task = Task::default();
        self.fields = Value::Null;
        self.keys.clear();
        self.ready = false;
        update_label(
            cx,
            &self.root,
            ids!(service_config_summary),
            "Loading AutoNav settings…",
        );
        update_label(cx, &self.root, ids!(service_config_result), "");
        self.root
            .widget(cx, ids!(service_backup_editor))
            .set_visible(cx, false);
        self.root
            .text_input(cx, ids!(service_config_backup))
            .set_text(cx, "");
    }

    fn load(&mut self, api: &Api, section: Section) {
        let api = api.clone();
        self.ready = self.task.spawn(move || {
            if section == Section::About {
                return Ok(Reply::Read {
                    fields: Value::Null,
                    extra: api.get("/api/settings/about")?,
                });
            }
            let fields = api.get("/api/settings")?;
            let extra = match section {
                Section::Storage => api.get("/api/settings/storage")?,
                Section::Network => api.get("/api/settings/about")?,
                _ => Value::Null,
            };
            Ok(Reply::Read { fields, extra })
        });
    }

    fn set_fields(&mut self, cx: &mut Cx, fields: Value) {
        let selected = self.selected(cx).map(str::to_owned);
        self.fields = fields;
        self.keys = self.fields["fields"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, _)| key)
            .filter(|key| matches_section(self.section, key))
            .cloned()
            .collect();
        if self.keys.is_empty() {
            return;
        }
        let index = self
            .keys
            .iter()
            .position(|key| Some(key.as_str()) == selected.as_deref())
            .unwrap_or_default();
        let drop_down = self.root.drop_down(cx, ids!(service_config_pick));
        drop_down.set_labels(cx, self.keys.clone());
        drop_down.set_selected_item(cx, index);
        self.show_value(cx);
    }

    fn selected(&self, cx: &Cx) -> Option<&str> {
        self.keys
            .get(
                self.root
                    .drop_down(cx, ids!(service_config_pick))
                    .selected_item(),
            )
            .map(String::as_str)
    }

    fn show_value(&self, cx: &mut Cx) {
        let Some(key) = self.selected(cx) else { return };
        let data = &self.fields["fields"][key];
        let value = serde_json::to_string(&data["value"]).unwrap_or_else(|_| "null".into());
        self.root
            .text_input(cx, ids!(service_config_value))
            .set_text(cx, &value);
        update_label(
            cx,
            &self.root,
            ids!(service_config_default),
            &format!(
                "JSON value · Default {}{}",
                data["default"],
                if data["overridden"] == true {
                    " · Overridden"
                } else {
                    ""
                }
            ),
        );
    }

    pub fn actions(&mut self, cx: &mut Cx, actions: &Actions, api: &Api) -> bool {
        let Some(section) = self.section.filter(|_| self.root.visible()) else {
            return false;
        };
        if self
            .root
            .drop_down(cx, ids!(service_config_pick))
            .selected(actions)
            .is_some()
        {
            self.show_value(cx);
            return true;
        }
        if self.task.busy() {
            return false;
        }
        let clicked = |cx: &Cx, path| self.root.button(cx, path).clicked(actions);
        if clicked(cx, ids!(service_config_refresh)) {
            self.load(api, section);
            return true;
        }
        let api = api.clone();
        if section == Section::Storage && clicked(cx, ids!(service_config_export)) {
            self.root
                .widget(cx, ids!(service_backup_editor))
                .set_visible(cx, true);
            return self.task.spawn(move || {
                let data: Value = api.get("/api/settings/export")?;
                Ok(Reply::Backup(
                    data["console_yaml"].as_str().unwrap_or("").to_owned(),
                ))
            });
        }
        if section == Section::Storage
            && self.fields["writable"] == true
            && self.root.widget(cx, ids!(service_backup_editor)).visible()
            && clicked(cx, ids!(backup_restore))
        {
            let yaml = self.root.text_input(cx, ids!(service_config_backup)).text();
            if yaml.trim().is_empty() {
                update_label(
                    cx,
                    &self.root,
                    ids!(service_config_result),
                    "Paste an AutoNav YAML backup first.",
                );
                return true;
            }
            return self.task.spawn(move || {
                api.post(
                    "/api/settings/import",
                    &[],
                    Some(&json!({"console_yaml": yaml})),
                )
                .map(Reply::Write)
            });
        }
        if section == Section::Network && clicked(cx, ids!(service_config_test)) {
            let input = self.root.text_input(cx, ids!(service_config_value)).text();
            let body = network_test_values(self.selected(cx), &input);
            return self.task.spawn(move || {
                let data: Value = api.post("/api/settings/network_test", &[], Some(&body))?;
                Ok(Reply::Message(
                    serde_json::to_string_pretty(&data["results"]).unwrap_or_default(),
                ))
            });
        }
        if section == Section::About && clicked(cx, ids!(service_config_update)) {
            return self.task.spawn(move || {
                let data: Value = api.get_with("/api/settings/update", &[("force", "true")])?;
                Ok(Reply::Message(
                    serde_json::to_string_pretty(&data).unwrap_or_default(),
                ))
            });
        }
        if self.fields["writable"] != true {
            return false;
        }
        let Some(key) = self.selected(cx).map(str::to_owned) else {
            return false;
        };
        let body = if clicked(cx, ids!(service_config_reset)) {
            json!({"reset": [key]})
        } else if clicked(cx, ids!(service_config_save)) {
            let edit = self.root.text_input(cx, ids!(service_config_value)).text();
            let Ok(value) = serde_json::from_str::<Value>(&edit) else {
                update_label(
                    cx,
                    &self.root,
                    ids!(service_config_result),
                    "Enter a valid JSON value, including quotes around text.",
                );
                return true;
            };
            json!({"set": {(key): value}})
        } else {
            return false;
        };
        self.task
            .spawn(move || api.put("/api/settings", &[], Some(&body)).map(Reply::Write))
    }
}

fn matches_section(section: Option<Section>, key: &str) -> bool {
    match section {
        Some(Section::Storage) => matches!(
            key,
            "paths.data_root"
                | "mapping.maps_dir"
                | "mapping.runs_dir"
                | "evaluation.results_dir"
                | "server.log_dir"
                | "playback.bag_dirs"
        ),
        Some(Section::Experiment) => {
            !matches_section(Some(Section::Storage), key)
                && (["evaluation.", "batch.", "navigation.", "playback."]
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
                    || key == "mapping.gt_topic")
        }
        Some(Section::Safety) => key.starts_with("teleop.") || key.starts_with("estop."),
        Some(Section::Network) => {
            (key.starts_with("server.") && key != "server.log_dir") || key.starts_with("plugins.")
        }
        _ => false,
    }
}

fn storage_summary(value: &Value) -> String {
    let folders = value["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|folder| {
            format!(
                "{}  ·  {} items  ·  {} bytes",
                folder["path"].as_str().unwrap_or("—"),
                folder["items"],
                folder["bytes"]
            )
        });
    let disks = value["disks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|disk| {
            let free = disk["free"].as_u64()? as f64 / (1024_f64 * 1024.0 * 1024.0);
            let total = disk["total"].as_u64()? as f64 / (1024_f64 * 1024.0 * 1024.0);
            Some(format!(
                "{} disk · {free:.1} GiB free of {total:.1} GiB",
                disk["path"].as_str().unwrap_or("Data")
            ))
        });
    folders.chain(disks).collect::<Vec<_>>().join("\n")
}

fn network_summary(value: &Value) -> String {
    format!(
        "Listen {}:{} · ROS_DOMAIN_ID {} · {}\nChanges may require an AutoNav restart.",
        value["host"].as_str().unwrap_or("—"),
        value["port"],
        value["domain_id"].as_str().unwrap_or("—"),
        value["rmw"].as_str().unwrap_or("—")
    )
}

fn network_test_values(key: Option<&str>, edit: &str) -> Value {
    let test_key = match key {
        Some("plugins.market.proxy") => "proxy",
        Some("plugins.pip.proxy") => "pip_proxy",
        Some("plugins.pip.index_url") => "pip_index_url",
        Some("plugins.market.index_urls") => "market_index_url",
        _ => return json!({}),
    };
    let value = serde_json::from_str::<Value>(edit).unwrap_or_default();
    let input = if test_key == "market_index_url" {
        value[0].as_str()
    } else {
        value.as_str()
    };
    input.map_or_else(|| json!({}), |url| json!({(test_key): url}))
}

fn about_summary(value: &Value) -> String {
    [
        "version",
        "ros_distro",
        "rmw",
        "domain_id",
        "python",
        "os",
        "data_root",
        "user_file",
    ]
    .iter()
    .filter_map(|key| {
        value[*key]
            .as_str()
            .map(|value| format!("{key}  ·  {value}"))
    })
    .collect::<Vec<_>>()
    .join("\n")
}
