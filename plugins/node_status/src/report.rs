//! 由 [`ExportRecord`] 派生界面上要显示的文字。
//!
//! 这里是纯函数，面板只负责把结果写到对应控件。这样「来源、离线状态、
//! 失败节点、可见日志」都能在没有窗口的单元测试里核对。

use dorobot_studio_core::live_status::{LiveRun, LiveState};
use crate::record::{ExportRecord, NodeHealth, MAX_LOG_LINES, MAX_NODE_ROWS};

/// 界面上显示的一行日志：`16:29:27 stdout f071_sink: [sink] ...`
pub fn log_text(record: &ExportRecord, node_filter: Option<&str>) -> String {
    let mut lines: Vec<&str> = record
        .logs
        .iter()
        .filter(|line| match node_filter {
            Some(node) => line.from_node(node),
            None => true,
        })
        .map(|line| line.raw.as_str())
        .collect();
    if lines.is_empty() {
        return match node_filter {
            Some(node) => format!("No log lines recorded for {node}."),
            None => "No log lines in this record.".into(),
        };
    }
    if lines.len() > MAX_LOG_LINES {
        lines = lines.split_off(lines.len() - MAX_LOG_LINES);
    }
    lines.join("\n")
}

/// 来源行：目录、采集时间、主机、coordinator、flow。
pub fn source_line(record: &ExportRecord) -> String {
    let mut parts = vec![format!("Offline export · {}", record.dir.display())];
    if let Some(at) = &record.captured_at {
        parts.push(format!("captured {at}"));
    }
    if let Some(host) = &record.hostname {
        parts.push(format!("host {host}"));
    }
    if let Some(coordinator) = &record.coordinator {
        parts.push(format!("coordinator {coordinator}"));
    }
    parts.join(" · ")
}

/// 明细行：flow、dora 版本、代码版本、tail。
pub fn detail_line(record: &ExportRecord) -> String {
    let mut parts = Vec::new();
    if let Some(flow) = &record.flow {
        parts.push(format!("flow {flow}"));
    }
    if let Some(version) = &record.dora_version {
        parts.push(version.clone());
    }
    if let Some(sha) = &record.code_sha {
        let short: String = sha.chars().take(8).collect();
        parts.push(match record.code_dirty {
            Some(true) => format!("code {short} (dirty)"),
            _ => format!("code {short}"),
        });
    }
    if let Some(tail) = record.tail {
        parts.push(format!("tail {tail}"));
    }
    if let Some(invocation) = &record.invocation {
        parts.push(format!("argv {invocation}"));
    }
    if parts.is_empty() {
        "No metadata in this record.".into()
    } else {
        parts.join(" · ")
    }
}

/// 采集状态：只复述记录自己写的结论，不推断数据流是否通过。
pub fn capture_line(record: &ExportRecord) -> String {
    let status = record.capture_status.as_deref().unwrap_or("unknown");
    let mut text = format!("Capture {status}");
    match record.run_outcome.as_deref() {
        Some(outcome) => text.push_str(&format!(" · run outcome {outcome}")),
        None => text.push_str(" · run outcome not recorded"),
    }
    if record.complete == Some(false) {
        text.push_str(" · export incomplete");
    }
    if !record.failed_commands.is_empty() {
        text.push_str(&format!(
            " · failed commands: {}",
            record.failed_commands.join(", ")
        ));
    }
    if let Some(note) = &record.run_outcome_note {
        text.push_str(&format!(" · {note}"));
    }
    text
}

/// 节点表正文。每行：`● f071_sink   Failed   pid 0 · 0.0% · 0 MB · restarts 0 · 41 logs`
pub fn node_text(record: &ExportRecord) -> String {
    if record.nodes.is_empty() {
        return "No node rows in this record.".into();
    }
    // 只截断表格，不动数据：失败节点判定和日志归属用的是完整列表。
    let shown = record.nodes.len().min(MAX_NODE_ROWS);
    // 每行都去扫全部日志是 O(节点×日志)；先统计一次再查表。
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in &record.logs {
        if let Some(node) = line.node.as_deref() {
            *counts.entry(node).or_insert(0) += 1;
        }
    }
    let mut text = record.nodes[..shown]
        .iter()
        .map(|row| {
            let marker = match row.health() {
                NodeHealth::Running => "●",
                NodeHealth::Failed => "▲",
                NodeHealth::Stopped => "○",
                NodeHealth::Unknown => "?",
            };
            let status = if row.status.trim().is_empty() {
                "unknown".to_owned()
            } else {
                row.status.clone()
            };
            // 空字段一律写 unknown，不写 `—` 也不写 0：`—` 像是排版符号，
            // `0` 会被读成「观测到 0 次」。导出里真写了值的（包括 `"pid": "0"`）
            // 原样显示——那是当时的观测。
            format!(
                "{marker} {node}   {status}   pid {pid} · cpu {cpu} · {memory} · restarts {restarts} · {logs} log lines",
                node = row.node,
                pid = if row.pid.trim().is_empty() { "unknown" } else { row.pid.trim() },
                cpu = if row.cpu.trim().is_empty() { "unknown" } else { row.cpu.trim() },
                memory = if row.memory.trim().is_empty() { "unknown" } else { row.memory.trim() },
                restarts = if row.restarts.trim().is_empty() { "unknown" } else { row.restarts.trim() },
                logs = counts.get(row.node.as_str()).copied().unwrap_or(0),
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    if record.nodes.len() > shown {
        text.push_str(&format!(
            "\n… {} more node(s) not listed here · filter the logs by name to read any of them",
            record.nodes.len() - shown
        ));
    }
    text
}

/// 故障摘要：哪个节点 Failed、它的最后几行日志。没有失败节点时明确说明。
pub fn failure_text(record: &ExportRecord) -> String {
    let failed: Vec<_> = record.failed_nodes().collect();
    if failed.is_empty() {
        return "No node reports a failed status in this record.".into();
    }
    let mut blocks = Vec::new();
    for row in failed {
        // 离线导出里 `"pid": "0"` 是当时真的读到的值，原样显示；只有空值才算
        // 「这一次没有这个读数」。写 unknown 会把观测结果降级成缺失。
        let mut block = format!(
            "▲ {} failed · pid {} · restarts {}",
            row.node,
            if row.pid.trim().is_empty() {
                "unknown"
            } else {
                row.pid.trim()
            },
            if row.restarts.trim().is_empty() {
                "unknown"
            } else {
                row.restarts.trim()
            }
        );
        let tail: Vec<&str> = record
            .logs
            .iter()
            .filter(|line| line.from_node(&row.node))
            .map(|line| line.raw.as_str())
            .collect();
        if tail.is_empty() {
            block.push_str("\n  no log lines recorded for this node");
        } else {
            for line in tail.iter().rev().take(6).rev() {
                block.push_str("\n  ");
                block.push_str(line);
            }
        }
        blocks.push(block);
    }
    blocks.join("\n\n")
}

/// 无数据 / 缺失文件 / 警告的说明；全部为空时返回空串。
pub fn notice_text(record: &ExportRecord) -> String {
    let mut notices = Vec::new();
    if !record.has_data() {
        notices.push(
            "No node rows and no log lines in this record. The export folder may be empty or from an older exporter."
                .to_string(),
        );
    }
    if !record.missing.is_empty() {
        notices.push(format!("Missing: {}", record.missing.join(", ")));
    }
    notices.extend(record.warnings.iter().cloned());
    notices.join("\n")
}

/// 节点下拉/筛选按钮显示的名字；`None` 表示「全部节点」。
pub fn filter_label(node: Option<&str>) -> String {
    match node {
        Some(node) => format!("Logs · {node}"),
        None => "Logs · all nodes".into(),
    }
}

/// 面板标题旁的离线标记，避免被当成实时状态。
pub fn offline_badge() -> &'static str {
    "OFFLINE · imported file"
}

// ---------------------------------------------------------------------------
// 实时订阅的文字
//
// 与离线部分共用同一个 `ExportRecord` 形状，因此节点表、失败卡片、日志区都
// 复用上面的 `node_text` / `failure_text` / `log_text`。这里只负责「这次读数
// 从哪来、还新不新鲜」——也就是绝不能被含糊掉的那几句。
// ---------------------------------------------------------------------------

/// 标题旁的徽标。只有真正在收数据时才写 `LIVE`。
pub fn live_badge(run: &LiveRun) -> &'static str {
    match run.state() {
        LiveState::Idle => offline_badge(),
        LiveState::Connecting => "CONNECTING · no data yet",
        LiveState::Streaming => "LIVE · board relay",
        LiveState::Stalled { .. } => "STALLED · not live",
        LiveState::Disconnected { .. } => "DISCONNECTED · not live",
        // 这既不是「连着」也不是「断了」：这个地址上有好几块板，还没点明看哪块。
        LiveState::NeedsChoice { .. } => "CHOOSE BOARD · not connected yet",
    }
}

/// 来源行：地址、板端主机、flow。
pub fn live_source_line(run: &LiveRun) -> String {
    let mut parts = vec![format!("Board relay · {}", run.target())];
    if let Some(host) = run.hostname() {
        parts.push(format!("host {host}"));
    }
    if let Some(flow) = run.dataflow_id() {
        parts.push(format!("flow {flow}"));
    }
    parts.join(" · ")
}

/// 明细行：收到的区间、行数、以及直接点出 mismatch 的那一行。
pub fn live_detail_line(run: &LiveRun) -> String {
    let mut parts = Vec::new();
    match (run.first_event_at(), run.last_event_at()) {
        (Some(first), Some(last)) if first != last => {
            parts.push(format!("events {first} → {last}"))
        }
        (Some(first), _) => parts.push(format!("events from {first}")),
        _ => parts.push("no events yet".into()),
    }
    parts.push(format!("{} line(s) received", run.total_lines()));
    if let Some(mismatch) = run.mismatch() {
        parts.push(format!("mismatch · {mismatch}"));
    }
    parts.join(" · ")
}

/// 链路状态行。**只有** `Streaming` 会出现 `LIVE` 字样；停滞与断开都必须
/// 明确写出“下面不是实时”。
pub fn live_state_line(run: &LiveRun) -> String {
    match run.state() {
        LiveState::Idle => String::new(),
        LiveState::Connecting => format!(
            "Connecting to {} · no data received yet · nothing below is live",
            run.target()
        ),
        LiveState::Streaming => {
            let mut text = format!("LIVE · receiving from {}", run.target());
            if !run.has_data() {
                text.push_str(" · connected, waiting for the first event");
            }
            text
        }
        LiveState::Stalled { quiet } => format!(
            "STALLED · nothing received for {}s · the relay may have stopped; the readings below are not current",
            quiet.as_secs()
        ),
        LiveState::Disconnected { reason } => format!(
            "DISCONNECTED · {reason} · everything below was received before the link closed and is not live"
        ),
        LiveState::NeedsChoice { sources } => format!(
            "{} boards answer on {} · choose one to watch it · nothing below belongs to any of them yet",
            sources.len(),
            run.target()
        ),
    }
}

/// 中继提示与读取告警。断开后仍要保留，方便回看为什么断了。
pub fn live_notice_text(run: &LiveRun) -> String {
    let mut lines: Vec<String> = run.notices().to_vec();
    lines.extend(run.warnings());
    lines.join("\n")
}
