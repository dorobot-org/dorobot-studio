use std::collections::BTreeMap;

use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    nav_service::{Api, Task, segment},
    mapping_panel::{set_button, set_options, update_label},
};

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Note = mod.widgets.DvizLabel{width: Fill padding: 0.0 max_lines: 5
        draw_text +: {wrap: Words text_style: mod.widgets.ux.TEXT_BODY{font_size: 11.0}}}
    mod.widgets.SlamParameters = View{width: Fill height: Fit flow: Down spacing: 6.0
        configure_slam := mod.widgets.ux.ToolButton{width: Fill text: "SLAM parameters" enabled: false}
        slam_parameter_fields := View{visible: false width: Fill height: Fit flow: Down spacing: 6.0
            slam_parameter_scope := Note{text: ""}
            slam_parameter_choice := DropDown{width: Fill labels: ["Loading parameters…"]}
            slam_parameter_detail := Note{text: ""}
            slam_parameter_edit := View{visible: false width: Fill height: Fit flow: Down spacing: 5.0
                slam_parameter_value := TextInput{width: Fill height: 30.0 empty_text: "Automatic"}
                slam_parameter_reset := mod.widgets.ux.ToolButton{width: Fill text: "Use automatic value"}
            }
            slam_parameter_save := mod.widgets.ux.PrimaryButton{width: Fill text: "Save parameters" enabled: false}
            slam_parameter_status := Note{text: ""}
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Context {
    pub stack: String,
    pub bag: Option<String>,
}

#[derive(Deserialize)]
struct Config {
    scope: String,
    algorithm: String,
    user_count: usize,
    params: Vec<Parameter>,
}

#[derive(Deserialize)]
struct Parameter {
    key: String,
    source: String,
    value: Value,
    auto: Value,
    user: Option<Value>,
    tunable: Option<Tunable>,
}

#[derive(Deserialize)]
struct Tunable {
    #[serde(rename = "type")]
    kind: String,
    label: Localized,
    help: Localized,
    min: Option<f64>,
    max: Option<f64>,
}

#[derive(Deserialize)]
struct Localized {
    en: Option<String>,
}

impl Parameter {
    fn label(&self) -> String {
        self.tunable
            .as_ref()
            .and_then(|tunable| tunable.label.en.clone())
            .unwrap_or_else(|| self.key.clone())
    }

    fn detail(&self) -> String {
        let mut text = format!(
            "{} · {}\nCurrent {} · Automatic {}",
            self.key, self.source, self.value, self.auto
        );
        if let Some(tunable) = &self.tunable {
            if let (Some(min), Some(max)) = (tunable.min, tunable.max) {
                text.push_str(&format!(" · Range {min}–{max}"));
            }
            if let Some(help) = &tunable.help.en {
                text.push('\n');
                text.push_str(help);
            }
        }
        text
    }

    fn parse(&self, input: &str) -> Result<Option<Value>, String> {
        let Some(tunable) = &self.tunable else {
            return Ok(None);
        };
        let text = input.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let error = || format!("Enter a valid {} value for {}.", tunable.kind, self.label());
        let value = match tunable.kind.as_str() {
            "int" => Value::from(text.parse::<i64>().map_err(|_| error())?),
            "float" => {
                let number = text
                    .parse::<f64>()
                    .ok()
                    .filter(|number| number.is_finite())
                    .ok_or_else(error)?;
                Value::from(number)
            }
            "bool" => Value::from(text.parse::<bool>().map_err(|_| error())?),
            _ => return Err(error()),
        };
        if let Some(number) = value.as_f64() {
            if tunable.min.is_some_and(|min| number < min)
                || tunable.max.is_some_and(|max| number > max)
            {
                return Err(format!("{} is outside the allowed range.", self.label()));
            }
        }
        if value == self.auto
            || value
                .as_f64()
                .zip(self.auto.as_f64())
                .is_some_and(|(value, auto)| value == auto)
        {
            Ok(None)
        } else {
            Ok(Some(value))
        }
    }
}

#[derive(Default)]
pub(crate) struct Editor {
    open: bool,
    context: Option<Context>,
    config: Option<Config>,
    task: Task<Config>,
    saving: bool,
    drafts: BTreeMap<String, String>,
    index: usize,
    message: String,
}

impl Editor {
    pub fn saving(&self) -> bool {
        self.saving
    }

    pub fn theme(cx: &mut Cx, root: &WidgetRef, light: f64) {
        frame::apply_light(
            cx,
            root,
            &[
                (ids!(configure_slam), Themed::Both),
                (ids!(slam_parameter_scope), Themed::Text),
                (ids!(slam_parameter_detail), Themed::Text),
                (ids!(slam_parameter_reset), Themed::Both),
                (ids!(slam_parameter_save), Themed::Both),
                (ids!(slam_parameter_status), Themed::Text),
            ],
            light,
        );
    }

    pub fn sync(&mut self, cx: &mut Cx, root: &WidgetRef, api: &Api, context: Option<Context>) {
        if self.context != context {
            self.context = context;
            self.task = Task::default();
            self.saving = false;
            self.clear(cx, root);
            if self.open {
                self.load(api);
            }
        }
        if let Some(result) = self.task.poll() {
            match result {
                Ok(config) => {
                    self.message = if self.saving {
                        "Parameters saved for the next SLAM start.".into()
                    } else {
                        String::new()
                    };
                    let index = self.index;
                    self.drafts = config
                        .params
                        .iter()
                        .filter_map(|row| {
                            row.user
                                .as_ref()
                                .map(|user| (row.key.clone(), user.to_string()))
                        })
                        .collect();
                    let picker = root.drop_down(cx, ids!(slam_parameter_choice));
                    set_options(
                        cx,
                        &picker,
                        config.params.iter().map(Parameter::label),
                        "No parameters",
                    );
                    picker.set_dimmed_items(
                        cx,
                        config
                            .params
                            .iter()
                            .map(|row| row.tunable.is_none())
                            .collect(),
                    );
                    self.index = index.min(config.params.len().saturating_sub(1));
                    picker.set_selected_item(cx, self.index);
                    self.config = Some(config);
                    self.fill(cx, root);
                }
                Err(error) => self.message = error,
            }
            self.saving = false;
        }
        let visible = self.open && self.context.is_some();
        root.widget(cx, ids!(slam_parameter_fields))
            .set_visible(cx, visible);
        set_button(
            cx,
            root,
            ids!(configure_slam),
            if visible {
                "Hide SLAM parameters"
            } else {
                "SLAM parameters"
            },
            self.context.is_some() && !self.saving,
        );
        if !visible {
            return;
        }
        let param = self
            .config
            .as_ref()
            .and_then(|config| config.params.get(self.index));
        let editable = param.is_some_and(|row| row.tunable.is_some()) && !self.task.busy();
        root.widget(cx, ids!(slam_parameter_edit))
            .set_visible(cx, editable);
        set_button(
            cx,
            root,
            ids!(slam_parameter_reset),
            "Use automatic value",
            editable,
        );
        set_button(
            cx,
            root,
            ids!(slam_parameter_save),
            "Save parameters",
            self.config.is_some() && !self.task.busy(),
        );
        let scope = self
            .config
            .as_ref()
            .map(|config| {
                format!(
                    "{} · {} · {} overrides",
                    config.algorithm, config.scope, config.user_count
                )
            })
            .unwrap_or_default();
        update_label(cx, root, ids!(slam_parameter_scope), &scope);
        update_label(
            cx,
            root,
            ids!(slam_parameter_detail),
            &param.map(Parameter::detail).unwrap_or_default(),
        );
        update_label(cx, root, ids!(slam_parameter_status), &self.message);
    }

    pub fn actions(&mut self, cx: &mut Cx, root: &WidgetRef, actions: &Actions, api: &Api) -> bool {
        if root.button(cx, ids!(configure_slam)).clicked(actions) {
            if self.context.is_some() && !self.saving {
                self.open = !self.open;
                self.task = Task::default();
                self.clear(cx, root);
                if self.open {
                    self.load(api);
                }
            }
            return true;
        }
        if !self.open || self.task.busy() {
            return false;
        }
        if self.config.is_none() {
            return false;
        }
        let value = root.text_input(cx, ids!(slam_parameter_value));
        if let Some(index) = root
            .drop_down(cx, ids!(slam_parameter_choice))
            .changed(actions)
        {
            self.store_current(value.text());
            self.index = index;
            self.fill(cx, root);
            return true;
        }
        if root.button(cx, ids!(slam_parameter_reset)).clicked(actions) {
            value.set_text(cx, "");
            self.store_current(String::new());
            return true;
        }
        if let Some(text) = value.changed(actions) {
            self.store_current(text);
        }
        if root.button(cx, ids!(slam_parameter_save)).clicked(actions) {
            self.store_current(value.text());
            let values = match draft_values(self.config.as_ref().unwrap(), &self.drafts) {
                Ok(values) => values,
                Err(error) => {
                    self.message = error;
                    return true;
                }
            };
            let Some(context) = self.context.clone() else {
                return true;
            };
            let api = api.clone();
            self.saving = self
                .task
                .spawn(move || config_request(&api, &context, Some(values)));
            self.message = "Saving parameters…".into();
            return true;
        }
        false
    }

    fn clear(&mut self, cx: &mut Cx, root: &WidgetRef) {
        self.config = None;
        self.drafts.clear();
        self.index = 0;
        self.message.clear();
        let picker = root.drop_down(cx, ids!(slam_parameter_choice));
        set_options(cx, &picker, std::iter::empty(), "Loading parameters…");
        picker.set_dimmed_items(cx, Vec::new());
    }

    fn load(&mut self, api: &Api) {
        if let Some(context) = self.context.clone() {
            let api = api.clone();
            self.task
                .spawn(move || config_request(&api, &context, None));
            self.message = "Loading parameters…".into();
        }
    }

    fn fill(&self, cx: &mut Cx, root: &WidgetRef) {
        let value = self
            .config
            .as_ref()
            .and_then(|config| config.params.get(self.index))
            .and_then(|row| self.drafts.get(&row.key))
            .map(String::as_str)
            .unwrap_or_default();
        root.text_input(cx, ids!(slam_parameter_value))
            .set_text(cx, value);
    }

    fn store_current(&mut self, value: String) {
        if let Some(row) = self
            .config
            .as_ref()
            .and_then(|config| config.params.get(self.index))
        {
            if row.tunable.is_some() {
                self.drafts.insert(row.key.clone(), value);
            }
        }
    }
}

fn draft_values(
    config: &Config,
    draft: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Value>, String> {
    let mut values = BTreeMap::new();
    for row in &config.params {
        if let Some(text) = draft.get(&row.key) {
            if let Some(value) = row.parse(text)? {
                values.insert(row.key.clone(), value);
            }
        }
    }
    Ok(values)
}

fn config_request(
    api: &Api,
    context: &Context,
    values: Option<BTreeMap<String, Value>>,
) -> Result<Config, String> {
    let path = format!("/api/slam_config/{}", segment(&context.stack));
    let query = context.bag.as_deref().map(|bag| [("bag", bag)]);
    let query = query
        .as_ref()
        .map(|query| query.as_slice())
        .unwrap_or_default();
    match values {
        Some(values) => api.put(&path, query, Some(&json!({"values": values}))),
        None => api.get_with(&path, query),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_requests_keep_bag_scope_and_put_the_replacement_values() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
            thread,
            time::Duration,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut parts = line.split_ascii_whitespace();
                let method = parts.next().unwrap().to_owned();
                let url =
                    url::Url::parse(&format!("http://localhost{}", parts.next().unwrap())).unwrap();
                let mut length = 0;
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((header, value)) = line.split_once(':') {
                        if header.eq_ignore_ascii_case("Content-Length") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                requests.push((method, url, body));
                let reply = r#"{"scope":"sensor:lidar","algorithm":"FAST-LIO2","user_count":1,"params":[]}"#;
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
            requests
        });

        let bag = "/bags/Office & corridor";
        let context = Context {
            stack: "mapping_fastlio".into(),
            bag: Some(bag.into()),
        };
        assert_eq!(
            config_request(&api, &context, None).unwrap().scope,
            "sensor:lidar"
        );
        config_request(
            &api,
            &context,
            Some(BTreeMap::from([("lidar_only".into(), json!(true))])),
        )
        .unwrap();
        let requests = server.join().unwrap();
        for (method, url, _) in &requests {
            assert!(matches!(method.as_str(), "GET" | "PUT"));
            assert_eq!(url.path(), "/api/slam_config/mapping_fastlio");
            assert_eq!(url.query_pairs().next().unwrap().1, bag);
        }
        assert_eq!(requests[0].0, "GET");
        assert!(requests[0].2.is_empty());
        assert_eq!(requests[1].0, "PUT");
        assert_eq!(
            serde_json::from_slice::<Value>(&requests[1].2).unwrap(),
            json!({"values":{"lidar_only":true}})
        );
    }

    #[test]
    fn edited_values_include_existing_overrides_and_omit_automatic_and_readonly_values() {
        let config: Config = serde_json::from_value(json!({
            "scope":"sim","algorithm":"Fast LIO","user_count":1,
            "params":[
                {"key":"voxel","source":"base","value":0.25,"auto":0.5,"user":0.25,
                 "tunable":{"type":"float","label":{"en":"Voxel"},"help":{},"min":0.1,"max":2}},
                {"key":"iterations","source":"base","value":4,"auto":4,"tunable":{"type":"int","label":{},"help":{},"min":1,"max":10}},
                {"key":"fixed","source":"base","value":[1,2,3],"auto":[1,2,3]}
            ]
        })).unwrap();
        let mut drafts = BTreeMap::from([
            ("voxel".into(), "0.25".into()),
            ("iterations".into(), "4".into()),
            ("fixed".into(), "[3,2,1]".into()),
        ]);
        assert_eq!(
            draft_values(&config, &drafts).unwrap(),
            BTreeMap::from([("voxel".into(), json!(0.25))])
        );
        drafts.insert("iterations".into(), "12".into());
        assert!(draft_values(&config, &drafts).is_err());
        drafts.insert("iterations".into(), "5".into());
        drafts.insert("voxel".into(), "".into());
        assert_eq!(
            draft_values(&config, &drafts).unwrap(),
            BTreeMap::from([("iterations".into(), json!(5))])
        );
    }
}
