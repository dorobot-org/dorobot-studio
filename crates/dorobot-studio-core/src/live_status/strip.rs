//! 底部状态条的文字模型。
//!
//! D-089 定下的界面是**一个**宿主级可折叠面板。这个模块只负责算「那一条上该写
//! 什么字」，不碰任何控件：因此它可以被真正测试，而不用开窗口。
//!
//! # 措辞上的硬规矩
//!
//! - **没有选中运行就写「未关联」**。不默认挑一条、不猜用户想看哪条、不因为
//!   链路上只有一条 flow 就当作已经选中。
//! - **选中的运行消失就写「该运行已离开链路」**，绝不改拿另一条 flow 的数据顶上。
//! - **不编读数**。实时链路没有 pid/cpu/内存/重启次数，节点行就只写 daemon 说过
//!   的东西；节点只是「有事件」时写 `unknown`，不写 `Running`（普通日志行不证明
//!   节点在运行）。
//! - **故障就地提示**。它是一行文字，不是弹窗，不抢焦点，也不遮挡主画面。
//! - **一台上不止一块板时先说清是哪块**。同一 endpoint 上可能挂着好几台发布器，
//!   底部条必须写明认准的设备名；没认准之前（[`LiveState::NeedsChoice`]）不显示
//!   任何节点与日志，也不假装已经连着某一台。

use super::hub::FlowSummary;
use super::run::{LiveHealth, LiveRun, LiveState};

/// 一条链路上最多显示几个运行按钮。超过时明说「还有几条」，而不是悄悄截断。
pub const MAX_PICKER_SLOTS: usize = 4;

/// 展开时显示的最近日志行数。底部条是「扫一眼现场」用的，不是日志阅读器；
/// 完整日志在独立详情面板里。
pub const MAX_STRIP_LOGS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripView {
    Collapsed,
    Expanded,
}

impl StripView {
    pub fn toggled(self) -> Self {
        match self {
            Self::Collapsed => Self::Expanded,
            Self::Expanded => Self::Collapsed,
        }
    }
    pub fn is_expanded(self) -> bool {
        matches!(self, Self::Expanded)
    }
    /// 折叠/展开按钮上该写的字。
    pub fn toggle_label(self) -> &'static str {
        match self {
            Self::Collapsed => "Expand",
            Self::Expanded => "Collapse",
        }
    }
}

/// 状态条的一帧输入。全部是已经发生的事实。
pub struct StripInputs<'a> {
    /// 用户输入的地址原文；未连接时为空。
    pub address: Option<&'a str>,
    pub view: StripView,
    /// 用户明确选中的 `dataflow_id`。`None` = 未选择。
    pub selection: Option<&'a str>,
    pub flows: &'a [FlowSummary],
    /// 选中运行的副本。选中但取不到（`None`）表示它已不在链路上。
    pub run: Option<&'a LiveRun>,
    /// 链接状态；未连接时为 `Idle`。
    pub state: LiveState,
}

/// 运行选择器里的一格。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerSlot {
    pub index: usize,
    /// 该格的 `dataflow_id` 原文；`None` 表示这一格空着。
    pub flow: Option<String>,
    pub label: String,
    pub selected: bool,
    pub failed: bool,
}

/// 一段要写进标签的文字。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StripModel {
    /// 是否有链路事实可讲（连过、或留有结束后的快照）。
    ///
    /// 这**不**决定宿主画不画这一条：D-089 要求它在任何业务页都能被发现，
    /// 所以宿主始终画。它只决定折叠行说的是「未关联的现状」还是「一段真实
    /// 链路的历史」。
    pub visible: bool,
    pub badge: String,
    /// 设备与地址：`Board tdpi · 192.168.1.100:7447`。
    pub device: String,
    /// 折叠时那一行摘要。
    pub summary: String,
    /// 选中运行的名字：`Run 01a23afb`，未选择时是说明文字。
    pub run_label: String,
    /// 就地故障提示（一行）。`None` 表示没有要提的。
    pub failure: Option<String>,
    /// 链路自己这一侧的说明：为什么结束、为什么判为停滞。`None` 表示没什么
    /// 要说的。与 `failure` 分开：一个是「这次运行里出了什么故障」，一个是
    /// 「这条链路本身怎么了」，混在一句里会让人以为是节点报的。
    pub note: Option<String>,
    pub picker: Vec<PickerSlot>,
    /// 选择器右端「还有几条没显示」的说明。
    pub picker_overflow: Option<String>,
    /// 这个地址上挂着、还没被选中的板名（按名字排序）。
    ///
    /// 与 `picker` 是两件事：`picker` 选的是**这次地址上的哪条运行**，这里选的是
    /// **哪块板**。两者不会同时出现——板没定下来时没有任何运行可讲。
    pub boards: Vec<String>,
    pub nodes: Vec<String>,
    pub nodes_empty: Option<String>,
    pub logs: Vec<String>,
    pub logs_empty: Option<String>,
}

impl StripModel {
    pub fn build(inputs: StripInputs<'_>) -> Self {
        let badge = badge_text(&inputs.state);

        // 设备名优先：同一地址上可能有好几块板，用户第一眼要知道看的是哪一块。
        // 没有设备名（旧记录、离线导入）才退回主机名，再退到只写地址。
        let robot = inputs.run.and_then(LiveRun::robot);
        let device = match inputs.address {
            Some(address) => {
                let host = inputs.run.and_then(LiveRun::hostname);
                match (robot, host) {
                    (Some(robot), Some(host)) if robot != host => {
                        format!("Board {robot} · {host} · {address}")
                    }
                    (Some(robot), _) => format!("Board {robot} · {address}"),
                    (None, Some(host)) => format!("Board {host} · {address}"),
                    // 还没收到 `hello`：只写用户给的地址，不猜主机名。
                    (None, None) => format!("Board · {address}"),
                }
            }
            // 从没连过也要写一句：底部那一条是用户唯一的入口，空着就等于没入口。
            None => "No board connected".to_string(),
        };

        let picker = picker_slots(inputs.selection, inputs.flows);
        // 多块板时先把板名摆出来。不做默认选择：同一地址上另一台的故障若被当成
        // 这一台的，用户会去查一台本来正常的设备。
        let (boards, hidden_boards) = match &inputs.state {
            LiveState::NeedsChoice { sources } => (
                sources
                    .iter()
                    .take(MAX_PICKER_SLOTS)
                    .cloned()
                    .collect::<Vec<_>>(),
                sources.len().saturating_sub(MAX_PICKER_SLOTS),
            ),
            _ => (Vec::new(), 0),
        };
        let picker_overflow = if hidden_boards > 0 {
            Some(format!(
                "{hidden_boards} more boards on this address · type the name you want below"
            ))
        } else {
            let hidden = inputs.flows.len().saturating_sub(MAX_PICKER_SLOTS);
            (hidden > 0).then(|| {
                format!("{hidden} more runs on this link · reconnect to reach them from here")
            })
        };

        // 选择与数据必须对得上：选中了但取不到数据，就是「离开链路」。
        // 视图必须真的是这条 flow 的：`dataflow_id` 对不上就是别人的数据，
        // 一律当作「拿不到」，不拿它冒充。
        let selected_run = match inputs.selection {
            Some(id) => inputs.run.filter(|run| run.dataflow_id() == Some(id)),
            None => None,
        };

        let (run_label, summary, failure) = match (inputs.selection, selected_run) {
            (None, _) => (
                "Not linked to a run".to_string(),
                match (inputs.address, link_failure_hint(inputs.flows)) {
                    // 从未连接：告诉用户在这里就能连，而不是让他去别处找。
                    (None, _) => {
                        "Connect below to watch a board's nodes and logs".to_string()
                    }
                    // 多块板还没选：这不是「未关联某次运行」，而是「还不知道看
                    // 哪块板」。写清楚该干什么，别让用户以为自己漏点了运行。
                    (Some(_), _) if matches!(&inputs.state, LiveState::NeedsChoice { .. }) => {
                        "Choose which board to watch".to_string()
                    }
                    (Some(_), Some(hint)) => hint,
                    (Some(_), None) => "Not linked to a run".to_string(),
                },
                None,
            ),
            (Some(id), None) => (
                format!("Run {}", short(id)),
                "This run left the link".to_string(),
                // 已经离开的 run 仍可能留下过故障事实（run 句柄还在），但拿不到就
                // 什么也不说——不编。
                None,
            ),
            (Some(id), Some(run)) => {
                let failed = run
                    .nodes()
                    .iter()
                    .filter(|node| node.health() == LiveHealth::Failed)
                    .count();
                let total = run.nodes().len();
                let total_pending: u64 = run
                    .nodes()
                    .iter()
                    .filter_map(|node| node.pending_messages)
                    .sum();
                let mut summary = match (total, failed) {
                    (0, _) => "No nodes yet".to_string(),
                    (1, 0) => "1 node · no failures".to_string(),
                    (1, _) => format!("1 node · {failed} failed"),
                    (_, 0) => format!("{total} nodes · no failures"),
                    (_, failed) => format!("{total} nodes · {failed} failed"),
                };
                if total_pending > 0 {
                    summary.push_str(&format!(" · backlog {total_pending}"));
                }
                (format!("Run {}", short(id)), summary, failure_line(run))
            }
        };

        let (nodes, nodes_empty, logs, logs_empty) = if inputs.view.is_expanded() {
            match selected_run {
                Some(run) => (
                    run.nodes().iter().map(node_line).collect(),
                    run.nodes().is_empty().then(|| "No nodes".to_string()),
                    recent_logs(run),
                    run.logs().is_empty().then(|| "No log messages".to_string()),
                ),
                // 折叠态以外也不编内容：没有选中的运行，展开区就是空的。
                None => (Vec::new(), None, Vec::new(), None),
            }
        } else {
            (Vec::new(), None, Vec::new(), None)
        };

        Self {
            // 连接过就留着这一条：断线后旧故障仍要看得见，直到用户主动关掉。
            visible: inputs.address.is_some(),
            badge,
            device,
            summary,
            run_label,
            failure,
            note: state_note(&inputs.state),
            picker,
            picker_overflow,
            boards,
            nodes,
            nodes_empty,
            logs,
            logs_empty,
        }
    }
}

/// 徽标：只有 `Streaming` 能写 `LIVE`。
fn badge_text(state: &LiveState) -> String {
    match state {
        LiveState::Streaming => "LIVE".to_string(),
        LiveState::Stalled { .. } => "STALE".to_string(),
        LiveState::Disconnected { .. } => "ENDED".to_string(),
        LiveState::Connecting => "Connecting".to_string(),
        LiveState::Idle => "Not connected".to_string(),
        // 不是「已结束」：链路根本没开始，只是在等用户点一个是哪块板。
        LiveState::NeedsChoice { .. } => "Choose board".to_string(),
    }
}

/// 链路自己的说明。断开必须写出原因：只说「已结束」而不说为什么，用户没
/// 办法判断是自己点的、对端关的，还是从来没连上。
fn state_note(state: &LiveState) -> Option<String> {
    match state {
        LiveState::Disconnected { reason } if !reason.trim().is_empty() => {
            Some(format!("Link ended · {}", reason.trim()))
        }
        LiveState::Disconnected { .. } => Some("Link ended".to_string()),
        LiveState::Stalled { quiet } => Some(format!(
            "No data for {}s · quiet is not the same as broken",
            quiet.as_secs()
        )),
        LiveState::NeedsChoice { sources } => Some(choice_note(sources)),
        _ => None,
    }
}

/// 「这个地址上有几块板，得你点一个」。
///
/// 把候选名字原样列出来：用户凭这些名字才知道该点哪个。名字超过几个就写「还有
/// 几个」，避免这条把底部一行撑成一段。
fn choice_note(sources: &[String]) -> String {
    const SHOWN: usize = 3;
    let names: Vec<&str> = sources.iter().take(SHOWN).map(String::as_str).collect();
    let mut note = format!(
        "{} boards on this address · {}",
        sources.len(),
        names.join(", ")
    );
    if sources.len() > SHOWN {
        note.push_str(&format!(" and {} more", sources.len() - SHOWN));
    }
    note.push_str(" · pick one to watch it");
    note
}

/// 未选择时的摘要：链路上确实有失败运行时提醒一句，但**不**替用户选中它。
fn link_failure_hint(flows: &[FlowSummary]) -> Option<String> {
    let failed = flows.iter().filter(|flow| flow.failed > 0).count();
    if flows.is_empty() {
        return None;
    }
    Some(if failed == 0 {
        format!("{} runs on this link · no failures", flows.len())
    } else {
        format!(
            "{} runs on this link · {failed} with failures — choose one to see details",
            flows.len()
        )
    })
}

/// 选中运行的故障提示。写的是 daemon 明说的事，不推断原因。
fn failure_line(run: &LiveRun) -> Option<String> {
    let node = run
        .nodes()
        .iter()
        .find(|node| node.health() == LiveHealth::Failed)?;
    Some(match node.exit_code {
        Some(code) => format!("▲ {} failed · exit {code}", node.node),
        None => format!("▲ {0} failed", node.node),
    })
}

/// 节点行：`● f071_sink · Failed · exit 1`。
///
/// 只有 coordinator 的权威状态能写 `Running`/`Stopped`，daemon 的退出记录写 `Failed`；
/// 仅收到日志行且没有权威状态的节点写 `unknown`——绝不编造 `Running`。
fn node_line(node: &super::run::LiveNode) -> String {
    let rate = node.format_rate();
    let pending = node.pending_messages;
    match node.health() {
        LiveHealth::Running => match (rate, pending) {
            (Some(r), Some(q)) => format!(
                "● {} · Running · {r}/s · queue {q} · {} events",
                node.node, node.events
            ),
            (Some(r), None) => format!("● {} · Running · {r}/s · {} events", node.node, node.events),
            (None, Some(q)) => {
                format!("● {} · Running · queue {q} · {} events", node.node, node.events)
            }
            (None, None) => format!("● {} · Running · {} events", node.node, node.events),
        },
        LiveHealth::Stopped => match rate {
            Some(r) => format!("○ {} · Stopped · {r}/s · {} events", node.node, node.events),
            None => format!("○ {} · Stopped · {} events", node.node, node.events),
        },
        LiveHealth::Failed => match node.exit_code {
            Some(code) => format!("● {} · Failed · exit {code}", node.node),
            None => format!("● {} · Failed", node.node),
        },
        LiveHealth::Unknown => match rate {
            Some(r) => format!("· {} · unknown · {r}/s · {} events", node.node, node.events),
            None => format!("· {} · unknown · {} events", node.node, node.events),
        },
    }
}

fn recent_logs(run: &LiveRun) -> Vec<String> {
    let logs = run.logs();
    let start = logs.len().saturating_sub(MAX_STRIP_LOGS);
    logs[start..].iter().map(log_line).collect()
}

/// 日志行原样显示：与离线导出的 `logs.txt` 同形，两处读起来一致。
fn log_line(line: &super::model::LogLine) -> String {
    line.raw.clone()
}

/// 运行短名：末 8 个**字符**（按字符截断，不按字节，避免切坏多字节）。
fn short(id: &str) -> String {
    let total = id.chars().count();
    if total <= 8 {
        return id.to_string();
    }
    id.chars().skip(total - 8).collect()
}

fn picker_slots(selection: Option<&str>, flows: &[FlowSummary]) -> Vec<PickerSlot> {
    flows
        .iter()
        .take(MAX_PICKER_SLOTS)
        .enumerate()
        .map(|(index, flow)| PickerSlot {
            index,
            flow: Some(flow.id.clone()),
            label: flow.short_id(),
            selected: selection == Some(flow.id.as_str()),
            failed: flow.failed > 0,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const HEALTHY: &str = "01a23afb-18b6-7a04-ae24-c69b9440edda";
    const FAILED: &str = "01a23afa-d8b9-7c44-84be-5ada96f2f2f3";

    fn flow(id: &str, nodes: usize, failed: usize) -> FlowSummary {
        FlowSummary {
            id: id.to_string(),
            nodes,
            failed,
            first_at: None,
            last_at: None,
            events: 10,
        }
    }

    fn run_with_sink_failure() -> LiveRun {
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", Instant::now());
        run.set_hostname("tdpi");
        run.accept_line(
            r#"{"schema":"dorobot-live-status/1","kind":"hello","host":"tdpi","source":"dora run --log-format json"}"#,
            Instant::now(),
        );
        run.accept_line(
            &format!(
                r#"{{"dataflow_id":"{FAILED}","node_id":"f071_sink","level":"ERROR","target":"daemon","message":"exited with code 1 with stderr output:\nRuntimeError: mismatch on ['correlation_id']","timestamp":"2026-12-03T08:17:31.000Z"}}"#
            ),
            Instant::now(),
        );
        run
    }

    /// 同一地址上挂着两块板：先让用户点明，别默认挑一块。挑错了，用户会照着
    /// 另一台板的故障去查一台本来正常的设备。
    #[test]
    fn two_boards_on_one_address_ask_for_a_choice_instead_of_guessing() {
        let boards = vec!["f071".to_string(), "tdpi".to_string()];
        let model = StripModel::build(StripInputs {
            address: Some("192.168.1.9:7447"),
            view: StripView::Expanded,
            selection: None,
            flows: &[],
            run: None,
            state: LiveState::NeedsChoice {
                sources: boards.clone(),
            },
        });

        assert_eq!(model.badge, "Choose board");
        assert_eq!(model.boards, boards, "两块板的名字都要摆出来");
        assert_eq!(model.run_label, "Not linked to a run");
        assert_eq!(model.summary, "Choose which board to watch");
        assert!(
            model.note.as_deref().unwrap_or_default().contains("f071")
                && model.note.as_deref().unwrap_or_default().contains("tdpi"),
            "说明里要写清有哪几块板：{:?}",
            model.note
        );
        assert!(model.nodes.is_empty(), "还没选板就不得显示任何节点");
        assert!(model.logs.is_empty(), "还没选板就不得显示任何日志");
        assert_eq!(model.failure, None, "不得替用户指认某块板的故障");
        assert!(model.picker.is_empty(), "还没选板时没有运行可选");
    }

    /// 选好之后，设备名必须出现在第一行：同一地址上有过两块板时，用户要知道
    /// 现在看的是哪一块。
    #[test]
    fn the_devices_name_is_shown_so_the_user_knows_which_board_is_watched() {
        let mut run = run_with_sink_failure();
        run.set_robot("f071");
        let flows = [flow(FAILED, 3, 1)];
        let model = StripModel::build(StripInputs {
            address: Some("f071@192.168.1.9:7447"),
            view: StripView::Collapsed,
            selection: Some(FAILED),
            flows: &flows,
            run: Some(&run),
            state: LiveState::Streaming,
        });
        assert!(
            model.device.contains("f071"),
            "设备名要在最显眼的一行里：{:?}",
            model.device
        );
        assert!(model.boards.is_empty(), "已经选定了，就不该再列候选");
    }

    #[test]
    fn without_a_selection_the_strip_says_not_linked_and_shows_no_run_data() {
        let flows = [flow(HEALTHY, 3, 0), flow(FAILED, 3, 1)];
        let run = run_with_sink_failure();
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Expanded,
            selection: None,
            flows: &flows,
            // 即使调用方手里有数据，未选中也不能拿它来填界面。
            run: Some(&run),
            state: LiveState::Streaming,
        });

        assert_eq!(model.run_label, "Not linked to a run");
        assert_eq!(model.summary, "2 runs on this link · 1 with failures — choose one to see details");
        assert!(model.nodes.is_empty(), "未选中不得显示任何运行的节点：{:?}", model.nodes);
        assert!(model.logs.is_empty(), "未选中不得显示任何运行的日志：{:?}", model.logs);
        assert_eq!(model.failure, None, "未选中时不得替用户指出某条运行的故障");
        // 但要把「有运行失败」这件事说出来，用户才知道该去选。
        assert!(model.picker.iter().any(|slot| slot.failed), "{:?}", model.picker);
    }

    #[test]
    fn choosing_a_run_shows_exactly_that_runs_failure() {
        let flows = [flow(HEALTHY, 3, 0), flow(FAILED, 3, 1)];
        let run = run_with_sink_failure();
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Expanded,
            selection: Some(FAILED),
            flows: &flows,
            run: Some(&run),
            state: LiveState::Streaming,
        });

        assert_eq!(model.badge, "LIVE");
        assert_eq!(model.device, "Board tdpi · tdpi:7401");
        assert_eq!(model.run_label, "Run 96f2f2f3");
        assert_eq!(model.summary, "1 node · 1 failed");
        assert_eq!(model.failure.as_deref(), Some("▲ f071_sink failed · exit 1"));
        assert_eq!(model.nodes, vec!["● f071_sink · Failed · exit 1"]);
        assert!(model
            .logs
            .iter()
            .any(|line| line.contains("exited with code 1")));
        assert!(model.picker.iter().filter(|slot| slot.selected).count() == 1);
    }

    #[test]
    fn a_healthy_run_never_inherits_the_other_runs_failure() {
        // 外环要求的核心一条：切到健康那条运行，必须看不到另一条的错误。
        let flows = [flow(HEALTHY, 3, 0), flow(FAILED, 3, 1)];
        let mut healthy = LiveRun::new();
        healthy.begin("tdpi:7401", Instant::now());
        healthy.set_hostname("tdpi");
        healthy.accept_line(
            &format!(
                r#"{{"dataflow_id":"{HEALTHY}","node_id":"f071_source","level":"stdout","message":"[source] emitted seq=7","timestamp":"2026-12-03T08:17:40.000Z"}}"#
            ),
            Instant::now(),
        );
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Expanded,
            selection: Some(HEALTHY),
            flows: &flows,
            run: Some(&healthy),
            state: LiveState::Streaming,
        });

        assert_eq!(model.summary, "1 node · no failures");
        assert_eq!(model.failure, None, "健康运行不得显示故障");
        assert!(
            !model.logs.iter().any(|line| line.contains("correlation_id")),
            "{:?}",
            model.logs
        );
        assert!(model.nodes.iter().all(|line| !line.contains("Failed")), "{:?}", model.nodes);
        assert!(model.nodes[0].contains("unknown"), "普通日志行只说明 unknown：{:?}", model.nodes);
    }

    #[test]
    fn a_run_that_left_the_link_is_named_as_departed_not_silently_replaced() {
        let flows = [flow(HEALTHY, 3, 0)];
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Expanded,
            selection: Some(FAILED),
            flows: &flows,
            run: None,
            state: LiveState::Disconnected {
                reason: "relay closed".into(),
            },
        });

        assert_eq!(model.badge, "ENDED");
        assert_eq!(model.summary, "This run left the link");
        assert!(model.nodes.is_empty());
        assert_eq!(model.failure, None);
        assert!(
            model.picker.iter().all(|slot| !slot.selected),
            "别的运行不得被标成用户选中的那条"
        );
    }

    #[test]
    fn collapsed_hides_nodes_and_logs_but_keeps_the_summary_and_failure() {
        let flows = [flow(FAILED, 3, 1)];
        let run = run_with_sink_failure();
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Collapsed,
            selection: Some(FAILED),
            flows: &flows,
            run: Some(&run),
            state: LiveState::Streaming,
        });

        assert!(model.nodes.is_empty() && model.logs.is_empty());
        assert_eq!(model.summary, "1 node · 1 failed");
        // 折叠也要能看出出事了，否则用户不知道该展开。
        assert_eq!(model.failure.as_deref(), Some("▲ f071_sink failed · exit 1"));
    }

    #[test]
    fn only_a_streaming_link_claims_live() {
        for (state, expected) in [
            (LiveState::Streaming, "LIVE"),
            (LiveState::Stalled { quiet: std::time::Duration::from_secs(30) }, "STALE"),
            (LiveState::Disconnected { reason: "x".into() }, "ENDED"),
            (LiveState::Connecting, "Connecting"),
        ] {
            let model = StripModel::build(StripInputs {
                address: Some("tdpi:7401"),
                view: StripView::Collapsed,
                selection: None,
                flows: &[],
                run: None,
                state,
            });
            assert_eq!(model.badge, expected);
        }
    }

    #[test]
    fn the_picker_lists_only_runs_that_really_appeared_and_is_bounded() {
        let flows: Vec<FlowSummary> = (0..6)
            .map(|index| flow(&format!("01a23af{:x}-0000-0000-0000-00000000000{index}", index), 1, 0))
            .collect();
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Collapsed,
            selection: None,
            flows: &flows,
            run: None,
            state: LiveState::Streaming,
        });

        assert_eq!(model.picker.len(), MAX_PICKER_SLOTS);
        assert_eq!(
            model.picker_overflow.as_deref(),
            Some("2 more runs on this link · reconnect to reach them from here")
        );
        assert!(model.picker.iter().all(|slot| slot.flow.is_some()));
    }

    #[test]
    fn no_link_means_no_picker_and_nothing_claimed() {
        let model = StripModel::build(StripInputs {
            address: None,
            view: StripView::Collapsed,
            selection: None,
            flows: &[],
            run: None,
            state: LiveState::Idle,
        });
        assert!(!model.visible, "没有链路事实，就不假装有历史");
        assert_eq!(model.badge, "Not connected");
        assert!(model.picker.is_empty());
        // 但用来发现它的那一行不能是空的：空行等于没有入口。
        assert_eq!(model.device, "No board connected");
        assert_eq!(model.run_label, "Not linked to a run");
        assert_eq!(
            model.summary,
            "Connect below to watch a board's nodes and logs"
        );
    }

    #[test]
    fn an_ended_link_says_why_and_keeps_what_was_seen() {
        let flows = [flow(FAILED, 3, 1)];
        let run = run_with_sink_failure();
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Expanded,
            selection: Some(FAILED),
            flows: &flows,
            run: Some(&run),
            state: LiveState::Disconnected {
                reason: "connect failed · Connection refused".to_string(),
            },
        });

        assert_eq!(model.badge, "ENDED");
        assert_eq!(
            model.note.as_deref(),
            Some("Link ended · connect failed · Connection refused"),
            "只说「已结束」而不说为什么，用户判断不了是自己点的还是连不上"
        );
        // 结束不清空：最后看到的那次故障仍在屏幕上。
        assert_eq!(model.failure.as_deref(), Some("▲ f071_sink failed · exit 1"));
        assert!(!model.logs.is_empty());
        assert!(model.visible, "断线后面板仍要在，否则故障现场消失");
    }

    #[test]
    fn a_quiet_link_is_reported_with_its_quiet_time_not_as_a_failure() {
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Collapsed,
            selection: None,
            flows: &[],
            run: None,
            state: LiveState::Stalled {
                quiet: std::time::Duration::from_secs(6),
            },
        });
        assert_eq!(model.badge, "STALE");
        assert_eq!(
            model.note.as_deref(),
            Some("No data for 6s · quiet is not the same as broken"),
            "静默不是故障：不能写成 failed"
        );
        assert_eq!(model.failure, None);
    }

    #[test]
    fn a_live_link_has_nothing_to_explain() {
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Collapsed,
            selection: None,
            flows: &[],
            run: None,
            state: LiveState::Streaming,
        });
        assert_eq!(model.note, None, "链路上没出事就不要占一行说没事");
    }

    #[test]
    fn short_ids_never_split_a_multibyte_character() {
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7401"),
            view: StripView::Collapsed,
            selection: Some("运行编号一二三四五六七八九十"),
            flows: &[],
            run: None,
            state: LiveState::Streaming,
        });
        assert!(model.run_label.starts_with("Run "));
        // 8 个字符，不是 8 个字节，也不是半个字符。
        assert_eq!(model.run_label.chars().count(), "Run ".chars().count() + 8);
    }

    #[test]
    fn coordinator_running_and_stopped_statuses_render_cleanly_in_strip() {
        let now = Instant::now();
        let seed = crate::live_status::parse_snapshot(
            r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[{
                "dataflow_id":"flow-coord-1","events":4,
                "nodes":[
                    {"node_id":"g1_status","events":4,"status":"Running"},
                    {"node_id":"old_node","events":1,"status":"Stopped"}
                ]
            }]}"#,
        )
        .expect("seed");
        let mut run = LiveRun::new();
        run.begin("tdpi:7447", now);
        run.set_hostname("tdpi");
        run.refresh_snapshot_run(&seed.runs[0], now);

        let flows = [flow("flow-coord-1", 2, 0)];
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7447"),
            view: StripView::Expanded,
            selection: Some("flow-coord-1"),
            flows: &flows,
            run: Some(&run),
            state: LiveState::Streaming,
        });
        assert_eq!(
            model.nodes,
            vec![
                "● g1_status · Running · 4 events",
                "○ old_node · Stopped · 1 events",
            ]
        );
    }

    #[test]
    fn strip_renders_rate_and_queue_backlog_in_summary_and_nodes() {
        let now = Instant::now();
        let seed = crate::live_status::parse_snapshot(
            r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[{
                "dataflow_id":"flow-q-1","events":20,
                "nodes":[
                    {"node_id":"g1_status","events":20,"status":"Running","input_rate_hz":10.0,"pending_messages":5}
                ]
            }]}"#,
        )
        .expect("seed");
        let mut run = LiveRun::new();
        run.begin("tdpi:7447", now);
        run.set_hostname("tdpi");
        run.refresh_snapshot_run(&seed.runs[0], now);

        let flows = [flow("flow-q-1", 1, 0)];
        let model = StripModel::build(StripInputs {
            address: Some("tdpi:7447"),
            view: StripView::Expanded,
            selection: Some("flow-q-1"),
            flows: &flows,
            run: Some(&run),
            state: LiveState::Streaming,
        });
        assert_eq!(model.summary, "1 node · no failures · backlog 5");
        assert_eq!(
            model.nodes,
            vec!["● g1_status · Running · 10.0/s · queue 5 · 20 events"]
        );
    }
}
