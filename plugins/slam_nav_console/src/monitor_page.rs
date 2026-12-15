use crate::mapping_panel::update_label;
use dorobot_plugin_dviz::{nav_status_text, DvizGraphWidgetRefExt, NavScene, SessionSnapshot};
use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;
use dviz_protocol::{GraphEdge, GraphNode, GraphNodeStatus, LogEntry, LogLevel};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const MAX_TOPICS: usize = 64;
const MAX_NODES: usize = 64;
const MAX_LOGS: usize = 40;
const RATE_INTERVAL: Duration = Duration::from_secs(1);
const MAX_RATE_INTERVAL: Duration = Duration::from_secs(4);

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Title = mod.widgets.DvizLabel{padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
    let Text = mod.widgets.DvizLabel{width: Fill padding: 0.0}
    let Meta = Text{draw_text +: {text_style: mod.widgets.ux.TEXT_META{}}}
    let Mono = Text{draw_text +: {text_style: mod.widgets.nx.T_MONO{}}}
    let Column = View{width: Fill height: Fit flow: Down spacing: 6.0}
    let Row = View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}}
    let Card = mod.widgets.ux.Card{width: Fill height: Fit flow: Down padding: 12.0 spacing: 8.0}
    let TopicName = Mono{max_lines: 2 text_overflow: Ellipsis}
    let TopicType = Mono{width: 110.0 max_lines: 1 text_overflow: Ellipsis}
    let TopicCount = Mono{width: 66.0 max_lines: 1 text_overflow: Ellipsis}
    let TopicRate = Mono{width: 86.0 max_lines: 1 text_overflow: Ellipsis}

    mod.widgets.SlamMonitorTopicRow = Row{
        topic_name := TopicName{}
        topic_type := TopicType{}
        topic_count := TopicCount{}
        topic_rate := TopicRate{}
    }

    mod.widgets.SlamMonitorPage = ScrollYView{width: Fill height: Fill flow: Down spacing: 12.0
        slam_monitor_heading := Title{text: "Monitor"}
        Row{
            link_card := Card{
                link_label := Meta{text: "DVIZ LINK"}
                link_value := Title{text: "Disconnected"}
            }
            received_card := Card{
                received_label := Meta{text: "MESSAGES RECEIVED"}
                received_value := Title{text: "0"}
            }
            topic_card := Card{
                topic_label := Meta{text: "TOPICS"}
                topic_value := Title{text: "0"}
            }
            node_card := Card{
                node_label := Meta{text: "NODES"}
                node_value := Title{text: "0"}
            }
        }
        transport_card := Card{
            transport_title := Title{text: "Transport"}
            transport_counts := Mono{text: "Dropped 0   Malformed 0   Viewer sink errors 0"}
            transport_error := Text{visible: false max_lines: 4}
            transport_history := Meta{visible: false text: "Showing retained topic, node and log data while disconnected."}
        }
        process_card := Card{
            process_title := Title{text: "Processes & status"}
            process_notice := Meta{text: "Process states and lifecycle controls are unavailable from the DViz bridge."}
            nav_status := Text{text: "Waiting for navigation status"}
        }
        Row{align: Align{y: 0.0}
            topics_card := Card{
                topics_title := Title{text: "Topics"}
                topic_notice := Meta{text: "Rates are measured in Studio. Publisher counts and expected rates are unavailable."}
                topic_header := Row{visible: false
                    topic_name_header := Meta{text: "Topic (relative to prefix)"}
                    topic_type_header := Meta{width: 110.0 text: "Type"}
                    topic_count_header := Meta{width: 66.0 text: "Received"}
                    topic_rate_header := Meta{width: 86.0 text: "Receive Hz"}
                }
                topic_rows := Column{spacing: 4.0}
                topic_empty := Meta{text: "No DViz topics received"}
            }
            frames_card := Card{
                frames_title := Title{text: "Frames"}
                frames_notice := Meta{text: "TF links and frame health are unavailable from the DViz bridge."}
                observed_layers := Text{text: "Waiting for navigation layers"}
            }
        }
        graph_card := Card{
            graph_title := Title{text: "Node graph"}
            graph_empty := Meta{text: "No dataflow nodes reported"}
            graph_content := Row{visible: false align: Align{y: 0.0}
                node_states := Mono{width: 220.0 max_lines: 128}
                node_graph := mod.widgets.DvizGraph{height: 216.0}
            }
            graph_detail := Text{visible: false max_lines: 8}
        }
        logs_card := Card{
            Row{
                logs_title := Title{text: "Logs"}
                logs_filter := mod.widgets.DvizCheckBox{text: "Warnings and errors"}
            }
            logs_count := Meta{text: "No DViz log messages"}
            logs_text := Mono{visible: false max_lines: 160}
        }
    }
}

const PAGE_THEME: &[(&[LiveId], Themed)] = &[
    (ids!(slam_monitor_heading), Themed::Text),
    (ids!(link_card), Themed::Bg),
    (ids!(link_label), Themed::Text),
    (ids!(link_value), Themed::Text),
    (ids!(received_card), Themed::Bg),
    (ids!(received_label), Themed::Text),
    (ids!(received_value), Themed::Text),
    (ids!(topic_card), Themed::Bg),
    (ids!(topic_label), Themed::Text),
    (ids!(topic_value), Themed::Text),
    (ids!(node_card), Themed::Bg),
    (ids!(node_label), Themed::Text),
    (ids!(node_value), Themed::Text),
    (ids!(transport_card), Themed::Bg),
    (ids!(transport_title), Themed::Text),
    (ids!(transport_counts), Themed::Text),
    (ids!(transport_error), Themed::Text),
    (ids!(transport_history), Themed::Text),
    (ids!(process_card), Themed::Bg),
    (ids!(process_title), Themed::Text),
    (ids!(process_notice), Themed::Text),
    (ids!(nav_status), Themed::Text),
    (ids!(topics_card), Themed::Bg),
    (ids!(topics_title), Themed::Text),
    (ids!(topic_notice), Themed::Text),
    (ids!(topic_name_header), Themed::Text),
    (ids!(topic_type_header), Themed::Text),
    (ids!(topic_count_header), Themed::Text),
    (ids!(topic_rate_header), Themed::Text),
    (ids!(topic_empty), Themed::Text),
    (ids!(frames_card), Themed::Bg),
    (ids!(frames_title), Themed::Text),
    (ids!(frames_notice), Themed::Text),
    (ids!(observed_layers), Themed::Text),
    (ids!(graph_card), Themed::Bg),
    (ids!(graph_title), Themed::Text),
    (ids!(graph_empty), Themed::Text),
    (ids!(node_states), Themed::Text),
    (ids!(graph_detail), Themed::Text),
    (ids!(logs_card), Themed::Bg),
    (ids!(logs_title), Themed::Text),
    (ids!(logs_filter), Themed::Text),
    (ids!(logs_count), Themed::Text),
    (ids!(logs_text), Themed::Text),
];

const TOPIC_THEME: &[(&[LiveId], Themed)] = &[
    (ids!(topic_name), Themed::Text),
    (ids!(topic_type), Themed::Text),
    (ids!(topic_count), Themed::Text),
    (ids!(topic_rate), Themed::Text),
];

pub(crate) struct MonitorPage {
    root: WidgetRef,
    topic_rows: Vec<(String, WidgetRef)>,
    topic_rates: TopicRates,
    selected_node: Option<String>,
    graph_generation: u64,
    warn_only: bool,
    themed: Option<(f64, u64)>,
}

impl MonitorPage {
    pub(crate) fn new(_cx: &Cx, root: WidgetRef) -> Self {
        Self {
            root,
            topic_rows: Vec::new(),
            topic_rates: TopicRates::default(),
            selected_node: None,
            graph_generation: 0,
            warn_only: false,
            themed: None,
        }
    }

    pub(crate) fn sync(&mut self, cx: &mut Cx, snapshot: &SessionSnapshot) {
        let light = frame::light_mode();
        let theme = (light, cx.reload_generation);
        if self.themed != Some(theme) {
            self.themed = Some(theme);
            frame::apply_light(cx, &self.root, PAGE_THEME, light);
            for (_, row) in &self.topic_rows {
                frame::apply_light(cx, row, TOPIC_THEME, light);
            }
            self.root
                .check_box(cx, ids!(logs_filter))
                .set_active(cx, self.warn_only, Animate::No);
        }

        let link = if snapshot.connected {
            "Connected"
        } else if snapshot.listening_for.is_some() {
            "Listening"
        } else if snapshot.receivers_alive > 0 {
            "Connecting"
        } else {
            "Disconnected"
        };
        self.label(cx, ids!(link_value), link);
        self.label(cx, ids!(received_value), &snapshot.received.to_string());
        self.label(cx, ids!(topic_value), &snapshot.entities.len().to_string());
        self.label(cx, ids!(node_value), &snapshot.nodes.len().to_string());
        self.label(
            cx,
            ids!(transport_counts),
            &format!(
                "Dropped {}   Malformed {}   Viewer sink errors {}",
                snapshot.dropped, snapshot.malformed, snapshot.sink_errors,
            ),
        );
        self.optional_label(cx, ids!(transport_error), snapshot.last_error.as_deref());
        let retained = !snapshot.entities.is_empty()
            || !snapshot.nodes.is_empty()
            || !snapshot.logs.is_empty();
        self.root
            .widget(cx, ids!(transport_history))
            .set_visible(cx, !snapshot.connected && retained);

        let (status, layers) = navigation_text(snapshot);
        self.label(cx, ids!(nav_status), &status);
        self.label(cx, ids!(observed_layers), &layers);
        self.sync_topics(cx, snapshot, light);
        self.sync_graph(cx, snapshot, light);
        self.sync_logs(cx, &snapshot.logs);
    }

    pub(crate) fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if let Some(warn_only) = self.root.check_box(cx, ids!(logs_filter)).changed(actions) {
            self.warn_only = warn_only;
            return true;
        }
        if let Some(node) = self
            .root
            .dviz_graph(cx, ids!(node_graph))
            .clicked_node(actions)
        {
            self.selected_node = Some(node);
            return true;
        }
        false
    }

    fn sync_topics(&mut self, cx: &mut Cx, snapshot: &SessionSnapshot, light: f64) {
        self.topic_rates.sample(snapshot, Instant::now());
        let topics = snapshot.entities.iter().take(MAX_TOPICS);
        if !self
            .topic_rows
            .iter()
            .map(|(name, _)| name)
            .eq(topics.clone().map(|(name, _)| name))
        {
            self.topic_rows = topics
                .clone()
                .map(|(name, _)| {
                    let row = cx.with_vm(|vm| {
                        let value = script_eval!(vm, { mod.widgets.SlamMonitorTopicRow{} });
                        WidgetRef::script_from_value(vm, value)
                    });
                    frame::apply_light(cx, &row, TOPIC_THEME, light);
                    (name.clone(), row)
                })
                .collect();

            let container = self.root.widget(cx, ids!(topic_rows));
            if let Some(mut view) = container.borrow_mut::<View>() {
                view.children = self
                    .topic_rows
                    .iter()
                    .map(|(name, row)| (LiveId::from_str(name), row.clone()))
                    .collect();
            }
            cx.widget_tree_mark_dirty(container.widget_uid());
            container.redraw(cx);
        }
        for ((name, row), (_, info)) in self.topic_rows.iter().zip(topics) {
            update_label(cx, row, ids!(topic_name), name);
            update_label(cx, row, ids!(topic_type), &info.msg_type);
            update_label(cx, row, ids!(topic_count), &info.count.to_string());
            let rate = self
                .topic_rates
                .rates
                .get(name)
                .map_or_else(|| "—".into(), |rate| format!("{rate:.1}"));
            update_label(cx, row, ids!(topic_rate), &rate);
        }
        let count = snapshot.entities.len();
        self.root
            .widget(cx, ids!(topic_header))
            .set_visible(cx, count > 0);
        let footer = match count {
            0 => Some("No DViz topics received".to_owned()),
            count if count > MAX_TOPICS => Some(format!("Showing {MAX_TOPICS} of {count} topics")),
            _ => None,
        };
        self.optional_label(cx, ids!(topic_empty), footer.as_deref());
    }

    fn sync_graph(&mut self, cx: &mut Cx, snapshot: &SessionSnapshot, light: f64) {
        if self.graph_generation != snapshot.generation {
            self.graph_generation = snapshot.generation;
            self.selected_node = None;
        }
        let count = snapshot.nodes.len();
        let nodes = &snapshot.nodes[..count.min(MAX_NODES)];
        self.root
            .widget(cx, ids!(graph_content))
            .set_visible(cx, !nodes.is_empty());
        let footer = match count {
            0 => Some("No dataflow nodes reported".to_owned()),
            count if count > MAX_NODES => Some(format!("Showing {MAX_NODES} of {count} nodes")),
            _ => None,
        };
        self.optional_label(cx, ids!(graph_empty), footer.as_deref());
        self.label(
            cx,
            ids!(node_states),
            &nodes.iter().map(node_text).collect::<Vec<_>>().join("\n"),
        );
        let selected = self
            .selected_node
            .as_deref()
            .filter(|id| nodes.iter().any(|node| node.id == *id));
        let detail = selected.map(|id| node_links(id, &snapshot.edges));
        self.optional_label(cx, ids!(graph_detail), detail.as_deref());
        self.root.dviz_graph(cx, ids!(node_graph)).set(
            cx,
            nodes,
            &snapshot.edges,
            selected,
            light as f32,
        );
    }

    fn sync_logs(&self, cx: &mut Cx, logs: &[LogEntry]) {
        let logs = logs
            .iter()
            .rev()
            .filter(|entry| !self.warn_only || entry.level >= LogLevel::Warn);
        let count = logs.clone().count();
        let summary = match count {
            0 if self.warn_only => "No warnings or errors received".into(),
            0 => "No DViz log messages".into(),
            count if count > MAX_LOGS => format!("Latest {MAX_LOGS} of {count} retained messages"),
            1 => "1 retained message".into(),
            _ => format!("{count} retained messages"),
        };
        self.label(cx, ids!(logs_count), &summary);
        let text = logs
            .take(MAX_LOGS)
            .map(log_text)
            .collect::<Vec<_>>()
            .join("\n");
        self.optional_label(
            cx,
            ids!(logs_text),
            (!text.is_empty()).then_some(text.as_str()),
        );
    }

    fn label(&self, cx: &mut Cx, path: &[LiveId], text: &str) {
        update_label(cx, &self.root, path, text);
    }

    fn optional_label(&self, cx: &mut Cx, path: &[LiveId], text: Option<&str>) {
        self.label(cx, path, text.unwrap_or_default());
        self.root.widget(cx, path).set_visible(cx, text.is_some());
    }
}

#[derive(Default)]
struct TopicRates {
    baseline: Option<RateBaseline>,
    rates: BTreeMap<String, f64>,
}

struct RateBaseline {
    generation: u64,
    at: Instant,
    counts: BTreeMap<String, u64>,
}

impl TopicRates {
    fn sample(&mut self, snapshot: &SessionSnapshot, now: Instant) {
        if !snapshot.connected {
            *self = Self::default();
            return;
        }
        let previous = self
            .baseline
            .as_ref()
            .filter(|sample| sample.generation == snapshot.generation);
        if previous.is_some_and(|sample| now.duration_since(sample.at) < RATE_INTERVAL) {
            return;
        }
        let counts: BTreeMap<_, _> = snapshot
            .entities
            .iter()
            .take(MAX_TOPICS)
            .map(|(name, info)| (name.clone(), info.count))
            .collect();
        self.rates.clear();
        if let Some(previous) = previous {
            let elapsed = now.duration_since(previous.at);
            if elapsed <= MAX_RATE_INTERVAL {
                for (name, &count) in &counts {
                    if let Some(delta) = previous
                        .counts
                        .get(name)
                        .and_then(|old| count.checked_sub(*old))
                    {
                        self.rates
                            .insert(name.clone(), delta as f64 / elapsed.as_secs_f64());
                    }
                }
            }
        }
        self.baseline = Some(RateBaseline {
            generation: snapshot.generation,
            at: now,
            counts,
        });
    }
}

fn navigation_text(snapshot: &SessionSnapshot) -> (String, String) {
    if !snapshot.connected {
        return (
            "Connect DViz to receive navigation status".into(),
            "Connect DViz to receive navigation layers".into(),
        );
    }
    let mut status = Vec::new();
    let mut layers = Vec::new();
    for (source, scene) in snapshot
        .robot_nav
        .iter()
        .map(|(name, scene)| (name.as_str(), scene.as_ref()))
        .chain(
            snapshot
                .unscoped_nav
                .as_deref()
                .map(|scene| ("Unscoped", scene)),
        )
    {
        let age = scene.status_at.map(|at| at.elapsed());
        status.push(format!(
            "{source} · {}",
            nav_status_text(scene.status.as_ref(), age)
        ));
        layers.push(format!("{source} · {}", observed_layers(scene)));
    }
    if status.is_empty() {
        return (
            "Waiting for navigation status".into(),
            "Waiting for navigation layers".into(),
        );
    }
    (status.join("\n"), layers.join("\n"))
}

fn observed_layers(scene: &NavScene) -> String {
    let mut layers = Vec::new();
    if let Some(grid) = &scene.grid {
        layers.push(format!(
            "Map grid {} × {}",
            grid.header.width, grid.header.height
        ));
    }
    if let Some(grid) = &scene.costmap {
        layers.push(format!(
            "Global costmap {} × {}",
            grid.header.width, grid.header.height
        ));
    }
    if scene.pose.is_some() {
        layers.push("Robot pose received".into());
    }
    if layers.is_empty() {
        return "Waiting for map grid, costmap or robot pose".into();
    }
    layers.join(" · ")
}

fn node_text(node: &GraphNode) -> String {
    let status = match node.status {
        GraphNodeStatus::Active => "active",
        GraphNodeStatus::Idle => "idle",
        GraphNodeStatus::Error => "error",
    };
    format!("{} · {status}", single_line(&node.id))
}

fn node_links(id: &str, edges: &[GraphEdge]) -> String {
    let connections = edges
        .iter()
        .filter(|edge| edge.from_node == id || edge.to_node == id);
    let lines = connections
        .take(6)
        .map(|edge| {
            single_line(&format!(
                "{}/{} → {}/{}",
                edge.from_node, edge.from_port, edge.to_node, edge.to_port,
            ))
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        return format!("{} · No reported connections", single_line(id));
    }
    format!("{}\n{}", single_line(id), lines.join("\n"))
}

fn log_text(entry: &LogEntry) -> String {
    single_line(&format!(
        "{:.1}s  {}  {}  {}",
        entry.timestamp, entry.level, entry.node_id, entry.message
    ))
}

fn single_line(text: &str) -> String {
    const MAX_LINE: usize = 200;
    let mut chars = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut line: String = chars.by_ref().take(MAX_LINE).collect();
    if chars.next().is_some() {
        line.pop();
        line.push('…');
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_plugin_dviz::{DvizPlugin, EntityInfo, Pose2D};
    use std::sync::Arc;

    const POSE_TOPIC: &str = "tracer/robot/pose";

    fn snapshot(generation: u64, count: u64) -> SessionSnapshot {
        SessionSnapshot {
            connected: true,
            generation,
            entities: BTreeMap::from([(
                POSE_TOPIC.to_owned(),
                EntityInfo {
                    enabled: true,
                    count,
                    msg_type: "transform3d".into(),
                },
            )]),
            ..SessionSnapshot::default()
        }
    }

    #[test]
    fn rates_measure_arrivals_only_over_a_recent_interval_on_the_same_link() {
        let now = Instant::now();
        let mut rates = TopicRates::default();
        rates.sample(&snapshot(1, 20), now);
        assert_eq!(rates.rates.get(POSE_TOPIC), None);
        rates.sample(&snapshot(1, 25), now + Duration::from_millis(500));
        assert_eq!(rates.rates.get(POSE_TOPIC), None);
        rates.sample(&snapshot(1, 35), now + Duration::from_millis(1500));
        assert_eq!(rates.rates.get(POSE_TOPIC), Some(&10.0));
        rates.sample(&snapshot(1, 35), now + Duration::from_millis(2500));
        assert_eq!(rates.rates.get(POSE_TOPIC), Some(&0.0));
        rates.sample(&snapshot(2, 50), now + Duration::from_millis(3500));
        assert_eq!(rates.rates.get(POSE_TOPIC), None);
        rates.sample(&snapshot(2, 80), now + Duration::from_secs(10));
        assert_eq!(rates.rates.get(POSE_TOPIC), None);
        rates.sample(&snapshot(2, 90), now + Duration::from_secs(11));
        assert_eq!(rates.rates.get(POSE_TOPIC), Some(&10.0));
        rates.sample(&SessionSnapshot::default(), now + Duration::from_secs(11));
        assert_eq!(rates.rates.get(POSE_TOPIC), None);
    }

    #[test]
    fn monitor_renders_populated_dviz_telemetry_and_filters_logs() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let root = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            DvizPlugin.register(vm);
            script_mod(vm);
            let value = script_eval!(vm, { mod.widgets.SlamMonitorPage{} });
            WidgetRef::script_from_value(vm, value)
        });
        let mut page = MonitorPage::new(&cx, root.clone());
        let mut data = snapshot(1, 12);
        data.nodes.push(GraphNode {
            id: "planner".into(),
            status: GraphNodeStatus::Active,
            last_seen: 0.0,
        });
        data.logs = vec![
            LogEntry::new(LogLevel::Info, "Started", "planner"),
            LogEntry::new(LogLevel::Warn, "No plan", "planner"),
        ];
        data.robot_nav.insert(
            "tracer".into(),
            Arc::new(NavScene {
                pose: Some(Pose2D {
                    x: 1.0,
                    y: 2.0,
                    yaw: 0.0,
                }),
                ..NavScene::default()
            }),
        );
        page.sync(&mut cx, &data);

        let topic = root.widget(&cx, &[live_id!(topic_rows), LiveId::from_str(POSE_TOPIC)]);
        assert_eq!(topic.label(&cx, ids!(topic_type)).text(), "transform3d");
        assert_eq!(topic.label(&cx, ids!(topic_count)).text(), "12");
        assert_eq!(
            root.dviz_graph(&cx, ids!(node_graph)).node_ids(),
            ["planner"]
        );
        assert!(root
            .label(&cx, ids!(observed_layers))
            .text()
            .contains("tracer · Robot pose received"));

        let filter = root.check_box(&cx, ids!(logs_filter));
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(filter.widget_uid(), CheckBoxAction::Change(true));
        });
        assert!(page.handle_actions(&mut cx, &actions));
        page.sync(&mut cx, &data);
        let text = root.label(&cx, ids!(logs_text)).text();
        assert!(text.contains("No plan"));
        assert!(!text.contains("Started"));

        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }
}
