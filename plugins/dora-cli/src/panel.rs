//! Read-only component debug panel backed by the `dora` CLI.
//!
//! Layout: CLI/coordinator header, topic list + one stream output in the
//! middle, node/param inspection on the right. Every action maps to a
//! read-only CLI command from [`crate::cli`]; the panel never starts, stops or
//! mutates a dataflow.
//!
//! Streams are polled instead of pushed: [`StreamSession`] owns the child and a
//! bounded ring, and `sync` copies only when the ring's revision changes. A
//! second stream cancels the first before spawning.

use std::{collections::VecDeque, path::PathBuf};

use dorobot_studio_core::{
    api::Backend,
    ui::frame::{self, Themed},
};
use dorobot_studio_plugin::*;

use crate::cli::{
    parse_ids, CliCommand, CliOutput, CliResult, CliWorker, DoraCli, IdKind, StreamSession,
    StreamStats, DEFAULT_RING_LINES, ECHO_DURATION_SECONDS, HZ_DURATION_SECONDS,
};

/// Rows rendered per page. The DSL uses fixed child widgets, so instead of a
/// virtualised list the panel pages through the ids eight at a time and shows
/// the hidden count / page indicator.
const SLOTS: usize = 8;
/// A Label with thousands of stream lines is unusable; the ring keeps 5 000,
/// the panel renders the newest 400.
const DISPLAY_LINES: usize = 400;
const MAX_LINE_CHARS: usize = 600;
const DETAIL_CHARS: usize = 1_500;
const HISTORY_LINES: usize = 20;
const HISTORY_SHOWN: usize = 4;

fn topic_slot_ids() -> [&'static [LiveId]; SLOTS] {
    [
        ids!(topic_0),
        ids!(topic_1),
        ids!(topic_2),
        ids!(topic_3),
        ids!(topic_4),
        ids!(topic_5),
        ids!(topic_6),
        ids!(topic_7),
    ]
}

fn node_slot_ids() -> [&'static [LiveId]; SLOTS] {
    [
        ids!(node_0),
        ids!(node_1),
        ids!(node_2),
        ids!(node_3),
        ids!(node_4),
        ids!(node_5),
        ids!(node_6),
        ids!(node_7),
    ]
}

fn param_slot_ids() -> [&'static [LiveId]; SLOTS] {
    [
        ids!(param_0),
        ids!(param_1),
        ids!(param_2),
        ids!(param_3),
        ids!(param_4),
        ids!(param_5),
        ids!(param_6),
        ids!(param_7),
    ]
}

#[derive(Clone, Copy)]
enum StreamKind {
    Echo,
    Hz,
}

impl StreamKind {
    fn label(self) -> &'static str {
        match self {
            Self::Echo => "echo",
            Self::Hz => "hz",
        }
    }
}

pub(crate) struct DoraCliPanel {
    root: WidgetRef,
    cli: Option<DoraCli>,
    /// Test/host override for executable discovery. `None` resolves from
    /// `DOROBOT_DORA_BIN`/`PATH` on connect.
    program_override: Option<PathBuf>,
    /// Serial background runner; one-shot commands never run on the UI thread.
    worker: Option<CliWorker>,
    /// Commands submitted and not yet answered, used to coalesce repeated
    /// Refresh clicks while a coordinator is slow or hung.
    pending: Vec<CliCommand>,
    cli_path: String,
    version: String,
    coordinator: String,
    topics: Vec<String>,
    topic_status: String,
    selected_topic: Option<String>,
    topic_page: usize,
    nodes: Vec<String>,
    node_status: String,
    node_info: String,
    selected_node: Option<String>,
    node_page: usize,
    params: Vec<String>,
    param_status: String,
    param_value: String,
    selected_param: Option<String>,
    param_page: usize,
    stream: Option<StreamSession>,
    stream_running: bool,
    stream_exit_reported: bool,
    stream_revision: u64,
    stream_stats: StreamStats,
    stream_tail: Vec<String>,
    stream_note: String,
    history: VecDeque<String>,
    notice: String,
    light: Option<(f64, u64)>,
    connected: bool,
    dirty: bool,
}

impl DoraCliPanel {
    fn template(vm: &mut ScriptVm) -> ScriptValue {
        script_eval!(vm, {
            use mod.prelude.widgets.*
            use mod.widgets.*

            View{width: Fill height: Fill flow: Down padding: 12.0 spacing: 8.0
                View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                    Label{text: "Component debug"
                        draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
                    cli_meta := Label{width: Fill max_lines: 2 text: ""
                        draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                    cli_refresh := mod.widgets.ux.ToolButton{text: "Reconnect CLI"}
                }
                View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}
                    coord_meta := Label{width: Fill max_lines: 3 text: ""
                        draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                    coord_refresh := mod.widgets.ux.ToolButton{text: "Refresh coordinator"}
                }
                View{width: Fill height: Fill flow: Right spacing: 8.0
                    topics_card := mod.widgets.ux.Card{width: 300 height: Fill flow: Down
                        padding: 10.0 spacing: 4.0
                        View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}
                            Label{text: "Topics"
                                draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                            topic_refresh := mod.widgets.ux.ToolButton{text: "Refresh"}
                        }
                        ScrollYView{width: Fill height: Fill flow: Down spacing: 2.0
                            topic_0 := mod.widgets.ux.QuietButton{width: Fill height: 30 min_height: 30 text: ""}
                            topic_1 := mod.widgets.ux.QuietButton{width: Fill height: 30 min_height: 30 text: ""}
                            topic_2 := mod.widgets.ux.QuietButton{width: Fill height: 30 min_height: 30 text: ""}
                            topic_3 := mod.widgets.ux.QuietButton{width: Fill height: 30 min_height: 30 text: ""}
                            topic_4 := mod.widgets.ux.QuietButton{width: Fill height: 30 min_height: 30 text: ""}
                            topic_5 := mod.widgets.ux.QuietButton{width: Fill height: 30 min_height: 30 text: ""}
                            topic_6 := mod.widgets.ux.QuietButton{width: Fill height: 30 min_height: 30 text: ""}
                            topic_7 := mod.widgets.ux.QuietButton{width: Fill height: 30 min_height: 30 text: ""}
                        }
                        View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}
                            topic_prev := mod.widgets.ux.ToolButton{text: "Prev"}
                            topic_page_label := Label{text: "" draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                            topic_next := mod.widgets.ux.ToolButton{text: "Next"}
                        }
                        topic_status := Label{width: Fill max_lines: 4 text: ""
                            draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                    }
                    output_card := mod.widgets.ux.Card{width: Fill height: Fill flow: Down
                        padding: 10.0 spacing: 4.0
                        stream_head := Label{width: Fill max_lines: 1 text: "No stream"
                            draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                        ScrollYView{width: Fill height: Fill flow: Down
                            stream_view := Label{width: Fill max_lines: 0 text: ""}
                        }
                        stream_status := Label{width: Fill max_lines: 3 text: ""
                            draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                        View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}
                            echo := mod.widgets.ux.ToolButton{text: "Echo"}
                            hz := mod.widgets.ux.ToolButton{text: "Hz (60 s)"}
                            stream_stop := mod.widgets.ux.ToolButton{text: "Stop"}
                        }
                    }
                    side := View{width: 340 height: Fill flow: Down spacing: 8.0
                        nodes_card := mod.widgets.ux.Card{width: Fill height: Fill flow: Down
                            padding: 10.0 spacing: 4.0
                            View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}
                                Label{text: "Nodes"
                                    draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                                node_refresh := mod.widgets.ux.ToolButton{text: "Refresh"}
                            }
                            ScrollYView{width: Fill height: Fill flow: Down spacing: 2.0
                                node_0 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                node_1 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                node_2 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                node_3 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                node_4 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                node_5 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                node_6 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                node_7 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                            }
                            View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}
                                node_prev := mod.widgets.ux.ToolButton{text: "Prev"}
                                node_page_label := Label{text: "" draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                                node_next := mod.widgets.ux.ToolButton{text: "Next"}
                            }
                            node_status := Label{width: Fill max_lines: 2 text: ""
                                draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                            node_info := Label{width: Fill max_lines: 8 text: ""
                                draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                        }
                        params_card := mod.widgets.ux.Card{width: Fill height: Fill flow: Down
                            padding: 10.0 spacing: 4.0
                            View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}
                                Label{text: "Params"
                                    draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                                param_refresh := mod.widgets.ux.ToolButton{text: "Refresh"}
                            }
                            ScrollYView{width: Fill height: Fill flow: Down spacing: 2.0
                                param_0 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                param_1 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                param_2 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                param_3 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                param_4 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                param_5 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                param_6 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                                param_7 := mod.widgets.ux.QuietButton{width: Fill height: 28 min_height: 28 text: ""}
                            }
                            View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}
                                param_prev := mod.widgets.ux.ToolButton{text: "Prev"}
                                param_page_label := Label{text: "" draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                                param_next := mod.widgets.ux.ToolButton{text: "Next"}
                            }
                            param_status := Label{width: Fill max_lines: 2 text: ""
                                draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                            param_value := Label{width: Fill max_lines: 6 text: ""
                                draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                        }
                    }
                }
                cmd_log := Label{width: Fill max_lines: 4 text: ""
                    draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
                notice := Label{width: Fill max_lines: 2 text: ""
                    draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
            }
        })
    }

    pub(crate) fn create(vm: &mut ScriptVm, program_override: Option<PathBuf>) -> Self {
        let value = Self::template(vm);
        Self {
            root: WidgetRef::script_from_value(vm, value),
            cli: None,
            program_override,
            worker: None,
            pending: Vec::new(),
            cli_path: "CLI: resolving…".to_owned(),
            version: String::new(),
            coordinator: "Coordinator: checking…".to_owned(),
            topics: Vec::new(),
            topic_status: String::new(),
            selected_topic: None,
            topic_page: 0,
            nodes: Vec::new(),
            node_status: String::new(),
            node_info: String::new(),
            selected_node: None,
            node_page: 0,
            params: Vec::new(),
            param_status: String::new(),
            param_value: String::new(),
            selected_param: None,
            param_page: 0,
            stream: None,
            stream_running: false,
            stream_exit_reported: true,
            stream_revision: 0,
            stream_stats: StreamStats::default(),
            stream_tail: Vec::new(),
            stream_note: String::new(),
            history: VecDeque::new(),
            notice: String::new(),
            light: None,
            connected: false,
            dirty: true,
        }
    }

    fn connect(&mut self, _cx: &mut Cx) {
        // Drop the old worker first: its results can no longer be applied, and
        // a reconnect must not reuse a queue that may still hold commands.
        self.worker = None;
        self.pending.clear();
        self.cli = None;
        self.version.clear();
        self.cli_path = "CLI: resolving…".to_owned();
        self.coordinator = "Coordinator: checking…".to_owned();
        self.reset_lists();
        let discovered = match &self.program_override {
            Some(program) => Ok(DoraCli::with_program(program.clone())),
            None => DoraCli::discover(),
        };
        match discovered {
            Ok(cli) => {
                self.cli_path = format!("CLI: {}", cli.program().display());
                self.version = "version: loading…".to_owned();
                self.worker = Some(CliWorker::new(cli.clone()));
                self.submit(CliCommand::Version);
                self.submit(CliCommand::List);
                self.cli = Some(cli);
            }
            Err(error) => {
                self.cli_path = format!("CLI: not found ({error})");
                self.version = "Set DOROBOT_DORA_BIN or put dora-cli on PATH.".to_owned();
                self.coordinator = "Coordinator: unknown — no dora CLI to query.".to_owned();
                self.topic_status = "No CLI, so no topics.".to_owned();
                self.node_status = "No CLI, so no nodes.".to_owned();
                self.param_status = "No CLI, so no params.".to_owned();
            }
        }
        self.dirty = true;
    }

    fn reset_lists(&mut self) {
        self.topics.clear();
        self.selected_topic = None;
        self.topic_page = 0;
        self.topic_status.clear();
        self.nodes.clear();
        self.selected_node = None;
        self.node_page = 0;
        self.node_status.clear();
        self.node_info.clear();
        self.params.clear();
        self.selected_param = None;
        self.param_page = 0;
        self.param_status.clear();
        self.param_value.clear();
    }

    fn submit(&mut self, command: CliCommand) {
        if self.pending.contains(&command) {
            return;
        }
        let submitted = self
            .worker
            .as_mut()
            .is_some_and(|worker| worker.submit(command.clone()));
        if submitted {
            self.pending.push(command);
        } else {
            self.notice = "CLI worker stopped; click Reconnect CLI.".to_owned();
        }
        self.dirty = true;
    }

    fn poll_cli(&mut self, cx: &mut Cx) {
        let mut results = Vec::new();
        if let Some(worker) = self.worker.as_mut() {
            while let Some(result) = worker.try_recv() {
                results.push(result);
            }
        }
        for result in results {
            if let Some(index) = self.pending.iter().position(|item| item == &result.command) {
                self.pending.remove(index);
            }
            self.apply_result(cx, result);
        }
    }

    fn apply_result(&mut self, _cx: &mut Cx, result: CliResult) {
        let CliResult { command, output } = result;
        match output {
            Ok(output) => {
                self.record(&output);
                match command {
                    CliCommand::Version => self.apply_version(&output),
                    CliCommand::List => self.apply_list(&output),
                    CliCommand::TopicList => self.apply_topic_list(&output),
                    CliCommand::NodeList => self.apply_node_list(&output),
                    CliCommand::NodeInfo(node) => self.apply_node_info(&node, &output),
                    CliCommand::ParamList(node) => self.apply_param_list(&node, &output),
                    CliCommand::ParamGet(node, key) => self.apply_param_get(&node, &key, &output),
                }
            }
            Err(error) => {
                self.push_history(format!("{} failed to start: {error}", command.label()));
                match command {
                    CliCommand::Version => self.version = format!("version: failed: {error}"),
                    CliCommand::List => {
                        self.coordinator =
                            format!("Coordinator: `dora list` could not start: {error}");
                        self.clear_topics_and_nodes_after_list_failure();
                    }
                    CliCommand::TopicList => {
                        self.topics.clear();
                        self.selected_topic = None;
                        self.topic_page = 0;
                        self.topic_status = format!("topic list failed to start: {error}");
                    }
                    CliCommand::NodeList => {
                        self.clear_node_selection();
                        self.node_status = format!("node list failed to start: {error}");
                    }
                    CliCommand::NodeInfo(node) => {
                        if self.selected_node.as_deref() == Some(node.as_str()) {
                            self.node_status = format!("node info {node} failed to start: {error}");
                            self.node_info.clear();
                        }
                    }
                    CliCommand::ParamList(node) => {
                        if self.selected_node.as_deref() == Some(node.as_str()) {
                            self.clear_params();
                            self.param_status =
                                format!("param list {node} failed to start: {error}");
                        }
                    }
                    CliCommand::ParamGet(node, key) => {
                        if self.param_selection(&node, &key) {
                            self.param_status =
                                format!("param get {node} {key} failed to start: {error}");
                            self.param_value.clear();
                        }
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn apply_version(&mut self, output: &CliOutput) {
        let line = output
            .stdout
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("<no version output>");
        self.version = if output.success() {
            format!("version: {line}")
        } else {
            format!("version: {} · {line}", outcome_label(output))
        };
    }

    fn apply_list(&mut self, output: &CliOutput) {
        if output.success() {
            let body = output.stdout.trim();
            self.coordinator = if body.is_empty() {
                "Coordinator: running · no dataflows listed. Launch the graph with `dora start <dataflow>.yaml`."
                    .to_owned()
            } else {
                format!("Coordinator: running\n{}", clip(body, 600))
            };
            self.notice.clear();
            self.request_topics();
            self.request_nodes();
        } else {
            let reason = output
                .first_error_line()
                .unwrap_or("no output from the CLI");
            self.coordinator = format!(
                "Coordinator: not reachable — start it with `dora up`, then `dora start <dataflow>.yaml`.\n{reason}"
            );
            self.clear_topics_and_nodes_after_list_failure();
            self.notice.clear();
        }
    }

    fn clear_topics_and_nodes_after_list_failure(&mut self) {
        self.topics.clear();
        self.selected_topic = None;
        self.topic_page = 0;
        self.topic_status = "Coordinator not running; topic list is unavailable.".to_owned();
        self.clear_node_selection();
        self.node_status = "Coordinator not running; node list is unavailable.".to_owned();
        self.param_status = "Select a node once the coordinator is running.".to_owned();
    }

    fn clear_node_selection(&mut self) {
        self.nodes.clear();
        self.selected_node = None;
        self.node_page = 0;
        self.node_info.clear();
        self.clear_params();
    }

    fn clear_params(&mut self) {
        self.params.clear();
        self.selected_param = None;
        self.param_page = 0;
        self.param_value.clear();
    }

    fn request_topics(&mut self) {
        self.topic_status = "Loading topics…".to_owned();
        self.submit(CliCommand::TopicList);
    }

    fn request_nodes(&mut self) {
        self.node_status = "Loading nodes…".to_owned();
        self.submit(CliCommand::NodeList);
    }

    fn refresh_coordinator(&mut self, _cx: &mut Cx) {
        if self.cli.is_none() {
            self.coordinator = "Coordinator: unknown — no dora CLI to query.".to_owned();
            self.dirty = true;
            return;
        }
        self.coordinator = "Coordinator: checking…".to_owned();
        self.submit(CliCommand::List);
        self.dirty = true;
    }

    fn refresh_topics(&mut self, _cx: &mut Cx, announce: bool) {
        if self.cli.is_none() {
            self.topic_status = "Resolve the dora CLI first.".to_owned();
            if announce {
                self.notice = self.topic_status.clone();
            }
            self.dirty = true;
            return;
        }
        self.topic_status = "Loading topics…".to_owned();
        self.submit(CliCommand::TopicList);
        if announce {
            self.notice = "Loading topics…".to_owned();
        }
        self.dirty = true;
    }

    fn refresh_nodes(&mut self, _cx: &mut Cx, announce: bool) {
        if self.cli.is_none() {
            self.node_status = "Resolve the dora CLI first.".to_owned();
            if announce {
                self.notice = self.node_status.clone();
            }
            self.dirty = true;
            return;
        }
        self.node_status = "Loading nodes…".to_owned();
        self.submit(CliCommand::NodeList);
        if announce {
            self.notice = "Loading nodes…".to_owned();
        }
        self.dirty = true;
    }

    fn select_node(&mut self, name: String) {
        self.selected_node = Some(name.clone());
        self.clear_params();
        self.request_node_detail(name);
        self.dirty = true;
    }

    fn request_node_detail(&mut self, node: String) {
        self.node_status = format!("Loading node info for {node}…");
        self.param_status = format!("Loading params for {node}…");
        self.submit(CliCommand::NodeInfo(node.clone()));
        self.submit(CliCommand::ParamList(node));
    }

    fn refresh_params(&mut self, _cx: &mut Cx, announce: bool) {
        let Some(node) = self.selected_node.clone() else {
            self.clear_params();
            self.param_status =
                "Select a node first; `dora param list <NODE>` takes the node positionally."
                    .to_owned();
            if announce {
                self.notice = self.param_status.clone();
            }
            self.dirty = true;
            return;
        };
        if self.cli.is_none() {
            self.param_status = "Resolve the dora CLI first.".to_owned();
            self.dirty = true;
            return;
        }
        self.param_status = format!("Loading params for {node}…");
        self.submit(CliCommand::ParamList(node.clone()));
        if announce {
            self.notice = format!("Loading params for {node}…");
        }
        self.dirty = true;
    }

    fn select_param(&mut self, key: String) {
        let Some(node) = self.selected_node.clone() else {
            self.param_value = "Select a node first.".to_owned();
            self.dirty = true;
            return;
        };
        self.selected_param = Some(key.clone());
        self.param_status = format!("Loading param get {node} {key}…");
        self.param_value = "Loading…".to_owned();
        self.submit(CliCommand::ParamGet(node, key));
        self.dirty = true;
    }

    fn param_selection(&self, node: &str, key: &str) -> bool {
        self.selected_node.as_deref() == Some(node) && self.selected_param.as_deref() == Some(key)
    }

    fn apply_topic_list(&mut self, output: &CliOutput) {
        if output.success() {
            self.topics = parse_ids(&output.stdout, IdKind::Topic);
            if let Some(selected) = self.selected_topic.clone() {
                match self.topics.iter().position(|topic| topic == &selected) {
                    Some(index) => self.topic_page = index / SLOTS,
                    None => self.selected_topic = None,
                }
            }
            self.topic_page = clamp_page(self.topic_page, self.topics.len());
            self.topic_status = if self.topics.is_empty() {
                let raw = output.stdout.trim();
                if raw.is_empty() {
                    "No topics. Start a dataflow on the coordinator with debug inspection enabled."
                        .to_owned()
                } else {
                    format!("No topic ids parsed; raw output:\n{}", clip(raw, 300))
                }
            } else {
                page_status("topic", self.topics.len(), self.topic_page)
            };
        } else {
            self.topics.clear();
            self.selected_topic = None;
            self.topic_page = 0;
            self.topic_status = format!("topic list failed: {}", error_detail(output));
        }
    }

    fn apply_node_list(&mut self, output: &CliOutput) {
        if output.success() {
            self.nodes = parse_ids(&output.stdout, IdKind::Node);
            let selected = self.selected_node.clone();
            if let Some(node) = selected {
                match self.nodes.iter().position(|item| item == &node) {
                    Some(index) => {
                        self.node_page = index / SLOTS;
                        // A restart can change params; refresh the detail of the
                        // still-selected node instead of leaving stale values.
                        self.request_node_detail(node);
                    }
                    None => {
                        self.selected_node = None;
                        self.clear_params();
                        self.param_status =
                            "Select a node once the coordinator is running.".to_owned();
                    }
                }
            }
            self.node_page = clamp_page(self.node_page, self.nodes.len());
            self.node_status = if self.nodes.is_empty() {
                let raw = output.stdout.trim();
                if raw.is_empty() {
                    "No nodes. Start a dataflow with `dora start` on the coordinator.".to_owned()
                } else {
                    format!("No node ids parsed; raw output:\n{}", clip(raw, 300))
                }
            } else {
                page_status("node", self.nodes.len(), self.node_page)
            };
        } else {
            self.clear_node_selection();
            self.node_status = format!("node list failed: {}", error_detail(output));
            self.param_status = "Select a node once the coordinator is running.".to_owned();
        }
    }

    fn apply_node_info(&mut self, node: &str, output: &CliOutput) {
        if self.selected_node.as_deref() != Some(node) {
            return;
        }
        self.node_status = format!("node info {node} · {}", outcome_label(output));
        self.node_info = detail(output);
    }

    fn apply_param_list(&mut self, node: &str, output: &CliOutput) {
        if self.selected_node.as_deref() != Some(node) {
            return;
        }
        if output.success() {
            self.params = parse_ids(&output.stdout, IdKind::Param);
            if let Some(selected) = self.selected_param.clone() {
                match self.params.iter().position(|key| key == &selected) {
                    Some(index) => self.param_page = index / SLOTS,
                    None => self.selected_param = None,
                }
            }
            self.param_page = clamp_page(self.param_page, self.params.len());
            self.param_status = if self.params.is_empty() {
                format!(
                    "No params parsed for {node}; raw output:\n{}",
                    clip(output.stdout.trim(), 300)
                )
            } else {
                format!(
                    "{} on {node}",
                    page_status("param", self.params.len(), self.param_page)
                )
            };
        } else {
            self.clear_params();
            self.param_status = format!("param list {node} failed: {}", error_detail(output));
        }
    }

    fn apply_param_get(&mut self, node: &str, key: &str, output: &CliOutput) {
        if !self.param_selection(node, key) {
            return;
        }
        self.param_status = format!("param get {node} {key} · {}", outcome_label(output));
        self.param_value = detail(output);
    }

    fn page_param_status(&self) -> String {
        match &self.selected_node {
            Some(node) => format!(
                "{} on {node}",
                page_status("param", self.params.len(), self.param_page)
            ),
            None => "Select a node first.".to_owned(),
        }
    }

    fn start_stream(&mut self, kind: StreamKind, backend: &dyn Backend) {
        // An extra debug subscriber adds coordinator/Zenoh load while a take is
        // being written. Refuse instead of risking dropped or delayed frames.
        if backend.record().recording || backend.record().busy {
            self.notice = format!(
                "A recording is active; stop it before starting {} to avoid loading the recording dataflow.",
                kind.label()
            );
            self.dirty = true;
            return;
        }
        let Some(cli) = self.cli.clone() else {
            self.notice = "Resolve the dora CLI first.".to_owned();
            self.dirty = true;
            return;
        };
        let Some(topic) = self.selected_topic.clone() else {
            self.notice = format!(
                "Select a topic before starting {}.\nIf the list is empty, start the graph on the coordinator: `dora up` then `dora start <dataflow>.yaml`. A `dora run` graph uses an isolated coordinator and cannot be watched here.",
                kind.label()
            );
            self.dirty = true;
            return;
        };
        let args = match kind {
            StreamKind::Echo => DoraCli::topic_echo_args(&topic),
            StreamKind::Hz => DoraCli::topic_hz_args(&topic),
        };
        // One stream at a time: drop the previous child before spawning.
        self.cancel_stream();
        match cli.start_stream(&args, DEFAULT_RING_LINES) {
            Ok(session) => {
                self.push_history(format!("$ dora {}  →  started", args.join(" ")));
                self.stream_note = session.command_line();
                self.stream = Some(session);
                self.stream_running = true;
                self.stream_exit_reported = false;
                self.stream_revision = 0;
                self.stream_stats = StreamStats::default();
                self.stream_tail.clear();
                self.notice = match kind {
                    StreamKind::Echo => format!(
                        "Echo streaming for up to {ECHO_DURATION_SECONDS} s. Starting another stream or Stop cancels it earlier."
                    ),
                    StreamKind::Hz => format!(
                        "Hz runs for {HZ_DURATION_SECONDS} s in non-TTY mode, then prints final stats. Use Stop to cancel earlier."
                    ),
                };
            }
            Err(error) => {
                self.notice = format!("Cannot start {}: {error}", kind.label());
            }
        }
        self.dirty = true;
    }

    fn cancel_stream(&mut self) {
        if let Some(mut session) = self.stream.take() {
            // `is_running` reaps an already-exited child; only a live child is
            // killed by the session's Drop.
            let was_running = session.is_running();
            drop(session);
            self.stream_running = false;
            if was_running {
                self.push_history("stream stopped (CLI child killed)".to_owned());
                self.notice = "Stream stopped; the CLI child was killed.".to_owned();
            } else {
                self.push_history("stream output cleared".to_owned());
                self.notice = "Stream output cleared.".to_owned();
            }
            self.dirty = true;
        }
    }

    fn poll_stream(&mut self) {
        let Some(session) = self.stream.as_mut() else {
            return;
        };
        let stats = session.stats();
        let mut reaped = None;
        if stats.revision != self.stream_revision {
            self.stream_revision = stats.revision;
            self.stream_stats = stats;
            // Clip inside the ring lock: the raw lines can be 8 KiB each, and
            // cloning 400 full payloads per refresh would churn megabytes.
            self.stream_tail = session.tail_clipped(DISPLAY_LINES, MAX_LINE_CHARS);
            self.dirty = true;
        }
        let running = session.is_running();
        if self.stream_running != running {
            self.stream_running = running;
            self.dirty = true;
        }
        if !running && !self.stream_exit_reported {
            self.stream_exit_reported = true;
            reaped = Some(format!(
                "$ {}  →  {} · {:.1} s",
                session.command_line(),
                match session.exit_code() {
                    Some(0) => "exit 0".to_owned(),
                    Some(code) => format!("exit {code}"),
                    None => "ended without an exit code".to_owned(),
                },
                session.elapsed().as_secs_f64()
            ));
        }
        if let Some(line) = reaped {
            self.push_history(line);
            self.dirty = true;
        }
    }

    fn record(&mut self, output: &CliOutput) {
        self.push_history(output.summary());
    }

    fn push_history(&mut self, line: String) {
        self.history.push_back(line);
        while self.history.len() > HISTORY_LINES {
            self.history.pop_front();
        }
    }

    fn render(&mut self, cx: &mut Cx) {
        let pending = self.worker.as_ref().map_or(0, CliWorker::pending);
        let version = if pending > 0 {
            format!("{} · {pending} command(s) pending…", self.version)
        } else {
            self.version.clone()
        };
        self.root
            .label(cx, ids!(cli_meta))
            .set_text(cx, &format!("{}\n{version}", self.cli_path));
        self.root
            .label(cx, ids!(coord_meta))
            .set_text(cx, &self.coordinator);

        let topic_offset = self.topic_page * SLOTS;
        for (slot, path) in topic_slot_ids().iter().enumerate() {
            let button = self.root.button(cx, *path);
            if let Some(topic) = self.topics.get(topic_offset + slot) {
                button.set_visible(cx, true);
                button.set_text(
                    cx,
                    &format!(
                        "{}{}",
                        if self.selected_topic.as_deref() == Some(topic.as_str()) {
                            "> "
                        } else {
                            "  "
                        },
                        clip(topic, 80)
                    ),
                );
            } else {
                button.set_visible(cx, false);
            }
        }
        self.root
            .label(cx, ids!(topic_status))
            .set_text(cx, &self.topic_status);
        self.root
            .label(cx, ids!(topic_page_label))
            .set_text(cx, &page_label(self.topics.len(), self.topic_page));
        self.root
            .button(cx, ids!(topic_prev))
            .set_enabled(cx, self.topic_page > 0);
        self.root
            .button(cx, ids!(topic_next))
            .set_enabled(cx, self.topic_page + 1 < page_count(self.topics.len()));

        let node_offset = self.node_page * SLOTS;
        for (slot, path) in node_slot_ids().iter().enumerate() {
            let button = self.root.button(cx, *path);
            if let Some(node) = self.nodes.get(node_offset + slot) {
                button.set_visible(cx, true);
                button.set_text(
                    cx,
                    &format!(
                        "{}{}",
                        if self.selected_node.as_deref() == Some(node.as_str()) {
                            "> "
                        } else {
                            "  "
                        },
                        clip(node, 80)
                    ),
                );
            } else {
                button.set_visible(cx, false);
            }
        }
        self.root
            .label(cx, ids!(node_status))
            .set_text(cx, &self.node_status);
        self.root
            .label(cx, ids!(node_info))
            .set_text(cx, &self.node_info);
        self.root
            .label(cx, ids!(node_page_label))
            .set_text(cx, &page_label(self.nodes.len(), self.node_page));
        self.root
            .button(cx, ids!(node_prev))
            .set_enabled(cx, self.node_page > 0);
        self.root
            .button(cx, ids!(node_next))
            .set_enabled(cx, self.node_page + 1 < page_count(self.nodes.len()));

        let param_offset = self.param_page * SLOTS;
        for (slot, path) in param_slot_ids().iter().enumerate() {
            let button = self.root.button(cx, *path);
            if let Some(param) = self.params.get(param_offset + slot) {
                button.set_visible(cx, true);
                button.set_text(
                    cx,
                    &format!(
                        "{}{}",
                        if self.selected_param.as_deref() == Some(param.as_str()) {
                            "> "
                        } else {
                            "  "
                        },
                        clip(param, 80)
                    ),
                );
            } else {
                button.set_visible(cx, false);
            }
        }
        self.root
            .label(cx, ids!(param_status))
            .set_text(cx, &self.param_status);
        self.root
            .label(cx, ids!(param_value))
            .set_text(cx, &self.param_value);
        self.root
            .label(cx, ids!(param_page_label))
            .set_text(cx, &page_label(self.params.len(), self.param_page));
        self.root
            .button(cx, ids!(param_prev))
            .set_enabled(cx, self.param_page > 0);
        self.root
            .button(cx, ids!(param_next))
            .set_enabled(cx, self.param_page + 1 < page_count(self.params.len()));

        self.render_stream(cx);

        let history = self
            .history
            .iter()
            .rev()
            .take(HISTORY_SHOWN)
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        self.root.label(cx, ids!(cmd_log)).set_text(cx, &history);
        self.root.label(cx, ids!(notice)).set_text(cx, &self.notice);

        let has_cli = self.cli.is_some();
        let can_stream = has_cli && self.selected_topic.is_some();
        self.root
            .button(cx, ids!(topic_refresh))
            .set_enabled(cx, has_cli);
        self.root
            .button(cx, ids!(node_refresh))
            .set_enabled(cx, has_cli);
        self.root
            .button(cx, ids!(param_refresh))
            .set_enabled(cx, has_cli);
        self.root.button(cx, ids!(echo)).set_enabled(cx, can_stream);
        self.root.button(cx, ids!(hz)).set_enabled(cx, can_stream);
        self.root
            .button(cx, ids!(stream_stop))
            .set_enabled(cx, self.stream.is_some());
    }

    fn render_stream(&mut self, cx: &mut Cx) {
        let head = match &self.stream {
            Some(_) => format!(
                "{} · {}",
                self.stream_note,
                if self.stream_running {
                    "streaming"
                } else {
                    "stopped"
                }
            ),
            None => "No stream".to_owned(),
        };
        self.root.label(cx, ids!(stream_head)).set_text(cx, &head);

        let body = if !self.stream_tail.is_empty() {
            self.stream_tail.join("\n")
        } else if self.stream.is_some() {
            "Waiting for output…".to_owned()
        } else {
            "No output yet.\nStart the graph on the coordinator: `dora up`, then `dora start <dataflow>.yaml`.\nA graph launched with `dora run` runs in an isolated coordinator and cannot be inspected here."
                .to_owned()
        };
        self.root.label(cx, ids!(stream_view)).set_text(cx, &body);

        let status = if let Some(_session) = &self.stream {
            format!(
                "{} · {} lines total · {} in buffer of {} ({}) · {} older dropped\nShowing the newest {}.",
                if self.stream_running {
                    "running"
                } else {
                    "exited"
                },
                self.stream_stats.total,
                self.stream_stats.len,
                self.stream_stats.capacity,
                human_bytes(self.stream_stats.bytes),
                self.stream_stats.dropped,
                self.stream_tail.len()
            )
        } else {
            "Read-only: Echo and Hz only. No `param set`, `topic pub` or `node restart`.".to_owned()
        };
        self.root
            .label(cx, ids!(stream_status))
            .set_text(cx, &status);
    }
}

impl PluginPanel for DoraCliPanel {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }

    fn reapply_source(&self, vm: &mut ScriptVm) -> Option<ScriptValue> {
        Some(Self::template(vm))
    }

    fn sync(&mut self, cx: &mut Cx, _context: &PanelContext<'_>) {
        let light = frame::light_mode();
        let style = (light, cx.reload_generation);
        if self.light != Some(style) {
            frame::apply_light(
                cx,
                &self.root,
                &[
                    (ids!(topics_card), Themed::Bg),
                    (ids!(output_card), Themed::Bg),
                    (ids!(nodes_card), Themed::Bg),
                    (ids!(params_card), Themed::Bg),
                    (ids!(cli_refresh), Themed::Both),
                    (ids!(coord_refresh), Themed::Both),
                    (ids!(topic_refresh), Themed::Both),
                    (ids!(node_refresh), Themed::Both),
                    (ids!(param_refresh), Themed::Both),
                    (ids!(echo), Themed::Both),
                    (ids!(hz), Themed::Both),
                    (ids!(stream_stop), Themed::Both),
                    (ids!(topic_prev), Themed::Both),
                    (ids!(topic_next), Themed::Both),
                    (ids!(node_prev), Themed::Both),
                    (ids!(node_next), Themed::Both),
                    (ids!(param_prev), Themed::Both),
                    (ids!(param_next), Themed::Both),
                ],
                light,
            );
            let rows: Vec<_> = topic_slot_ids().into_iter()
                .chain(node_slot_ids())
                .chain(param_slot_ids())
                .map(|path| (path, Themed::Both))
                .collect();
            frame::apply_light(cx, &self.root, &rows, light);
            self.light = Some(style);
            self.dirty = true;
        }
        if !self.connected {
            self.connected = true;
            self.connect(cx);
        }
        // Background CLI results are drained here, once per frame. No command
        // in this panel blocks the UI thread.
        self.poll_cli(cx);
        self.poll_stream();
        if self.dirty {
            self.dirty = false;
            self.render(cx);
        }
    }

    fn handle_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
    ) -> bool {
        if self.root.button(cx, ids!(cli_refresh)).clicked(actions) {
            self.connect(cx);
            self.dirty = true;
            return true;
        }
        if self.root.button(cx, ids!(coord_refresh)).clicked(actions) {
            self.refresh_coordinator(cx);
            return true;
        }
        if self.root.button(cx, ids!(topic_refresh)).clicked(actions) {
            self.refresh_topics(cx, true);
            return true;
        }
        if self.root.button(cx, ids!(node_refresh)).clicked(actions) {
            self.refresh_nodes(cx, true);
            return true;
        }
        if self.root.button(cx, ids!(param_refresh)).clicked(actions) {
            self.refresh_params(cx, true);
            return true;
        }
        if self.root.button(cx, ids!(topic_prev)).clicked(actions) {
            self.topic_page = self.topic_page.saturating_sub(1);
            self.topic_status = page_status("topic", self.topics.len(), self.topic_page);
            self.dirty = true;
            return true;
        }
        if self.root.button(cx, ids!(topic_next)).clicked(actions) {
            if self.topic_page + 1 < page_count(self.topics.len()) {
                self.topic_page += 1;
                self.topic_status = page_status("topic", self.topics.len(), self.topic_page);
            }
            self.dirty = true;
            return true;
        }
        if self.root.button(cx, ids!(node_prev)).clicked(actions) {
            self.node_page = self.node_page.saturating_sub(1);
            self.node_status = page_status("node", self.nodes.len(), self.node_page);
            self.dirty = true;
            return true;
        }
        if self.root.button(cx, ids!(node_next)).clicked(actions) {
            if self.node_page + 1 < page_count(self.nodes.len()) {
                self.node_page += 1;
                self.node_status = page_status("node", self.nodes.len(), self.node_page);
            }
            self.dirty = true;
            return true;
        }
        if self.root.button(cx, ids!(param_prev)).clicked(actions) {
            self.param_page = self.param_page.saturating_sub(1);
            self.param_status = self.page_param_status();
            self.dirty = true;
            return true;
        }
        if self.root.button(cx, ids!(param_next)).clicked(actions) {
            if self.param_page + 1 < page_count(self.params.len()) {
                self.param_page += 1;
                self.param_status = self.page_param_status();
            }
            self.dirty = true;
            return true;
        }
        if self.root.button(cx, ids!(echo)).clicked(actions) {
            self.start_stream(StreamKind::Echo, backend);
            return true;
        }
        if self.root.button(cx, ids!(hz)).clicked(actions) {
            self.start_stream(StreamKind::Hz, backend);
            return true;
        }
        if self.root.button(cx, ids!(stream_stop)).clicked(actions) {
            self.cancel_stream();
            return true;
        }
        let topic_offset = self.topic_page * SLOTS;
        for (slot, path) in topic_slot_ids().iter().enumerate() {
            if self.root.button(cx, *path).clicked(actions) {
                if let Some(topic) = self.topics.get(topic_offset + slot).cloned() {
                    self.selected_topic = Some(topic.clone());
                    self.notice = format!("Topic {topic} selected; choose Echo or Hz.");
                }
                self.dirty = true;
                return true;
            }
        }
        let node_offset = self.node_page * SLOTS;
        for (slot, path) in node_slot_ids().iter().enumerate() {
            if self.root.button(cx, *path).clicked(actions) {
                if let Some(node) = self.nodes.get(node_offset + slot).cloned() {
                    self.select_node(node);
                }
                return true;
            }
        }
        let param_offset = self.param_page * SLOTS;
        for (slot, path) in param_slot_ids().iter().enumerate() {
            if self.root.button(cx, *path).clicked(actions) {
                if let Some(key) = self.params.get(param_offset + slot).cloned() {
                    self.select_param(key);
                }
                return true;
            }
        }
        false
    }

    fn on_disable(&mut self, _cx: &mut Cx) {
        // Dropping the session kills the CLI child and its process group.
        self.cancel_stream();
    }
}

impl Drop for DoraCliPanel {
    fn drop(&mut self) {
        // Cover unmount/replace paths that never call `on_disable`. Host
        // shutdown also calls `shutdown_streams` because `process::exit` skips
        // destructors.
        if let Some(session) = self.stream.take() {
            drop(session);
        }
    }
}

fn human_bytes(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn page_count(len: usize) -> usize {
    (len + SLOTS - 1) / SLOTS
}

fn clamp_page(page: usize, len: usize) -> usize {
    let pages = page_count(len);
    if pages == 0 {
        0
    } else {
        page.min(pages - 1)
    }
}

/// "23 topic(s) · page 2/3 · showing 9-16" — the hidden count the review asked
/// for, without a virtualised list widget.
fn page_status(noun: &str, len: usize, page: usize) -> String {
    let pages = page_count(len);
    if pages <= 1 {
        return format!("{len} {noun}(s)");
    }
    let start = page * SLOTS + 1;
    let end = ((page + 1) * SLOTS).min(len);
    format!(
        "{len} {noun}(s) · page {}/{pages} · showing {start}-{end}",
        page + 1
    )
}

fn page_label(len: usize, page: usize) -> String {
    let pages = page_count(len);
    if pages <= 1 {
        String::new()
    } else {
        format!("{}/{}", page + 1, pages)
    }
}

fn outcome_label(output: &CliOutput) -> String {
    if output.timed_out {
        "timed out".to_owned()
    } else {
        match output.status {
            Some(0) => "exit 0".to_owned(),
            Some(code) => format!("exit {code}"),
            None => "no exit status".to_owned(),
        }
    }
}

fn error_detail(output: &CliOutput) -> String {
    let text = if output.stderr.trim().is_empty() {
        output.stdout.trim()
    } else {
        output.stderr.trim()
    };
    if text.is_empty() {
        outcome_label(output)
    } else {
        clip(text, 600)
    }
}

fn detail(output: &CliOutput) -> String {
    if output.timed_out {
        return format!(
            "Timed out. Partial output:\n{}",
            clip(output.body().trim(), DETAIL_CHARS)
        );
    }
    let body = output.body();
    let body = body.trim();
    if body.is_empty() {
        format!("{} · no output", outcome_label(output))
    } else if output.success() {
        clip(body, DETAIL_CHARS)
    } else {
        format!("{}\n{}", outcome_label(output), clip(body, DETAIL_CHARS))
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut shortened: String = text.chars().take(max_chars).collect();
        shortened.push('…');
        shortened
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name);
        std::fs::read_to_string(path).expect("fixture is readable")
    }

    fn output(stdout: String) -> CliOutput {
        CliOutput {
            program: PathBuf::from("dora"),
            args: Vec::new(),
            status: Some(0),
            stdout,
            stderr: String::new(),
            timed_out: false,
            elapsed: std::time::Duration::from_millis(1),
        }
    }

    #[test]
    fn detail_renders_captured_node_info_and_param_get() {
        let node = detail(&output(fixture("node-info.txt")));
        assert!(node.contains("Node: sender"), "{node}");
        assert!(node.contains("Outputs:"), "{node}");
        assert!(node.contains("message -> counter/message"), "{node}");

        let value = detail(&output(fixture("param-get.txt")));
        assert_eq!(value, "1.5");
    }
}
