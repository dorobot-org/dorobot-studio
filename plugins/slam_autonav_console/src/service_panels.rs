use crate::{
    autonav::{segment, Api, Task},
    mapping_panel::update_label,
};
use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Title = mod.widgets.DvizLabel{padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
    let Detail = mod.widgets.DvizLabel{width: Fill padding: 0.0 max_lines: 160
        draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
    let Card = mod.widgets.ux.Card{width: Fill height: Fit flow: Down padding: 12.0 spacing: 10.0
        draw_bg +: {border_radius: 11.0}}
    let Row = View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}}
    let Tool = mod.widgets.ux.ToolButton{}
    mod.widgets.SlamServiceMonitor = ScrollYView{width: Fill height: Fill flow: Down spacing: 10.0
        monitor_heading := Title{text: "Monitor"}
        summary := Detail{text: "Waiting for ROS 2 status"}
        processes_card := Card{
            processes_heading := Title{text: "Process groups"}
            processes := Detail{}
            Row{
                process_pick := DropDown{width: Fill labels: ["Choose a group"]}
                start_group := Tool{text: "Start"}
                stop_group := Tool{text: "Stop"}
                show_group_log := Tool{text: "Log"}
            }
            action_result := Detail{}
            group_log := Detail{}
        }
        topics_card := Card{
            topics_heading := Title{text: "ROS topics"}
            topics := Detail{}
        }
        frame_card := Card{
            frames_heading := Title{text: "TF frames"}
            frames := Detail{}
        }
        nodes_card := Card{
            nodes_heading := Title{text: "ROS nodes"}
            nodes := Detail{}
        }
    }
    mod.widgets.SlamServicePlugins = ScrollYView{width: Fill height: Fill flow: Down spacing: 10.0
        service_plugins_heading := Title{text: "Plugins"}
        Row{
            installed_plugins := Tool{text: "Installed"}
            plugin_catalog := Tool{text: "Plugin market"}
            refresh_plugins := Tool{text: "Refresh"}
            rescan_plugins := Tool{text: "Rescan"}
        }
        plugins_card := Card{
            plugins_location := Detail{text: "Loading the AutoNav plugin list"}
            plugins_list := Detail{}
            Row{
                plugin_pick := DropDown{width: Fill labels: ["Choose a plugin"]}
                plugin_enable := Tool{text: "Enable"}
                plugin_details := Tool{text: "Settings"}
                plugin_install := Tool{text: "Install / update" visible: false}
            }
            selected_plugin := Detail{}
            plugin_result := Detail{}
            plugin_python := View{width: Fill height: Fit flow: Down spacing: 6.0 visible: false
                plugin_python_state := Detail{}
                Row{
                    plugin_python_install := Tool{text: "Install Python packages"}
                    plugin_python_log := Tool{text: "Install log"}
                    plugin_python_remove := Tool{text: "Remove Python environment"}
                }
                plugin_python_log_text := Detail{}
            }
            plugin_zip := Row{visible: false
                plugin_zip_path := TextInput{width: Fill height: 32.0 empty_text: "Local plugin .zip path"}
                plugin_zip_upload := Tool{text: "Upload ZIP"}
            }
            plugin_editor := View{width: Fill height: Fit flow: Down spacing: 6.0 visible: false
                plugin_editor_title := Title{text: "Plugin settings"}
                plugin_editor_hint := Detail{text: "Edit the JSON object of values, then save."}
                plugin_values := TextInput{width: Fill height: 100.0 is_multiline: true}
                save_plugin := Tool{text: "Save settings"}
            }
        }
    }
}

fn label(cx: &mut Cx, root: &WidgetRef, path: &[LiveId], value: &str) {
    update_label(cx, root, path, value);
}

fn active_button(cx: &mut Cx, root: &WidgetRef, path: &[LiveId], enabled: bool) {
    let widget = root.widget(cx, path);
    widget.as_button().set_enabled(cx, enabled);
    if widget.disabled(cx) == enabled {
        widget.set_disabled(cx, !enabled);
    }
}

fn string<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or("—")
}

fn english(value: &Value) -> &str {
    value
        .as_str()
        .or_else(|| value["en"].as_str())
        .unwrap_or("—")
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn summary(items: &[Value], row: impl FnMut(&Value) -> String) -> String {
    items
        .iter()
        .take(100)
        .map(row)
        .collect::<Vec<_>>()
        .join("\n")
}

fn theme(
    cx: &mut Cx,
    root: &WidgetRef,
    themed: &mut Option<(f64, u64)>,
    entries: &[(&[LiveId], Themed)],
) {
    let style = (frame::light_mode(), cx.reload_generation);
    if *themed != Some(style) {
        frame::apply_light(cx, root, entries, style.0);
        *themed = Some(style);
    }
}

pub(crate) struct ServiceMonitor {
    root: WidgetRef,
    fetch: Task<Value>,
    action: Task<String>,
    stacks: Vec<Value>,
    last_fetch: Option<Instant>,
    ready: bool,
    themed: Option<(f64, u64)>,
}

impl ServiceMonitor {
    pub fn new(root: WidgetRef) -> Self {
        Self {
            root,
            fetch: Task::default(),
            action: Task::default(),
            stacks: Vec::new(),
            last_fetch: None,
            ready: false,
            themed: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.root.clone());
    }

    pub fn sync(&mut self, cx: &mut Cx, api: &Api) {
        use Themed::*;
        theme(
            cx,
            &self.root,
            &mut self.themed,
            &[
                (ids!(monitor_heading), Text),
                (ids!(summary), Text),
                (ids!(processes_card), Bg),
                (ids!(processes_heading), Text),
                (ids!(processes), Text),
                (ids!(start_group), Both),
                (ids!(stop_group), Both),
                (ids!(show_group_log), Both),
                (ids!(action_result), Text),
                (ids!(group_log), Text),
                (ids!(topics_card), Bg),
                (ids!(topics_heading), Text),
                (ids!(topics), Text),
                (ids!(frame_card), Bg),
                (ids!(frames_heading), Text),
                (ids!(frames), Text),
                (ids!(nodes_card), Bg),
                (ids!(nodes_heading), Text),
                (ids!(nodes), Text),
            ],
        );
        if let Some(result) = self.action.poll() {
            match result {
                Ok(text) => label(cx, &self.root, ids!(group_log), &text),
                Err(error) => label(cx, &self.root, ids!(action_result), &error),
            }
            self.last_fetch = None;
        }
        if let Some(result) = self.fetch.poll() {
            self.ready = result.is_ok();
            match result {
                Ok(data) => self.display(cx, &data),
                Err(error) => label(cx, &self.root, ids!(summary), &error),
            }
        }
        if self
            .last_fetch
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            let api = api.clone();
            if self.fetch.spawn(move || api.get("/api/status")) {
                self.last_fetch = Some(Instant::now());
            }
        }
        let selected = self
            .selected(cx)
            .filter(|_| self.ready && !self.action.busy());
        let usable = selected.filter(|item| item["page_only"] != true);
        let state = usable.map(|item| string(item, "state"));
        active_button(
            cx,
            &self.root,
            ids!(start_group),
            state.is_some_and(|state| matches!(state, "idle" | "exited" | "failed")),
        );
        active_button(cx, &self.root, ids!(stop_group), state == Some("running"));
        active_button(cx, &self.root, ids!(show_group_log), selected.is_some());
    }

    fn selected(&self, cx: &Cx) -> Option<&Value> {
        self.stacks
            .get(self.root.drop_down(cx, ids!(process_pick)).selected_item())
    }

    fn display(&mut self, cx: &mut Cx, data: &Value) {
        let root = &self.root;
        let pick = root.drop_down(cx, ids!(process_pick));
        let old = pick.selected_item();
        let selected = self.stacks.get(old).and_then(|item| item["name"].as_str());
        let stacks = items(&data["stacks"]);
        if !self
            .stacks
            .iter()
            .map(|v| string(v, "name"))
            .eq(stacks.iter().map(|v| string(v, "name")))
        {
            let index = stacks
                .iter()
                .position(|row| row["name"].as_str() == selected)
                .unwrap_or_default();
            let mut labels: Vec<_> = stacks
                .iter()
                .map(|row| english(&row["label"]).to_owned())
                .collect();
            if labels.is_empty() {
                labels.push("No process groups".into());
            }
            pick.set_labels(cx, labels);
            pick.set_selected_item(cx, index);
        }
        self.stacks = stacks.to_vec();
        let time = data
            .pointer("/clock/sim_time")
            .and_then(Value::as_f64)
            .map_or_else(|| "—".into(), |time| format!("{time:.1} s"));
        label(
            cx,
            root,
            ids!(summary),
            &format!(
                "AutoNav connected    Sim time {time}    CPU {}%    Memory {}%",
                data["resources"]["cpu"], data["resources"]["mem"]
            ),
        );
        label(
            cx,
            root,
            ids!(processes),
            &summary(stacks, |row| {
                let mut parts = vec![
                    english(&row["label"]).to_owned(),
                    string(row, "state").to_owned(),
                ];
                if let Some(preset) = row["preset"].as_str() {
                    parts.push(preset.into());
                }
                if let Some(origin) = row["origin"].as_str() {
                    parts.push(format!("from {origin}"));
                }
                if let Some(uptime) = row["uptime"].as_f64() {
                    parts.push(format!("{uptime:.0} s"));
                }
                if let Some(code) = row["exit_code"].as_i64() {
                    parts.push(format!("exit {code}"));
                }
                parts.join("  ·  ")
            }),
        );
        label(
            cx,
            root,
            ids!(topics),
            &summary(items(&data["topics"]), |row| {
                format!(
                    "{}    {} / {} Hz    {} publishers",
                    string(row, "name"),
                    row["hz"],
                    row["expected_hz"],
                    row["publishers"],
                )
            }),
        );
        let frames = items(&data["tf"]["expected"])
            .iter()
            .chain(items(&data["tf"]["other"]))
            .take(100)
            .map(|row| {
                format!(
                    "{} → {}    {}",
                    string(row, "parent"),
                    string(row, "child"),
                    if row["present"] == false {
                        "Missing".into()
                    } else if row["static"] == true {
                        "Static".into()
                    } else {
                        format!("{} Hz", row["hz"])
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        label(cx, root, ids!(frames), &frames);
        label(
            cx,
            root,
            ids!(nodes),
            &summary(items(&data["nodes"]), |node| {
                node.as_str().unwrap_or("").into()
            }),
        );
    }

    pub fn actions(&mut self, cx: &mut Cx, actions: &Actions, api: &Api) -> bool {
        if self
            .root
            .drop_down(cx, ids!(process_pick))
            .selected(actions)
            .is_some()
        {
            label(cx, &self.root, ids!(group_log), "");
            return true;
        }
        let Some(stack) = self
            .selected(cx)
            .filter(|_| self.ready && !self.action.busy())
        else {
            return false;
        };
        let name = segment(string(stack, "name"));
        let start = self.root.button(cx, ids!(start_group)).clicked(actions);
        let stop = self.root.button(cx, ids!(stop_group)).clicked(actions);
        let log = self.root.button(cx, ids!(show_group_log)).clicked(actions);
        let state = string(stack, "state");
        let verb = if log {
            "log"
        } else if stack["page_only"] == true {
            return false;
        } else if start && matches!(state, "idle" | "exited" | "failed") {
            "start"
        } else if stop && state == "running" {
            "stop"
        } else {
            return false;
        };
        label(cx, &self.root, ids!(action_result), "");
        let api = api.clone();
        self.action.spawn(move || {
            let path = format!("/api/stacks/{name}/{verb}");
            if log {
                let data: Value = api.get_with(&path, &[("lines", "80")])?;
                Ok(string(&data, "text").to_owned())
            } else {
                let data: Value = api.post(&path, &[], None)?;
                Ok(format!(
                    "{} · {}",
                    english(&data["label"]),
                    string(&data, "state")
                ))
            }
        })
    }
}

enum PluginResult {
    List(Value),
    Settings(Value),
    Changed(String),
    Log(String),
}

pub(crate) struct ServicePlugins {
    root: WidgetRef,
    task: Task<PluginResult>,
    data: Value,
    market: bool,
    loaded: bool,
    editor: Option<String>,
    themed: Option<(f64, u64)>,
}

impl ServicePlugins {
    pub fn new(root: WidgetRef) -> Self {
        Self {
            root,
            task: Task::default(),
            data: Value::Null,
            market: false,
            loaded: false,
            editor: None,
            themed: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.root.clone());
    }

    pub fn sync(&mut self, cx: &mut Cx, api: &Api) {
        use Themed::*;
        theme(
            cx,
            &self.root,
            &mut self.themed,
            &[
                (ids!(service_plugins_heading), Text),
                (ids!(installed_plugins), Both),
                (ids!(plugin_catalog), Both),
                (ids!(refresh_plugins), Both),
                (ids!(rescan_plugins), Both),
                (ids!(plugins_card), Bg),
                (ids!(plugins_location), Text),
                (ids!(plugins_list), Text),
                (ids!(plugin_enable), Both),
                (ids!(plugin_details), Both),
                (ids!(plugin_install), Both),
                (ids!(selected_plugin), Text),
                (ids!(plugin_result), Text),
                (ids!(plugin_editor_title), Text),
                (ids!(plugin_editor_hint), Text),
                (ids!(save_plugin), Both),
                (ids!(plugin_python_state), Text),
                (ids!(plugin_python_log_text), Text),
                (ids!(plugin_python_install), Both),
                (ids!(plugin_python_log), Both),
                (ids!(plugin_python_remove), Both),
                (ids!(plugin_zip_upload), Both),
            ],
        );
        if let Some(result) = self.task.poll() {
            match result {
                Ok(PluginResult::List(data)) => self.display(cx, data),
                Ok(PluginResult::Changed(text)) => {
                    label(cx, &self.root, ids!(plugin_result), &text);
                    self.loaded = false;
                }
                Ok(PluginResult::Settings(data)) if self.editor.is_some() => {
                    self.root.text_input(cx, ids!(plugin_values)).set_text(
                        cx,
                        &serde_json::to_string_pretty(&data["values"])
                            .unwrap_or_else(|_| "{}".into()),
                    );
                    self.root
                        .widget(cx, ids!(plugin_editor))
                        .set_visible(cx, true);
                }
                Ok(PluginResult::Settings(_)) => {}
                Ok(PluginResult::Log(text)) => {
                    label(cx, &self.root, ids!(plugin_python_log_text), &text)
                }
                Err(error) => label(cx, &self.root, ids!(plugin_result), &error),
            }
        }
        if !self.loaded && !self.task.busy() {
            self.load(api);
        }
        let root = &self.root;
        let selected = self.selected(cx);
        let available = selected.is_some() && !self.task.busy();
        let enable = root.button(cx, ids!(plugin_enable));
        let title = if selected.is_some_and(|row| row["enabled"] == true) {
            "Disable"
        } else {
            "Enable"
        };
        if enable.text() != title {
            enable.set_text(cx, title);
        }
        for (path, visible) in [
            (ids!(plugin_enable), !self.market),
            (ids!(plugin_details), !self.market),
            (ids!(plugin_install), self.market),
            (ids!(rescan_plugins), !self.market),
            (ids!(plugin_zip), self.market),
        ] {
            root.widget(cx, path).set_visible(cx, visible);
        }
        active_button(cx, root, ids!(plugin_enable), available && !self.market);
        active_button(
            cx,
            root,
            ids!(plugin_details),
            available
                && !self.market
                && selected.is_some_and(|row| !items(&row["settings"]).is_empty()),
        );
        active_button(
            cx,
            root,
            ids!(plugin_install),
            available
                && self.market
                && selected
                    .is_some_and(|row| matches!(string(row, "status"), "available" | "update")),
        );
        active_button(
            cx,
            root,
            ids!(save_plugin),
            self.editor.is_some() && !self.task.busy(),
        );
        let python = selected
            .filter(|row| !self.market && row["python"].is_object())
            .map(|row| &row["python"]);
        root.widget(cx, ids!(plugin_python))
            .set_visible(cx, python.is_some());
        if let Some(python) = python {
            let state = string(python, "state");
            let requirements = items(&python["requirements"])
                .iter()
                .filter_map(Value::as_str)
                .take(20)
                .collect::<Vec<_>>()
                .join(", ");
            label(
                cx,
                root,
                ids!(plugin_python_state),
                &format!("Python environment · {state} · {requirements}"),
            );
            active_button(
                cx,
                root,
                ids!(plugin_python_install),
                available && state != "installing",
            );
            active_button(cx, root, ids!(plugin_python_log), available);
            active_button(
                cx,
                root,
                ids!(plugin_python_remove),
                available && matches!(state, "ready" | "outdated"),
            );
        }
        active_button(
            cx,
            root,
            ids!(plugin_zip_upload),
            self.market && !self.task.busy(),
        );
        if let Some(row) = selected {
            let meta = if self.market { row } else { &row["manifest"] };
            label(
                cx,
                root,
                ids!(selected_plugin),
                english(&meta["description"]),
            );
        } else {
            label(cx, root, ids!(selected_plugin), "");
        }
    }

    fn load(&mut self, api: &Api) {
        let api = api.clone();
        let path = if self.market {
            "/api/plugins/market"
        } else {
            "/api/plugins"
        };
        self.loaded = self
            .task
            .spawn(move || api.get(path).map(PluginResult::List));
    }

    fn selected(&self, cx: &Cx) -> Option<&Value> {
        items(&self.data["plugins"]).get(self.root.drop_down(cx, ids!(plugin_pick)).selected_item())
    }

    fn display(&mut self, cx: &mut Cx, data: Value) {
        let root = &self.root;
        label(
            cx,
            root,
            ids!(plugins_location),
            if self.market {
                "AutoNav plugin market"
            } else {
                "Installed AutoNav plugins"
            },
        );
        let rows = items(&data["plugins"]);
        let row_name = |item: &Value| {
            let meta = if self.market { item } else { &item["manifest"] };
            let name = english(&meta["name"]);
            if name == "—" {
                string(item, "id").to_owned()
            } else {
                name.to_owned()
            }
        };
        let old = self.selected(cx).and_then(|row| row["id"].as_str());
        let index = rows
            .iter()
            .position(|row| row["id"].as_str() == old)
            .unwrap_or_default();
        let labels = if rows.is_empty() {
            vec!["No plugins".into()]
        } else {
            rows.iter().map(row_name).collect()
        };
        let select = root.drop_down(cx, ids!(plugin_pick));
        select.set_labels(cx, labels);
        select.set_selected_item(cx, index);
        label(
            cx,
            root,
            ids!(plugins_list),
            &summary(rows, |row| {
                format!(
                    "{}    {}{}",
                    row_name(row),
                    string(row, if self.market { "status" } else { "state" }),
                    if row["restart_needed"] == true {
                        " · restart required"
                    } else {
                        ""
                    }
                )
            }),
        );
        if let Some(error) = data["error"]["code"].as_str() {
            label(cx, root, ids!(plugin_result), &error.replace('_', " "));
        }
        self.data = data;
    }

    fn close_editor(&mut self, cx: &mut Cx) {
        self.editor = None;
        label(cx, &self.root, ids!(plugin_python_log_text), "");
        self.root
            .widget(cx, ids!(plugin_editor))
            .set_visible(cx, false);
    }

    pub fn actions(&mut self, cx: &mut Cx, actions: &Actions, api: &Api) -> bool {
        if self
            .root
            .drop_down(cx, ids!(plugin_pick))
            .selected(actions)
            .is_some()
        {
            self.close_editor(cx);
            return true;
        }
        if self.task.busy() {
            return false;
        }
        if self
            .root
            .button(cx, ids!(installed_plugins))
            .clicked(actions)
            || self.root.button(cx, ids!(plugin_catalog)).clicked(actions)
        {
            self.market = self.root.button(cx, ids!(plugin_catalog)).clicked(actions);
            self.data = Value::Null;
            self.close_editor(cx);
            self.load(api);
            return true;
        }
        if self.root.button(cx, ids!(refresh_plugins)).clicked(actions) {
            self.load(api);
            return true;
        }
        if self.market
            && self
                .root
                .button(cx, ids!(plugin_zip_upload))
                .clicked(actions)
        {
            let path = PathBuf::from(
                self.root
                    .text_input(cx, ids!(plugin_zip_path))
                    .text()
                    .trim(),
            );
            let Some(name) = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
                .filter(|name| name.to_ascii_lowercase().ends_with(".zip"))
            else {
                label(
                    cx,
                    &self.root,
                    ids!(plugin_result),
                    "Choose a local plugin ZIP file.",
                );
                return true;
            };
            let api = api.clone();
            return self.task.spawn(move || {
                api.post_file("/api/plugins/market/upload", &[("name", &name)], &path)?;
                Ok(PluginResult::Changed(
                    "Plugin ZIP installed. Check its restart status.".into(),
                ))
            });
        }
        if !self.market && self.root.button(cx, ids!(rescan_plugins)).clicked(actions) {
            let api = api.clone();
            return self.task.spawn(move || {
                api.post("/api/plugins/rescan", &[], None)
                    .map(PluginResult::List)
            });
        }
        if self.root.button(cx, ids!(save_plugin)).clicked(actions) {
            let Some(id) = &self.editor else { return false };
            let path = format!("/api/plugins/{id}/settings");
            let input = self.root.text_input(cx, ids!(plugin_values)).text();
            let Ok(Value::Object(values)) = serde_json::from_str(&input) else {
                label(
                    cx,
                    &self.root,
                    ids!(plugin_result),
                    "Enter a JSON object of plugin settings.",
                );
                return true;
            };
            let api = api.clone();
            return self.task.spawn(move || {
                api.put(&path, &[], Some(&json!({"values": values})))
                    .map(PluginResult::Settings)
            });
        }
        let Some(row) = self.selected(cx) else {
            return false;
        };
        let id = segment(string(row, "id"));
        let api = api.clone();
        if !self.market && row["python"].is_object() {
            let state = string(&row["python"], "state");
            let install = self
                .root
                .button(cx, ids!(plugin_python_install))
                .clicked(actions);
            let log = self
                .root
                .button(cx, ids!(plugin_python_log))
                .clicked(actions);
            let remove = self
                .root
                .button(cx, ids!(plugin_python_remove))
                .clicked(actions);
            if log {
                return self.task.spawn(move || {
                    let log: Value = api.get(&format!("/api/plugins/{id}/python/log"))?;
                    Ok(PluginResult::Log(string(&log, "text").to_owned()))
                });
            }
            if install && state != "installing" {
                return self.task.spawn(move || {
                    api.post::<Value>(&format!("/api/plugins/{id}/python/install"), &[], None)?;
                    Ok(PluginResult::Changed(
                        "Python installation requested.".into(),
                    ))
                });
            }
            if remove && matches!(state, "ready" | "outdated") {
                return self.task.spawn(move || {
                    api.delete::<Value>(&format!("/api/plugins/{id}/python"), &[])?;
                    Ok(PluginResult::Changed("Python environment removed.".into()))
                });
            }
        }
        if self.market {
            if matches!(string(row, "status"), "available" | "update")
                && self.root.button(cx, ids!(plugin_install)).clicked(actions)
            {
                return self.task.spawn(move || {
                    let path = format!("/api/plugins/market/{id}/install");
                    api.post::<Value>(&path, &[], None)?;
                    Ok(PluginResult::Changed(
                        "Installation staged. Check the plugin's restart status.".into(),
                    ))
                });
            }
        } else if self.root.button(cx, ids!(plugin_enable)).clicked(actions) {
            let enabled = row["enabled"] != true;
            return self.task.spawn(move || {
                api.put::<Value>(
                    &format!("/api/plugins/{id}/enabled"),
                    &[],
                    Some(&json!({"enabled": enabled})),
                )?;
                Ok(PluginResult::Changed("Plugin state saved.".into()))
            });
        } else if self.root.button(cx, ids!(plugin_details)).clicked(actions)
            && !items(&row["settings"]).is_empty()
        {
            let path = format!("/api/plugins/{id}/settings");
            self.editor = Some(id);
            return self
                .task
                .spawn(move || api.get(&path).map(PluginResult::Settings));
        }
        false
    }
}
