//! 实时板端订阅：把 `dora run --log-format json` 的 stdout 行流读成节点状态与日志。
//!
//! 数据来源必须显式：用户在面板里输入 `host:port`，PC 主动连接板端由
//! `tools/f072-live-status/live_status.py` 启动的**只读**单向中继。协议
//! `dorobot-live-status/1` 只有板 → PC 一个方向：板端只写、PC 只读，板端不接受
//! 任何指令，因此这里没有远程命令入口，也没有凭据。
//!
//! 中继转发的是 `dora run --log-format json` 的原始记录，每行一个对象，字段见
//! `board-live-shape.jsonl`（板上实际样本）。权威失败信号是 daemon 自己写的：
//! `target: "daemon"` + `level: "ERROR"` + `message: "exited with code N ..."`；
//! 节点自己抛出的 `mismatch on ['correlation_id']` 出现在 `level: "stdout"` 行里。
//!
//! # 三条不许含糊的规则
//!
//! 1. **只有有效输入才算“实时”**。Junk（连错服务、SSH 横幅、半行）既不把
//!    `Connecting` 提升成 `Streaming`，也不刷新存活时间——否则对端乱发字节就能
//!    让界面一直挂着“LIVE”。
//! 2. **按源 flow 隔离**。第一条事件确定 `dataflow_id`；之后来自其它 flow 的
//!    事件只计数、不归入节点表与日志，绝不把另一条流的事件算给第一条流。
//! 3. **不推断**。节点失败只认 daemon 的 `exited with code N`；普通日志行不证明
//!    节点在运行，`pid`/`cpu`/`memory` 在实时链路上没有来源，一律留空显示 `—`。
//!
//! 断开与静默必须能区分，断开后不得再宣称实时：中继每 [`HEARTBEAT_EVERY`] 发一条
//! `heartbeat`，超过 [`STALL_AFTER`] 没有任何**有效**输入即 [`LiveState::Stalled`]；
//! TCP 关闭或读错误即 [`LiveState::Disconnected`]，已收到的内容保留但标为不实时。

use crate::record::{ExportRecord, LogLine, NodeRow, MAX_LOG_LINES};
use serde_json::Value;
use std::{
    io::{self, Read},
    net::{TcpStream, ToSocketAddrs},
    path::PathBuf,
    time::{Duration, Instant},
};

/// 中继与面板约定的协议名。中继自己的行都带这个 `schema`。
pub const PROTOCOL: &str = "dorobot-live-status/1";

/// 中继的默认端口。用户只写主机名时用它，避免“连上了但连错端口”。
pub const DEFAULT_PORT: u16 = 7401;

/// 中继发心跳的间隔（板端脚本同值）。
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);

/// 多久没有任何有效输入就判定链路停滞。取 3 个心跳周期：偶发丢一条不至于误报，
/// 真断线时约 15 秒内就会从“实时”降级。
pub const STALL_AFTER: Duration = Duration::from_secs(15);

/// 建链超时。板子不在时不要卡住界面。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// 单次 `poll` 最多读取的字节数：一帧只花有限时间，帧率不被大流量拖死。
const MAX_READ_PER_POLL: usize = 1024 * 1024;

/// 未成行的半行缓冲上限。超出说明对端没在发 NDJSON（例如连错服务），
/// 丢掉缓冲并记一条提示，而不是无限增长。
const MAX_BUFFER: usize = 1024 * 1024;

/// 节点状态。实时视图能确认的只有两种：
///
/// - `Failed`：daemon 写了 `exited with code N`。
/// - `Unknown`：其余一切。普通日志行**不**证明节点在运行（节点可以先打印再崩，
///   也可能已经退出但日志还在管道里），所以没有 `Running`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveHealth {
    Failed,
    Unknown,
}

impl LiveHealth {
    fn status(self) -> &'static str {
        match self {
            Self::Failed => "Failed",
            Self::Unknown => "Unknown",
        }
    }
}

/// 一个节点在本次订阅里的事实。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveNode {
    pub node: String,
    health: LiveHealth,
    /// daemon 报告的退出码（`exited with code N`）。
    pub exit_code: Option<i32>,
    /// 收到过多少条该节点的事件。
    pub events: usize,
    /// 最近一条事件的时间（`HH:MM:SS`，板端时钟）。
    pub last_at: String,
}

impl LiveNode {
    pub fn health(&self) -> LiveHealth {
        self.health
    }
}

/// 订阅链路的可见状态。只有 `Streaming` 允许界面写“实时”。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveState {
    /// 没有订阅，面板显示离线导入。
    Idle,
    /// 已建立 TCP，但还没收到任何**有效**输入。
    Connecting,
    /// 收到过有效输入且心跳新鲜。
    Streaming,
    /// 曾经连通，但已经静默超过 [`STALL_AFTER`]。
    Stalled { quiet: Duration },
    /// 链路已断（用户断开、TCP 关闭、读错误）。
    Disconnected { reason: String },
}

impl LiveState {
    /// 只有这一种状态允许界面写“实时”。
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Streaming)
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Streaming => "live",
            Self::Stalled { .. } => "stalled",
            Self::Disconnected { .. } => "disconnected",
        }
    }
}

/// 一条 `dora` 日志记录里本面板关心的字段。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveEvent {
    pub dataflow_id: Option<String>,
    pub node_id: Option<String>,
    /// `stdout` / `stderr` 为节点自己写出的行；`ERROR`/`DEBUG`/… 为 daemon 的。
    pub level: String,
    pub target: Option<String>,
    /// 板端时间戳原文（RFC3339，UTC）。
    pub timestamp: Option<String>,
    pub message: String,
}

impl LiveEvent {
    /// 从一行解析。没有 `level` 字段的对象不是日志记录（例如中继信封），返回
    /// `None`，由调用方按信封或 junk 处理。
    pub fn parse(raw: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(raw).ok()?;
        let object = value.as_object()?;
        let level = object.get("level")?.as_str()?.to_string();
        Some(Self {
            dataflow_id: string_field(object, "dataflow_id"),
            node_id: string_field(object, "node_id"),
            level,
            target: string_field(object, "target"),
            timestamp: string_field(object, "timestamp"),
            // 板端可能带终端颜色/光标控制符（daemon 的报错正文会给 TTY 上色）。
            // 在这里一次性剥掉：下游的 match/mismatch 取行、失败卡片、日志区
            // 都从 `message` 派生，剥一次就够，界面与单元测试看到的都是纯文本。
            message: plain(
                object
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ),
        })
    }

    fn is_daemon(&self) -> bool {
        self.target.as_deref() == Some("daemon")
    }

    /// daemon 判定节点异常退出的权威记录。
    ///
    /// 板上样本里它是 `target: "daemon"`, `level: "ERROR"`,
    /// `message: "exited with code 1 with stderr output:\n---…"`。节点自己打印的
    /// `stdout` 行不算，避免把日志正文里的字样当成状态。
    pub fn is_node_exit(&self) -> bool {
        self.is_daemon()
            && self.level.eq_ignore_ascii_case("error")
            && self.message.trim_start().starts_with("exited with code")
    }

    /// 从 `exited with code N` 取退出码。
    pub fn exit_code(&self) -> Option<i32> {
        let rest = self.message.trim_start().strip_prefix("exited with code")?;
        let digits: String = rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        digits.parse().ok()
    }

    /// 消息里真正说明 mismatch 的那一行。
    ///
    /// 取行有三个坑，按严重程度依次是：
    ///
    /// 1. **首行不是原因**。daemon 的多行报错首行是 `exited with code 1 with
    ///    stderr output:`，mismatch 在更下面。
    /// 2. **traceback 里的源码行先出现**。真实样本里先有
    ///    `raise RuntimeError(f"sink verification failed for seq={seq}: mismatch
    ///    on {mismatch}")`，那是模板，字段名根本没填；真正的取值在它后面那行
    ///    `RuntimeError: sink verification failed for seq=0: mismatch on
    ///    ['correlation_id']`。只按“含 mismatch”取第一行，界面上就会显示一句
    ///    带 `{mismatch}` 的源码，等于什么都没说。
    /// 3. **不能因此丢掉现场**。若整段都没有带具体取值的那行，仍要返回一条
    ///    含 mismatch 的行，而不是 None。
    ///
    /// 因此顺序是：先找带具体取值的行（`mismatch on [...]` / `mismatch_on=[...]`），
    /// 再找非源码行，最后才退回第一条含 mismatch 的行。
    pub fn mismatch_line(&self) -> Option<String> {
        let candidates: Vec<&str> = self
            .message
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && line.to_ascii_lowercase().contains("mismatch"))
            .collect();
        candidates
            .iter()
            .copied()
            .find(|line| is_concrete_mismatch(line))
            .or_else(|| candidates.iter().copied().find(|line| !is_source_line(line)))
            .or_else(|| candidates.first().copied())
            .map(str::to_string)
    }

    /// `2026-12-03T07:29:10.264414367Z` → `07:29:10`；格式不认识时返回空串，
    /// 界面不猜测时间。
    pub fn time_of_day(&self) -> String {
        let Some(stamp) = self.timestamp.as_deref() else {
            return String::new();
        };
        let Some((_, rest)) = stamp.split_once('T') else {
            return String::new();
        };
        let clock: String = rest
            .chars()
            .take_while(|c| *c != '.' && *c != 'Z')
            .collect();
        if clock.len() == 8 && clock.matches(':').count() == 2 {
            clock
        } else {
            String::new()
        }
    }
}

/// 这一行是否已经把 mismatch 的**实际字段名**写出来了。
///
/// `mismatch on ['correlation_id']`（节点与 daemon 的最终报错）与
/// `mismatch_on=['correlation_id']`（sink 自己打印的 FAIL 行）都算；而
/// `… mismatch on {mismatch}` 里的 `{mismatch}` 是模板占位符，不算。
fn is_concrete_mismatch(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("mismatch on [") || lower.contains("mismatch_on=[") {
        return true;
    }
    // `mismatch_on = [...]` 这类带空格的写法。
    lower.contains("mismatch_on = [")
}

/// 是否是 traceback 里的源码行（`raise …`、`File "…", line N`、带 `{…}` 的 f-string）。
///
/// 这些行可能含 mismatch 字样，但它们是代码模板，不是这一场的实际取值。
fn is_source_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("raise ")
        || trimmed.starts_with("return ")
        || trimmed.starts_with("File \"")
        || (trimmed.contains('{') && trimmed.contains('}'))
}

fn string_field(object: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !text.is_empty())
}

/// 一行输入被归成什么。只有前三种算“有效输入”，能刷新存活时间。
enum Incoming {
    /// 中继信封（`hello` / `heartbeat` / `notice`）。
    Envelope(Envelope),
    /// 一条可解析的 `dora` 日志记录。
    Event(Box<LiveEvent>),
    /// 无法识别的字节。
    Junk,
}

enum Envelope {
    Hello { host: Option<String>, source: Option<String> },
    Heartbeat,
    Notice(String),
    /// 带本协议 `schema` 但 `kind` 不认识：不算有效输入，也不当日志。
    UnknownKind,
}

/// 一次实时订阅的全部事实。与 [`ExportRecord`] 不同，这里没有快照文件，
/// 所有内容都来自链路上收到的事件。
pub struct LiveRun {
    /// 用户输入的地址原文，界面原样显示。
    target: String,
    /// 中继 `hello` 里声明的板端主机名。
    hostname: Option<String>,
    /// 第一条事件确定的 flow。之后其它 flow 的事件一律不归入。
    dataflow_id: Option<String>,
    state: LiveState,
    started: Option<Instant>,
    last_input: Option<Instant>,
    nodes: Vec<LiveNode>,
    logs: Vec<LogLine>,
    /// 中继 `notice` 与读取告警，界面单独列出。
    notices: Vec<String>,
    /// 最近一条真正的 mismatch 原文。
    mismatch: Option<String>,
    first_event_at: Option<String>,
    last_event_at: Option<String>,
    total_lines: u64,
    /// 有效输入行数（信封 + 事件）。
    valid_lines: u64,
    /// 无法解析的字节行数。
    unparsed: u64,
    /// 属于其它 flow、被隔离掉的事件数。
    foreign_events: u64,
    overflowed: bool,
    /// 内容版本号：每次有效输入就加一。面板据此决定要不要重算 `snapshot()`，
    /// 否则 60fps 下每帧都要克隆几百行日志。
    generation: u64,
}

impl Default for LiveRun {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveRun {
    pub fn new() -> Self {
        Self {
            target: String::new(),
            hostname: None,
            dataflow_id: None,
            state: LiveState::Idle,
            started: None,
            last_input: None,
            nodes: Vec::new(),
            logs: Vec::new(),
            notices: Vec::new(),
            mismatch: None,
            first_event_at: None,
            last_event_at: None,
            total_lines: 0,
            valid_lines: 0,
            unparsed: 0,
            foreign_events: 0,
            overflowed: false,
            generation: 0,
        }
    }

    /// 开始一次新订阅：清空上一次的事实，避免旧故障被当成新流的内容。
    pub fn begin(&mut self, address: &str, now: Instant) {
        let target = address.trim().to_string();
        let mut fresh = Self::new();
        fresh.target = target;
        fresh.state = LiveState::Connecting;
        fresh.started = Some(now);
        *self = fresh;
    }

    /// 回到未订阅状态（面板改用离线导入时调用）。
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    pub fn target(&self) -> &str {
        &self.target
    }
    pub fn hostname(&self) -> Option<&str> {
        self.hostname.as_deref()
    }
    pub fn dataflow_id(&self) -> Option<&str> {
        self.dataflow_id.as_deref()
    }
    pub fn state(&self) -> &LiveState {
        &self.state
    }
    pub fn mismatch(&self) -> Option<&str> {
        self.mismatch.as_deref()
    }
    pub fn first_event_at(&self) -> Option<&str> {
        self.first_event_at.as_deref()
    }
    pub fn last_event_at(&self) -> Option<&str> {
        self.last_event_at.as_deref()
    }
    pub fn total_lines(&self) -> u64 {
        self.total_lines
    }
    pub fn valid_lines(&self) -> u64 {
        self.valid_lines
    }
    pub fn unparsed(&self) -> u64 {
        self.unparsed
    }
    pub fn foreign_events(&self) -> u64 {
        self.foreign_events
    }
    pub fn notices(&self) -> &[String] {
        &self.notices
    }
    pub fn logs(&self) -> &[LogLine] {
        &self.logs
    }
    pub fn nodes(&self) -> &[LiveNode] {
        &self.nodes
    }
    pub fn node_names(&self) -> Vec<String> {
        self.nodes.iter().map(|node| node.node.clone()).collect()
    }
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// 内容版本号，见 `generation` 字段的说明。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 读取过程中发现的问题，原样给界面（与离线记录的 `warnings` 同义）。
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.unparsed > 0 {
            warnings.push(format!(
                "{} 行中继数据无法解析为 hello/heartbeat 或 dora 日志记录",
                self.unparsed
            ));
        }
        if self.foreign_events > 0 {
            warnings.push(format!(
                "{} 条事件来自其它 flow · 已隔离，不计入本条流",
                self.foreign_events
            ));
        }
        if self.overflowed {
            warnings.push("中继缓冲曾溢出 · 部分行已丢弃".into());
        }
        warnings
    }

    /// 面板是否该显示实时视图。`Disconnected` 也算：断线后内容仍在，只是标成不实时。
    pub fn is_active(&self) -> bool {
        !matches!(self.state, LiveState::Idle)
    }

    pub fn has_data(&self) -> bool {
        !self.nodes.is_empty() || !self.logs.is_empty()
    }

    /// 收到一行（不含行尾换行）。返回这一行是否算有效输入。
    ///
    /// 有效输入 = 合法信封（`hello`/`heartbeat`/`notice`）或可解析的日志记录。
    /// 只有有效输入才会把 `Connecting` 提升为 `Streaming` 并刷新存活时间。
    pub fn accept_line(&mut self, raw: &str, now: Instant) -> bool {
        let raw = raw.trim_end_matches('\r').trim();
        if raw.is_empty() {
            return false;
        }
        self.total_lines += 1;

        match classify(raw) {
            Incoming::Envelope(envelope) => {
                self.mark_input(now);
                match envelope {
                    Envelope::Hello { host, source } => {
                        if let Some(host) = host {
                            self.hostname = Some(host);
                        }
                        if let Some(source) = source {
                            self.note(format!("board relay · {source}"));
                        }
                    }
                    Envelope::Heartbeat => {}
                    Envelope::Notice(message) => {
                        if !message.trim().is_empty() {
                            self.note(message);
                        }
                    }
                    Envelope::UnknownKind => {
                        // 带我们的 schema 但 kind 不认识：不保活，提示一次。
                        self.penalise(format!("中继信封的 kind 不认识 · {}", clip(raw, 120)));
                        return false;
                    }
                }
                self.generation += 1;
                true
            }
            Incoming::Event(event) => {
                self.mark_input(now);
                self.on_event(*event);
                self.generation += 1;
                true
            }
            Incoming::Junk => {
                // 关键：不刷新 `last_input`，junk 不能把链路“保活”。
                self.penalise(format!("无法解析的中继数据 · {}", clip(raw, 160)));
                false
            }
        }
    }

    /// 中继心跳（也可由面板在收到 `heartbeat` 信封时直接调用）。
    pub fn heartbeat(&mut self, now: Instant) {
        self.mark_input(now);
        self.generation += 1;
    }

    /// 面板每帧调用：静默超过 [`STALL_AFTER`] 就降级，不再宣称实时。
    pub fn tick(&mut self, now: Instant) {
        if matches!(self.state, LiveState::Idle | LiveState::Disconnected { .. }) {
            return;
        }
        let Some(reference) = self.last_input.or(self.started) else {
            return;
        };
        let quiet = now.saturating_duration_since(reference);
        if quiet >= STALL_AFTER {
            let was_live = !matches!(self.state, LiveState::Stalled { .. });
            self.state = LiveState::Stalled { quiet };
            if was_live {
                self.generation += 1;
            }
        }
    }

    /// 链路断开。已收到的内容保留，状态明确写“不是实时”。
    pub fn disconnect(&mut self, reason: impl Into<String>) {
        if matches!(self.state, LiveState::Idle) {
            return;
        }
        self.state = LiveState::Disconnected {
            reason: reason.into(),
        };
        self.generation += 1;
    }

    /// 缓冲溢出（连错服务、对端不发换行）：清空并留一条提示。
    pub fn note_overflow(&mut self) {
        self.overflowed = true;
        self.generation += 1;
        self.note("中继数据超过 1 MiB 仍无换行 · 已丢弃缓冲 · 对端可能不是 live relay".into());
    }

    /// 记录一次有效输入：刷新存活时间，并把 `Connecting`/`Stalled` 拉回 `Streaming`。
    fn mark_input(&mut self, now: Instant) {
        self.last_input = Some(now);
        self.valid_lines += 1;
        if !matches!(self.state, LiveState::Streaming) {
            self.state = LiveState::Streaming;
        }
    }

    fn penalise(&mut self, message: String) {
        self.unparsed += 1;
        if self.unparsed <= 5 {
            // 只留前几条原文：连错服务时不要把整段无关输出搬进界面。
            self.note(message);
        }
    }

    fn note(&mut self, message: String) {
        if self.notices.len() >= 20 {
            self.notices.remove(0);
        }
        self.notices.push(message);
    }

    fn on_event(&mut self, event: LiveEvent) {
        // 按源 flow 隔离：第一条事件定 flow，之后别人的事件只计数。
        if let Some(id) = event.dataflow_id.as_deref() {
            match self.dataflow_id.as_deref() {
                None => self.dataflow_id = Some(id.to_string()),
                Some(current) if current != id => {
                    self.foreign_events += 1;
                    return;
                }
                Some(_) => {}
            }
        }

        if let Some(stamp) = event.timestamp.clone() {
            if self.first_event_at.is_none() {
                self.first_event_at = Some(stamp.clone());
            }
            self.last_event_at = Some(stamp);
        }

        // 真正的 mismatch 行优先保留：daemon 的多行报错首行不是它。
        if let Some(line) = event.mismatch_line() {
            self.mismatch = Some(line);
        }

        let Some(node_id) = event.node_id.clone() else {
            // daemon 的全局行（coordinator 启停等）：不进节点表，留一条提示。
            if !event.message.trim().is_empty() {
                self.note(format!("{} · {}", event.level, clip(&event.message, 200)));
            }
            return;
        };

        let failed = event.is_node_exit();
        self.touch_node(&node_id, failed, event.exit_code());
        self.push_message(&event, &node_id);
    }

    /// 更新节点事实。只有 daemon 的退出记录能把它标成 `Failed`；
    /// 其余一律保持 `Unknown`——普通日志行不证明节点在运行。
    fn touch_node(&mut self, node: &str, failed: bool, exit_code: Option<i32>) {
        let index = match self.nodes.iter().position(|row| row.node == node) {
            Some(index) => index,
            None => {
                self.nodes.push(LiveNode {
                    node: node.to_string(),
                    health: LiveHealth::Unknown,
                    exit_code: None,
                    events: 0,
                    last_at: String::new(),
                });
                self.nodes.len() - 1
            }
        };
        let row = &mut self.nodes[index];
        row.events += 1;
        if failed {
            row.health = LiveHealth::Failed;
            row.exit_code = exit_code.or(row.exit_code);
        }
    }

    fn push_message(&mut self, event: &LiveEvent, node: &str) {
        let at = event.time_of_day();
        let stream = event.level.to_ascii_lowercase();
        for line in event.message.split('\n') {
            let text = line.trim_end().to_string();
            if text.trim().is_empty() {
                continue;
            }
            // 界面直接显示 `raw`，格式与离线导出同形，两处读起来一致。
            let raw = if at.is_empty() {
                format!("{stream} {node}: {text}")
            } else {
                format!("{at} {stream} {node}: {text}")
            };
            self.logs.push(LogLine {
                at: at.clone(),
                stream: stream.clone(),
                node: Some(node.to_string()),
                text,
                raw,
            });
        }
        if self.logs.len() > MAX_LOG_LINES {
            let drop = self.logs.len() - MAX_LOG_LINES;
            self.logs.drain(0..drop);
        }
        if let Some(last) = self.nodes.iter_mut().find(|row| row.node == node) {
            last.last_at = at;
        }
    }

    /// 转成 [`ExportRecord`]，让失败卡片、节点表、日志区复用同一套渲染。
    ///
    /// `dir` 填的是用户输入的地址，只作为标识；来源行由
    /// `report::live_source_line` 生成，不会被说成 “Offline export”。
    pub fn snapshot(&self) -> ExportRecord {
        let nodes = self
            .nodes
            .iter()
            .map(|row| NodeRow {
                node: row.node.clone(),
                status: row.health.status().to_string(),
                // 实时链路没有这些读数：留空，界面显示 `—`，不编造。
                pid: String::new(),
                cpu: String::new(),
                memory: String::new(),
                restarts: String::new(),
            })
            .collect();
        ExportRecord {
            dir: PathBuf::from(self.target.as_str()),
            schema: None,
            captured_at: None,
            flow: self.dataflow_id.clone(),
            hostname: self.hostname.clone(),
            dora_version: None,
            invocation: None,
            coordinator: None,
            code_sha: None,
            code_dirty: None,
            tail: None,
            capture_status: None,
            run_outcome: None,
            run_outcome_note: None,
            complete: None,
            failed_commands: Vec::new(),
            commands: Vec::new(),
            artifacts: Vec::new(),
            nodes,
            logs: self.logs.clone(),
            present: Vec::new(),
            missing: Vec::new(),
            warnings: self.warnings(),
        }
    }
}

/// 一行输入的分类。中继信封要求 `schema` 与 [`PROTOCOL`] 完全相等。
fn classify(raw: &str) -> Incoming {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return Incoming::Junk;
    };
    let Some(object) = value.as_object() else {
        return Incoming::Junk;
    };

    if let Some(schema) = object.get("schema").and_then(Value::as_str) {
        if schema != PROTOCOL {
            return Incoming::Junk;
        }
        return Incoming::Envelope(match object.get("kind").and_then(Value::as_str) {
            Some("hello") => Envelope::Hello {
                host: string_field(object, "host"),
                source: string_field(object, "source"),
            },
            Some("heartbeat") => Envelope::Heartbeat,
            Some("notice") => Envelope::Notice(plain(
                object
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )),
            _ => Envelope::UnknownKind,
        });
    }

    match LiveEvent::parse(raw) {
        Some(event) => Incoming::Event(Box::new(event)),
        None => Incoming::Junk,
    }
}

fn clip(text: &str, limit: usize) -> String {
    // 先剥控制符再截断：否则一条彩色输出会因为看不见的字节占满额度。
    let plain = plain(text);
    let trimmed = plain.trim();
    let mut out: String = trimmed.chars().take(limit).collect();
    if trimmed.chars().count() > limit {
        out.push('…');
    }
    out
}

/// 去掉终端转义序列与其余 C0 控制符（保留换行与制表）。
///
/// 板端把 `dora run` 的 stderr 转发过来时，daemon 的报错正文可能带着 ANSI：
/// `\x1b[31m`、`\x1b[1m`、OSC 标题、`\x1b[K` 之类。它们既不是数据也不是
/// 排版意图，落到标签里只会变成方块或让截断错位。
///
/// 只处理 ESC 引导的序列（CSI/OSC/DCS/单字符），以及单独的 `\r`；其余可打印
/// 字符一律原样保留——日志正文属于观测证据，不做任何“美化”。
pub(crate) fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI：参数/中间字节，直到 @ ~ 的终止字节。
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                // OSC：直到 BEL 或 ST（ESC \）。
                Some(']') => {
                    while let Some(next) = chars.next() {
                        if next == '\u{7}' {
                            break;
                        }
                        if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // 其余两字节转义（含 DCS `P`、`\` 本身等）。
                Some(_) => {}
                None => {}
            },
            '\r' => {}
            '\u{7}' => {}
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// PC → 板 的只读连接。
///
/// `std::net` + 非阻塞读：面板每帧 `poll` 一次，不需要后台线程，也就没有需要
/// 回收的线程池。写入方向根本没有 open：从建链到关闭只调用 `read`。
pub struct LiveLink {
    stream: TcpStream,
    buffer: Vec<u8>,
}

impl LiveLink {
    /// 解析 `host:port` / `host`（默认 [`DEFAULT_PORT`]）/ `[::1]:port`。
    pub fn connect(address: &str) -> io::Result<Self> {
        let address = Address::parse(address).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("地址需写成 host:port（IPv6 用 [addr]:port）· {}", address.trim()),
            )
        })?;
        let mut last_error = None;
        for socket in (address.host.as_str(), address.port).to_socket_addrs()? {
            match TcpStream::connect_timeout(&socket, CONNECT_TIMEOUT) {
                Ok(stream) => {
                    stream.set_nonblocking(true)?;
                    // 日志行很小，禁 Nagle 让失败现场立刻到达。
                    let _ = stream.set_nodelay(true);
                    return Ok(Self {
                        stream,
                        buffer: Vec::new(),
                    });
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{}:{} 无法解析为可用地址", address.host, address.port),
            )
        }))
    }

    pub fn peer(&self) -> Option<String> {
        self.stream.peer_addr().ok().map(|addr| addr.to_string())
    }

    /// 把目前可读的数据读完并按行交给 `run`。
    ///
    /// `Ok(n)` 表示本次读到的字节数（0 表示暂无新数据，不是关闭）；`Err` 表示
    /// 链路结束，调用方应转成 [`LiveRun::disconnect`]。
    pub fn read_into(&mut self, run: &mut LiveRun, now: Instant) -> io::Result<usize> {
        let mut chunk = [0u8; 8192];
        let mut total = 0usize;
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    // 对端关闭：先把缓冲里没换行的尾巴交出去，再报断开。
                    self.flush_tail(run, now);
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "板端中继关闭了连接",
                    ));
                }
                Ok(read) => {
                    self.buffer.extend_from_slice(&chunk[..read]);
                    total += read;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.flush_tail(run, now);
                    return Err(error);
                }
            }
            if total >= MAX_READ_PER_POLL {
                break;
            }
        }
        self.drain_lines(run, now);
        Ok(total)
    }

    fn drain_lines(&mut self, run: &mut LiveRun, now: Instant) {
        let mut start = 0usize;
        while let Some(offset) = self.buffer[start..].iter().position(|byte| *byte == b'\n') {
            let end = start + offset;
            let line = String::from_utf8_lossy(&self.buffer[start..end]).into_owned();
            run.accept_line(&line, now);
            start = end + 1;
        }
        if start > 0 {
            self.buffer.drain(0..start);
        }
        if self.buffer.len() > MAX_BUFFER {
            self.buffer.clear();
            run.note_overflow();
        }
    }

    fn flush_tail(&mut self, run: &mut LiveRun, now: Instant) {
        if self.buffer.is_empty() {
            return;
        }
        let line = String::from_utf8_lossy(&self.buffer).into_owned();
        self.buffer.clear();
        run.accept_line(&line, now);
    }
}

/// 板端地址。只做解析；没有凭据、没有 URL scheme。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

impl Address {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let Some(rest) = text.strip_prefix('[') {
            let (host, tail) = rest.split_once(']')?;
            let port = match tail {
                "" => DEFAULT_PORT,
                _ => tail.strip_prefix(':')?.parse().ok()?,
            };
            return Some(Self {
                host: host.to_string(),
                port,
            });
        }
        match text.rsplit_once(':') {
            Some((host, port)) if !host.is_empty() => {
                // 未加括号的 IPv6 有歧义，直接拒绝，让用户写清楚。
                if host.contains(':') {
                    return None;
                }
                Some(Self {
                    host: host.to_string(),
                    port: port.parse().ok()?,
                })
            }
            _ => Some(Self {
                host: text.to_string(),
                port: DEFAULT_PORT,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 板上真实样本（`realtime/board-live-shape.jsonl`），逐字节照抄，
    /// 用来证明解析器能读真实输出而不是我编的格式。
    const SINK_STDOUT: &str = include_str!("../tests/fixtures/live/sink-stdout.jsonl");
    const SINK_RAISE: &str = include_str!("../tests/fixtures/live/sink-raise.jsonl");
    const DAEMON_DEBUG: &str = include_str!("../tests/fixtures/live/daemon-debug.jsonl");
    const DAEMON_ERROR: &str = include_str!("../tests/fixtures/live/daemon-error.jsonl");

    fn hello() -> String {
        format!(r#"{{"schema": "{PROTOCOL}", "kind": "hello", "host": "tdpi", "source": "dora run --log-format json"}}"#)
    }
    fn heartbeat() -> String {
        format!(r#"{{"schema": "{PROTOCOL}", "kind": "heartbeat"}}"#)
    }
    fn event(node: &str, flow: &str, level: &str, target: Option<&str>, message: &str) -> String {
        let target = target.map(|t| format!("\"{t}\"")).unwrap_or("null".into());
        // `message` 必须走 JSON 编码再拼进去：真实链路里这些字节是 daemon 的
        // `serde_json` 序列化的，换行写成 `\n`、ESC 写成 `\u001b`。手写双引号
        // 直接内插，一个换行就让整行不是合法 JSON——测试会以为解析器坏了，
        // 实际是夹具本身坏了。
        let message = serde_json::to_string(message).expect("JSON string");
        format!(
            r#"{{"dataflow_id": "{flow}", "node_id": "{node}", "level": "{level}", "target": {target}, "message": {message}, "timestamp": "2026-12-03T07:29:10.000000000Z"}}"#
        )
    }

    #[test]
    fn parses_the_board_sample_verbatim() {
        let stdout = LiveEvent::parse(SINK_STDOUT.trim()).expect("stdout line");
        assert_eq!(stdout.node_id.as_deref(), Some("f071_sink"));
        assert_eq!(stdout.level, "stdout");
        assert_eq!(stdout.target, None);
        assert_eq!(
            stdout.dataflow_id.as_deref(),
            Some("01a23ace-97cf-7260-a9ad-56d03a6f09df")
        );
        assert_eq!(
            stdout.message,
            "[sink] FAIL seq=0 mismatch_on=['correlation_id']"
        );
        assert_eq!(stdout.time_of_day(), "07:29:10");
        assert!(!stdout.is_node_exit(), "节点自己的 stdout 行不是权威失败");

        let error = LiveEvent::parse(DAEMON_ERROR.trim()).expect("daemon error");
        assert!(error.is_node_exit());
        assert_eq!(error.exit_code(), Some(1));
        // 转义换行必须还原：失败现场不能被挤成一行。
        assert!(error.message.lines().count() > 2);
        assert!(error.message.contains("mismatch on ['correlation_id']"));
    }

    #[test]
    fn daemon_debug_stop_is_not_a_failure() {
        let event = LiveEvent::parse(DAEMON_DEBUG.trim()).expect("debug line");
        assert!(event.is_daemon());
        assert!(!event.is_node_exit(), "DEBUG 行不能当失败证据");
        assert_eq!(event.exit_code(), None);
    }

    #[test]
    fn mismatch_line_is_the_real_one_not_the_first_line() {
        // daemon 多行报错的首行是 “exited with code 1 with stderr output:”，
        // 真正说明原因的是下面那行 traceback。
        let error = LiveEvent::parse(DAEMON_ERROR.trim()).unwrap();
        let line = error.mismatch_line().expect("mismatch line");
        assert!(line.contains("mismatch on ['correlation_id']"), "{line}");
        assert!(!line.starts_with("exited with code"), "{line}");

        let stdout = LiveEvent::parse(SINK_STDOUT.trim()).unwrap();
        assert!(stdout
            .mismatch_line()
            .unwrap()
            .contains("mismatch_on=['correlation_id']"));
        let raise = LiveEvent::parse(SINK_RAISE.trim()).unwrap();
        assert!(raise.mismatch_line().unwrap().contains("correlation_id"));
    }

    #[test]
    fn mismatch_line_skips_the_traceback_source_line_with_the_template() {
        // 真实 daemon 报错里，先出现的是源码模板
        //   raise RuntimeError(f"... mismatch on {mismatch}")
        // 再出现实际取值
        //   RuntimeError: ... mismatch on ['correlation_id']
        // 取前者等于给用户看一句没填参数的代码。
        let event = LiveEvent::parse(DAEMON_ERROR.trim()).unwrap();
        let line = event.mismatch_line().expect("mismatch line");
        assert!(
            line.starts_with("RuntimeError:"),
            "应当取最终报错行而不是源码行：{line}"
        );
        assert!(line.contains("['correlation_id']"), "{line}");
        assert!(!line.contains("{mismatch}"), "不能返回带占位符的模板：{line}");
        assert!(!line.trim_start().starts_with("raise "), "{line}");
    }

    #[test]
    fn address_parsing_is_explicit_and_rejects_ambiguous_ipv6() {
        assert_eq!(
            Address::parse("tdpi:7401"),
            Some(Address {
                host: "tdpi".into(),
                port: 7401
            })
        );
        assert_eq!(
            Address::parse("tdpi"),
            Some(Address {
                host: "tdpi".into(),
                port: DEFAULT_PORT
            })
        );
        assert_eq!(
            Address::parse("192.168.1.100:7401"),
            Some(Address {
                host: "192.168.1.100".into(),
                port: 7401
            })
        );
        assert_eq!(
            Address::parse("[::1]:7401"),
            Some(Address {
                host: "::1".into(),
                port: 7401
            })
        );
        assert_eq!(Address::parse("::1"), None, "未加括号的 IPv6 有歧义");
        assert_eq!(Address::parse(""), None);
        assert_eq!(Address::parse("host:notaport"), None);
    }

    #[test]
    fn the_failed_node_and_its_correlation_error_survive_into_the_record() {
        let now = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", now);
        run.accept_line(&hello(), now);
        run.accept_line(SINK_STDOUT.trim(), now);
        run.accept_line(DAEMON_DEBUG.trim(), now);
        run.accept_line(DAEMON_ERROR.trim(), now);

        assert_eq!(run.state(), &LiveState::Streaming);
        assert_eq!(run.hostname(), Some("tdpi"));
        assert_eq!(
            run.dataflow_id(),
            Some("01a23ace-97cf-7260-a9ad-56d03a6f09df")
        );
        assert_eq!(run.first_event_at(), Some("2026-12-03T07:29:10.264414367Z"));

        assert_eq!(run.nodes().len(), 1);
        assert_eq!(run.nodes()[0].node, "f071_sink");
        assert_eq!(run.nodes()[0].health(), LiveHealth::Failed);
        assert_eq!(run.nodes()[0].exit_code, Some(1));

        // mismatch 保留的是真正那一行，不是 daemon 的首行。
        let mismatch = run.mismatch().expect("mismatch");
        assert!(mismatch.contains("mismatch on ['correlation_id']"), "{mismatch}");
        assert!(!mismatch.starts_with("exited with code"), "{mismatch}");

        let snapshot = run.snapshot();
        assert_eq!(snapshot.failed_nodes().count(), 1);
        assert_eq!(snapshot.nodes[0].status, "Failed");
        // 实时没有 pid/cpu：留空由界面显示 `—`，不编造数字。
        assert!(snapshot.nodes[0].pid.is_empty());
        assert!(snapshot.nodes[0].cpu.is_empty());

        let card = crate::report::failure_text(&snapshot);
        assert!(card.contains("▲ f071_sink failed"), "{card}");
        assert!(card.contains("correlation_id"), "{card}");
        let logs = crate::report::log_text(&snapshot, Some("f071_sink"));
        assert!(
            logs.contains("07:29:10 stdout f071_sink: [sink] FAIL"),
            "{logs}"
        );
        assert!(logs.contains("exited with code 1"), "权威失败行也要进日志");
    }

    #[test]
    fn junk_never_keeps_the_link_alive_nor_claims_live() {
        let start = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", start);
        assert_eq!(run.state(), &LiveState::Connecting);

        // 连错服务：SSH 横幅之类。不能变成“实时”。
        assert!(!run.accept_line("SSH-2.0-OpenSSH_9.6", start));
        assert!(!run.accept_line(r#"{"schema":"other/1","kind":"hello"}"#, start));
        assert!(!run.accept_line(r#"{"hello":"world"}"#, start));
        assert_eq!(
            run.state(),
            &LiveState::Connecting,
            "无效输入不得声明实时"
        );
        assert_eq!(run.unparsed(), 3);

        // 而且它们不刷新存活时间：到点必须降级。
        run.tick(start + STALL_AFTER);
        assert!(matches!(run.state(), LiveState::Stalled { .. }));
        assert!(!run.state().is_live());

        // 真正的 hello 才把它拉回实时。
        assert!(run.accept_line(&hello(), start + STALL_AFTER));
        assert!(run.state().is_live());
    }

    #[test]
    fn junk_does_not_extend_liveness_between_valid_beats() {
        let start = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", start);
        run.accept_line(&hello(), start);
        assert!(run.state().is_live());

        // 10 秒后只来 junk：不算保活。
        run.accept_line("not json at all", start + Duration::from_secs(10));
        run.tick(start + Duration::from_secs(16));
        assert!(
            matches!(run.state(), LiveState::Stalled { .. }),
            "junk 不能把链路续命到最后一刻"
        );
    }

    #[test]
    fn stale_link_stops_claiming_live_and_recovers_on_heartbeat() {
        let start = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", start);
        run.accept_line(&hello(), start);
        assert!(run.state().is_live());

        // 14 秒：仍算实时（容忍丢一条心跳）。
        run.tick(start + Duration::from_secs(14));
        assert!(run.state().is_live());

        // 16 秒：降级为停滞。
        run.tick(start + Duration::from_secs(16));
        match run.state() {
            LiveState::Stalled { quiet } => assert_eq!(*quiet, Duration::from_secs(16)),
            other => panic!("expected stalled, got {other:?}"),
        }

        // 心跳立刻恢复。
        run.accept_line(&heartbeat(), start + Duration::from_secs(17));
        assert!(run.state().is_live());
    }

    #[test]
    fn connecting_without_any_valid_data_also_stalls() {
        let start = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", start);
        run.tick(start + STALL_AFTER);
        assert!(matches!(run.state(), LiveState::Stalled { .. }));
        assert!(!run.state().is_live());
    }

    #[test]
    fn events_from_another_flow_are_isolated_not_attributed() {
        let now = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", now);
        run.accept_line(&hello(), now);
        run.accept_line(
            &event(
                "f071_sink",
                "flow-a",
                "stdout",
                None,
                "[sink] FAIL seq=0 mismatch_on=['correlation_id']",
            ),
            now,
        );
        // 另一条流的事件：不得进入节点表/日志。
        run.accept_line(
            &event("f071_echo", "flow-b", "stdout", None, "hello from b"),
            now,
        );
        run.accept_line(
            &event("f071_sink", "flow-b", "ERROR", Some("daemon"), "exited with code 9"),
            now,
        );

        assert_eq!(run.dataflow_id(), Some("flow-a"));
        assert_eq!(run.node_names(), vec!["f071_sink".to_string()]);
        assert_eq!(run.foreign_events(), 2);
        // 别的流的 exit 不得把本流节点标成失败，也不得写进日志。
        assert_ne!(run.nodes()[0].health(), LiveHealth::Failed);
        assert!(run.logs().iter().all(|line| !line.raw.contains("from b")));
        assert!(run
            .warnings()
            .iter()
            .any(|w| w.contains("其它 flow")), "隔离要能被看见");
    }

    #[test]
    fn ordinary_log_lines_never_imply_running() {
        let now = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", now);
        run.accept_line(&event("f071_echo", "flow-a", "stdout", None, "tick"), now);
        assert_eq!(run.nodes().len(), 1);
        assert_eq!(
            run.nodes()[0].health(),
            LiveHealth::Unknown,
            "普通日志行不证明节点在运行"
        );
        assert_eq!(run.snapshot().nodes[0].status, "Unknown");
    }

    #[test]
    fn disconnect_keeps_what_was_received_but_marks_it_not_live() {
        let now = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", now);
        run.accept_line(SINK_STDOUT.trim(), now);
        run.accept_line(DAEMON_ERROR.trim(), now);
        run.disconnect("板端中继关闭了连接");
        assert!(run.is_active(), "断线后内容仍要显示");
        assert!(run.has_data());
        assert!(!run.state().is_live());
        assert_eq!(run.state().label(), "disconnected");
        assert_eq!(run.snapshot().failed_nodes().count(), 1);
    }

    #[test]
    fn a_new_subscription_never_shows_the_previous_runs_failure() {
        let now = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", now);
        run.accept_line(DAEMON_ERROR.trim(), now);
        assert!(run.has_data());
        run.begin("tdpi:7401", now);
        assert!(!run.has_data(), "换流前必须清空，旧故障不能冒充新流");
        assert_eq!(run.state(), &LiveState::Connecting);
        assert_eq!(run.mismatch(), None);
    }

    #[test]
    fn log_lines_are_capped_keeping_the_tail() {
        let now = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", now);
        run.accept_line(&hello(), now);
        for index in 0..(MAX_LOG_LINES + 50) {
            run.accept_line(
                &event("f071_sink", "flow-a", "stdout", None, &format!("line {index}")),
                now,
            );
        }
        assert_eq!(run.logs().len(), MAX_LOG_LINES);
        assert!(run.logs()[MAX_LOG_LINES - 1]
            .raw
            .contains(&format!("line {}", MAX_LOG_LINES + 49)));
    }

    #[test]
    fn generation_advances_only_on_valid_input() {
        let now = Instant::now();
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", now);
        let start = run.generation();
        run.accept_line("garbage", now);
        assert_eq!(run.generation(), start, "junk 不该触发重算");
        run.accept_line(&hello(), now);
        assert!(run.generation() > start);
    }

    /// 真的走一遍 TCP：本机监听 → 连接 → 分片写入 → 按行消费。
    ///
    /// 用真实 socket 而不是打桩，是因为最容易出错的是「半行」「粘包」「EOF 前
    /// 最后一行的尾巴」这些纯逻辑测不到的地方。
    #[test]
    fn link_consumes_ndjson_from_a_real_socket_and_survives_partial_lines() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let board = thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            // 故意把 payload 拆成两段，并在中间插入 CRLF。
            let payload = format!(
                "{}\r\n{}\n{}",
                hello(),
                SINK_STDOUT.trim(),
                DAEMON_ERROR.trim()
            );
            let (head, tail) = payload.split_at(payload.len() / 2);
            socket.write_all(head.as_bytes()).unwrap();
            socket.flush().unwrap();
            thread::sleep(Duration::from_millis(30));
            socket.write_all(tail.as_bytes()).unwrap();
            socket.flush().unwrap();
            thread::sleep(Duration::from_millis(30));
            // 不写换行就关闭：最后一条必须仍然被交付。
        });

        let mut link = LiveLink::connect(&format!("127.0.0.1:{port}")).expect("connect");
        let mut run = LiveRun::new();
        run.begin(&format!("127.0.0.1:{port}"), Instant::now());

        let mut closed = false;
        for _ in 0..200 {
            match link.read_into(&mut run, Instant::now()) {
                Ok(_) => thread::sleep(Duration::from_millis(5)),
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        board.join().unwrap();
        assert!(closed, "对端关闭后必须报断开，不能继续宣称实时");

        assert_eq!(run.hostname(), Some("tdpi"), "hello 信封要认得出来");
        assert_eq!(run.nodes().len(), 1);
        assert_eq!(run.nodes()[0].health(), LiveHealth::Failed);
        assert_eq!(run.nodes()[0].exit_code, Some(1));
        assert_eq!(run.unparsed(), 0, "三行都要解析成功");
        run.disconnect("测试结束");
        assert!(!run.state().is_live());
        assert!(run.has_data(), "断线后已收到的故障仍然可见");
    }

    #[test]
    fn ansi_escapes_never_reach_the_labels() {
        // daemon 的报错正文在 TTY 下会带上颜色与光标控制符。它们不是数据：
        // 落到标签里会变成方块，也会让 mismatch 取行与截断错位。
        let colored = "\u{1b}[31mRuntimeError: sink verification failed for seq=0: \
             mismatch on ['correlation_id']\u{1b}[0m\u{1b}[K";
        let raw = event("f071_sink", "flow-1", "ERROR", Some("daemon"), colored);
        let parsed = LiveEvent::parse(&raw).expect("日志记录");
        assert!(
            !parsed.message.contains('\u{1b}'),
            "message 里不该留转义序列：{:?}",
            parsed.message
        );
        assert!(parsed.message.contains("correlation_id"));
        assert_eq!(
            parsed.mismatch_line().as_deref(),
            Some("RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']")
        );

        // OSC 标题（ESC ] ... BEL）与单独的 CR 也一起剥掉，换行保留。
        assert_eq!(plain("\u{1b}]0;title\u{7}a\rb"), "ab");
        assert_eq!(plain("one\ntwo"), "one\ntwo");
    }

    #[test]
    fn a_live_board_never_claims_a_restart_count_it_was_not_told() {
        // 板端只转发日志，没有重启次数。写成 `0 restarts` 等于把「没观测到」
        // 说成「观测到 0 次」；节点表与故障卡必须一致地写 unknown。
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", Instant::now());
        run.accept_line(&hello(), Instant::now());
        run.accept_line(
            &event(
                "f071_sink",
                "flow-1",
                "ERROR",
                Some("daemon"),
                "exited with code 1 with stderr output:\nRuntimeError: mismatch on ['correlation_id']",
            ),
            Instant::now(),
        );
        let record = run.snapshot();
        let table = crate::report::node_text(&record);
        assert!(table.contains("restarts unknown"), "{table}");
        assert!(!table.contains("restarts 0"), "{table}");
        let failure = crate::report::failure_text(&record);
        assert!(failure.contains("restarts unknown"), "{failure}");
        assert!(!failure.contains("0 restarts"), "{failure}");
        assert!(!failure.contains("pid 0"), "pid 未知要写 unknown：{failure}");
    }

    #[test]
    fn connect_to_a_closed_port_fails_instead_of_hanging() {
        // 端口 1 基本不可能有人监听；关键是它要立刻返回错误而不是卡住界面。
        match LiveLink::connect("127.0.0.1:1") {
            Ok(_) => panic!("必须失败"),
            Err(error) => assert!(!error.to_string().is_empty()),
        }
    }
}
