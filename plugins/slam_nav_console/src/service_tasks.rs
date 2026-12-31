use crate::{
    nav_service::{segment, Api, Task},
    mapping_panel::update_label,
};
use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;
use serde_json::Value;
use std::time::{Duration, Instant};

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Caption = mod.widgets.DvizLabel{padding: 4.0 width: Fill max_lines: 10}
    let Tool = mod.widgets.ux.ToolButton{height: 27.0 min_height: 27.0}
    mod.widgets.SlamServiceTasks = View{width: Fill height: Fit flow: Down spacing: 6.0 visible: false
        View{width: Fill height: Fit flow: Right spacing: 6.0
            service_origin := Caption{}
            toggle_tasks := Tool{text: "Background tasks"}
            enable_service_controls := Tool{text: "Enable Nav controls" visible: false}
            service_estop := mod.widgets.nx.HotBtn{text: "E-STOP" grab_key_focus: false}
        }
        task_drawer := mod.widgets.ux.Card{width: Fill height: Fit flow: Down spacing: 8.0
            padding: 9.0 visible: false draw_bg +: {border_radius: 9.0}
            task_summary := Caption{text: "Loading background tasks…"}
            View{width: Fill height: Fit flow: Right spacing: 6.0
                task_pick := DropDown{width: Fill labels: ["No tasks"]}
                refresh_tasks := Tool{text: "Refresh"}
                retry_task := Tool{text: "Retry"}
                remove_task := Tool{text: "Remove finished record"}
            }
            task_detail := Caption{}
        }
    }
}

pub(crate) struct ServiceTasks {
    root: WidgetRef,
    pub(crate) show_tasks_button: bool,
    open: bool,
    job: Task<Value>,
    estop: Task<Value>,
    stop_status: Option<String>,
    stop_acknowledged: bool,
    rows: Vec<Value>,
    last_fetch: Option<Instant>,
    themed: Option<(f64, u64)>,
}

impl ServiceTasks {
    pub fn new(root: WidgetRef) -> Self {
        Self {
            root,
            show_tasks_button: true,
            open: false,
            job: Task::default(),
            estop: Task::default(),
            stop_status: None,
            stop_acknowledged: false,
            rows: Vec::new(),
            last_fetch: None,
            themed: None,
        }
    }

    pub fn reset(&mut self, cx: &mut Cx) {
        let show_tasks_button = self.show_tasks_button;
        *self = Self::new(self.root.clone());
        self.show_tasks_button = show_tasks_button;
        self.root
            .widget(cx, ids!(task_drawer))
            .set_visible(cx, false);
        update_label(
            cx,
            &self.root,
            ids!(task_summary),
            "Loading background tasks…",
        );
        update_label(cx, &self.root, ids!(task_detail), "");
    }

    pub fn sync(&mut self, cx: &mut Cx, api: Option<&Api>) {
        self.root.set_visible(cx, api.is_some());
        let Some(api) = api else { return };
        let style = (frame::light_mode(), cx.reload_generation);
        if self.themed != Some(style) {
            self.themed = Some(style);
            frame::apply_light(
                cx,
                &self.root,
                &[
                    (ids!(service_origin), Themed::Text),
                    (ids!(toggle_tasks), Themed::Both),
                    (ids!(enable_service_controls), Themed::Both),
                    (ids!(service_estop), Themed::Both),
                    (ids!(task_drawer), Themed::Bg),
                    (ids!(task_summary), Themed::Text),
                    (ids!(task_detail), Themed::Text),
                    (ids!(refresh_tasks), Themed::Both),
                    (ids!(retry_task), Themed::Both),
                    (ids!(remove_task), Themed::Both),
                ],
                style.0,
            );
        }
        if let Some(result) = self.estop.poll() {
            self.stop_acknowledged = result.is_ok();
            self.stop_status =
                Some(result.map_or_else(|error| error, |_| "Emergency stop accepted".into()));
        }
        self.root
            .widget(cx, ids!(toggle_tasks))
            .set_visible(cx, self.show_tasks_button);
        if !self.show_tasks_button && self.open {
            self.open = false;
            self.root
                .widget(cx, ids!(task_drawer))
                .set_visible(cx, false);
        }
        let enable = self.root.widget(cx, ids!(enable_service_controls));
        enable.set_visible(cx, api.stopped() && self.stop_acknowledged);
        let mut state = format!("Nav · {}", api.origin());
        if let Some(status) = &self.stop_status {
            state.push_str(" · ");
            state.push_str(status);
        }
        update_label(cx, &self.root, ids!(service_origin), &state);
        if !self.open {
            return;
        }
        if let Some(result) = self.job.poll() {
            match result {
                Ok(data) => self.show_rows(cx, data),
                Err(error) => {
                    self.rows.clear();
                    self.root
                        .drop_down(cx, ids!(task_pick))
                        .set_labels(cx, vec!["No tasks".into()]);
                    update_label(cx, &self.root, ids!(task_summary), &error);
                }
            }
        }
        if self
            .last_fetch
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            let api = api.clone();
            if self.job.spawn(move || api.get("/api/tasks")) {
                self.last_fetch = Some(Instant::now());
            }
        }
        let selected = self.selected(cx);
        let state = selected
            .and_then(|row| row["state"].as_str())
            .unwrap_or_default();
        let ready = !self.job.busy();
        for (path, enabled) in [
            (
                ids!(retry_task),
                ready && matches!(state, "failed" | "interrupted"),
            ),
            (
                ids!(remove_task),
                ready && matches!(state, "failed" | "interrupted" | "succeeded"),
            ),
        ] {
            let button = self.root.widget(cx, path);
            button.as_button().set_enabled(cx, enabled);
            if button.disabled(cx) == enabled {
                button.set_disabled(cx, !enabled);
            }
        }
        let detail = selected
            .map(|row| {
                format!(
                    "{} · {} · {}{}",
                    text(row, "kind"),
                    text(row, "target"),
                    text(row, "phase"),
                    row["error"]["code"]
                        .as_str()
                        .map_or_else(String::new, |error| format!(
                            " · {}",
                            error.replace('_', " ")
                        ))
                )
            })
            .unwrap_or_default();
        update_label(cx, &self.root, ids!(task_detail), &detail);
    }

    fn selected(&self, cx: &Cx) -> Option<&Value> {
        self.rows
            .get(self.root.drop_down(cx, ids!(task_pick)).selected_item())
    }

    fn show_rows(&mut self, cx: &mut Cx, data: Value) {
        let rows = data["tasks"].as_array().map_or(&[][..], Vec::as_slice);
        let selected = self.selected(cx).and_then(|row| row["id"].as_str());
        let index = rows
            .iter()
            .position(|row| row["id"].as_str() == selected)
            .unwrap_or_default();
        let old_labels = task_labels(&self.rows);
        let labels = task_labels(rows);
        if old_labels != labels || self.rows.is_empty() {
            let pick = self.root.drop_down(cx, ids!(task_pick));
            pick.set_labels(
                cx,
                if labels.is_empty() {
                    vec!["No tasks".into()]
                } else {
                    labels
                },
            );
            pick.set_selected_item(cx, index);
        }
        self.rows = rows.iter().take(150).cloned().collect();
        update_label(
            cx,
            &self.root,
            ids!(task_summary),
            &format!(
                "{} active · {} total",
                rows.iter()
                    .filter(|row| matches!(text(row, "state"), "running" | "queued"))
                    .count(),
                rows.len()
            ),
        );
    }

    pub fn actions(&mut self, cx: &mut Cx, actions: &Actions, api: &Api) -> bool {
        let root = &self.root;
        if root.button(cx, ids!(service_estop)).pressed(actions) {
            if !self.estop.busy() {
                let pending = api.latch_stop();
                let api = api.clone();
                self.estop.spawn(move || api.stop(pending));
                self.stop_acknowledged = false;
                self.stop_status = Some("Requesting emergency stop…".into());
            }
            return true;
        }
        if api.stopped()
            && self.stop_acknowledged
            && root
                .button(cx, ids!(enable_service_controls))
                .clicked(actions)
        {
            api.enable_controls();
            self.stop_status = None;
            self.stop_acknowledged = false;
            return true;
        }
        if self.show_tasks_button && root.button(cx, ids!(toggle_tasks)).clicked(actions) {
            self.open = !self.open;
            root.widget(cx, ids!(task_drawer))
                .set_visible(cx, self.open);
            return true;
        }
        if !self.open {
            return false;
        }
        if root
            .drop_down(cx, ids!(task_pick))
            .selected(actions)
            .is_some()
        {
            return true;
        }
        if root.button(cx, ids!(refresh_tasks)).clicked(actions) {
            self.last_fetch = None;
            return true;
        }
        let Some(row) = self.selected(cx) else {
            return false;
        };
        let state = text(row, "state");
        let retry = root.button(cx, ids!(retry_task)).clicked(actions)
            && matches!(state, "failed" | "interrupted");
        let remove = root.button(cx, ids!(remove_task)).clicked(actions)
            && matches!(state, "failed" | "interrupted" | "succeeded");
        if !retry && !remove {
            return false;
        }
        let path = format!("/api/tasks/{}", segment(text(row, "id")));
        let api = api.clone();
        self.job.spawn(move || {
            if remove {
                return api.delete(&path, &[]);
            }
            api.post::<Value>(&format!("{path}/retry"), &[], None)?;
            api.get("/api/tasks")
        })
    }
}

fn text<'a>(task: &'a Value, key: &str) -> &'a str {
    task[key].as_str().unwrap_or("—")
}

fn task_labels(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .take(150)
        .map(|row| {
            format!(
                "{} · {} · {}",
                text(row, "kind"),
                text(row, "target"),
                text(row, "state")
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    #[test]
    fn service_estop_posts_on_press_even_with_a_background_request() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut line = String::new();
            let mut read = BufReader::new(&mut socket);
            read.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "POST /api/estop HTTP/1.1");
            loop {
                line.clear();
                if read.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        });
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let root = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            dorobot_plugin_dviz::DvizPlugin.register(vm);
            script_mod(vm);
            let value = script_eval!(vm, {mod.widgets.SlamServiceTasks{}});
            WidgetRef::script_from_value(vm, value)
        });
        let mut tasks = ServiceTasks::new(root.clone());
        tasks.job.spawn(|| Ok(Value::Null));
        tasks.sync(&mut cx, Some(&api));
        let button = root.button(&cx, ids!(service_estop));
        assert!(!button.is_empty());
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                button.widget_uid(),
                ButtonAction::Pressed(KeyModifiers::default()),
            )
        });
        assert!(tasks.actions(&mut cx, &actions, &api));
        server.join().unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        while tasks.estop.busy() && Instant::now() < until {
            tasks.sync(&mut cx, Some(&api));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            tasks.stop_status.as_deref(),
            Some("Emergency stop accepted")
        );
    }
}
