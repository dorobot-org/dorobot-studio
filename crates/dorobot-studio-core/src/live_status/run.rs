//! 实时板端订阅的数据层：把 `dora run --log-format json` 的 stdout 行流读成
//! 节点状态与日志。
//!
//! 这一层放在 `dorobot-studio-core` 里，而不是某个插件里：多个业务页要看的
//! 是同一条板端运行，一条 `host:port` 只应有一条连接（见 [`super::feed`]）。
//! 数据层只认链路本身，不认识任何界面控件，因此可以在没有窗口的测试里跑。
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

use super::model::{LogLine, MAX_LOG_LINES};
use serde_json::Value;
use std::{
    io::{self, Read},
    net::{TcpStream, ToSocketAddrs},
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
    /// 节点表里显示的状态词，与导出记录的 `status` 字段同形。
    pub fn status(self) -> &'static str {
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
    /// 4. **“mismatch” 出现在别的词里不算**。配置自述行
    ///    `[echo] run_id=… inject_mismatch=False` 说的是「这次**不**注入错位」，
    ///    恰恰是健康的证据。只按子串找，会把这条自述当成故障，让健康的那条并行
    ///    运行凭空多出一个错误——真实双流联调里就撞到过。
    ///
    /// 因此顺序是：先找带具体取值的行（`mismatch on [...]` / `mismatch_on=[...]`），
    /// 再找非源码行，最后才退回第一条含 mismatch 的行。候选行的判定见
    /// [`mentions_mismatch`]（独立成词）与 [`is_concrete_mismatch`]（写出了字段名）。
    pub fn mismatch_line(&self) -> Option<String> {
        let candidates: Vec<&str> = self
            .message
            .lines()
            .map(str::trim)
            // 两种接受方式：独立成词地提到 mismatch，或者写出了具体字段名
            // （`mismatch_on=[…]` 里的下划线让词边界判不出来，但那条恰恰是铁证）。
            .filter(|line| !line.is_empty() && (mentions_mismatch(line) || is_concrete_mismatch(line)))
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

/// 这一行里是否**独立成词**地提到 mismatch。
///
/// 落在标识符里的 `mismatch` 不算：
///
/// - `inject_mismatch=False`：这是 `inject_mismatch` 这个配置项，说的是「不注入
///   错位」，健康运行自己的自述。
/// - `mismatch_on=[...]`：虽然紧跟 `_`，但它已经把具体字段名写出来了，由
///   [`is_concrete_mismatch`] 单独判定，所以这里刻意不认。
///
/// 换句话说：这个词必须左右都不是标识符字符（字母、数字、下划线），才是真的在
/// 说「值对不上」。
fn mentions_mismatch(line: &str) -> bool {
    const WORD: &str = "mismatch";
    let lower = line.to_ascii_lowercase();
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut from = 0usize;
    while let Some(offset) = lower[from..].find(WORD) {
        let start = from + offset;
        let end = start + WORD.len();
        let before = lower[..start].chars().next_back();
        let after = lower[end..].chars().next();
        if !before.is_some_and(ident) && !after.is_some_and(ident) {
            return true;
        }
        from = end;
    }
    false
}

/// 这一行是否已经把 mismatch 的**实际字段名**写出来了。
///
/// `mismatch on ['correlation_id']`（节点与 daemon 的最终报错）与
/// `mismatch_on=['correlation_id']`（sink 自己打印的 FAIL 行）都算；而
/// `… mismatch on {mismatch}` 里的 `{mismatch}` 是模板占位符，不算。
fn is_concrete_mismatch(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(offset) = lower[from..].find("mismatch") {
        let start = from + offset;
        let tail = &lower[start + "mismatch".len()..];
        // `mismatch on [...]`、`mismatch_on=[...]`、`mismatch_on = [...]` 三种
        // 写法都写了具体字段名；`mismatch on {mismatch}` 是模板（`{` 开头），不算。
        if tail.starts_with(" on [") || tail.starts_with("_on=[") || tail.starts_with("_on = [") {
            return true;
        }
        from = start + "mismatch".len();
    }
    false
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
/// 一行输入的分类。共享订阅要把「信封」和「某条 flow 的事件」分流到不同地方，
/// 所以分类结果对外可见。
pub enum Incoming {
    /// 中继信封（`hello` / `heartbeat` / `notice`）。
    Envelope(Envelope),
    /// 一条可解析的 `dora` 日志记录。
    Event(Box<LiveEvent>),
    /// 无法识别的字节。
    Junk,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Envelope {
    Hello { host: Option<String>, source: Option<String> },
    Heartbeat,
    Notice(String),
    /// 带本协议 `schema` 但 `kind` 不认识：不算有效输入，也不当日志。
    UnknownKind,
}

/// 一次实时订阅（或其中一条 flow）的全部事实。这里没有快照文件，所有内容都
/// 来自链路上收到的事件。
///
/// 可以克隆：共享订阅里一个观察者拿到的是它关注那条 flow 的一份私有副本，
/// 因此界面读数据时不会和读取 socket 的线程抢同一把锁。
#[derive(Clone, Debug)]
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
    /// 内容版本号：每次有效输入就加一。面板据此决定要不要重算界面文字，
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

    /// 记下中继 `hello` 声明的主机名。
    ///
    /// 共享订阅里，一条 flow 的视图往往在 `hello` 之后才建立（第一条事件到达时
    /// 才知道有这条 flow）；`hello` 本身没有 flow 字段，所以由连接层把已经收到
    /// 的主机名转抄过来，而不是让每个 flow 的视图各猜一次。
    pub fn set_hostname(&mut self, host: &str) {
        if !host.trim().is_empty() {
            self.hostname = Some(host.trim().to_string());
        }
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
            Incoming::Envelope(envelope) => self.feed_envelope(&envelope, now),
            Incoming::Event(event) => self.feed_event(*event, now),
            Incoming::Junk => {
                // 关键：不刷新 `last_input`，junk 不能把链路“保活”。
                self.penalise(format!("无法解析的中继数据 · {}", clip(raw, 160)));
                false
            }
        }
    }

    /// 交给本次订阅一条**已经分类过**的信封。返回是否算有效输入。
    ///
    /// 共享订阅层必须先分类才能把事件分流到各自的 flow，所以它不会再让这里
    /// 重新解析同一行；这条入口就是给它用的。语义与 [`Self::accept_line`] 完全
    /// 一致：合法信封保活，`unknown` 的 kind 只提示不保活。
    pub fn feed_envelope(&mut self, envelope: &Envelope, now: Instant) -> bool {
        match envelope {
            Envelope::UnknownKind => {
                // 带我们的 schema 但 kind 不认识：不保活，提示一次。
                self.penalise("中继信封的 kind 不认识 · 已忽略".into());
                return false;
            }
            Envelope::Hello { host, source } => {
                self.mark_input(now);
                if let Some(host) = host {
                    self.hostname = Some(host.clone());
                }
                if let Some(source) = source {
                    self.note(format!("board relay · {source}"));
                }
            }
            Envelope::Heartbeat => self.mark_input(now),
            Envelope::Notice(message) => {
                self.mark_input(now);
                if !message.trim().is_empty() {
                    self.note(message.clone());
                }
            }
        }
        self.generation += 1;
        true
    }

    /// 把信封里的**链路事实**同步给一条 flow 视图。
    ///
    /// 一条连接上同时跑着多条运行，心跳证明的是「这条连接还在」，不是「这次运行
    /// 还在。所以这里只同步主机名与存活时间，**不**增加该 flow 的记录条数、也
    /// **不**把链路的 notice 复制进每一次运行（告警属于链路，复制过去会让用户
    /// 以为三条运行各出了一次问题）。
    ///
    /// 不认识的 kind 同样不保活，与 [`Self::feed_envelope`] 一致。
    pub fn observe_envelope(&mut self, envelope: &Envelope, now: Instant) {
        match envelope {
            Envelope::Hello { host, .. } => {
                self.touch(now);
                if let Some(host) = host {
                    self.hostname = Some(host.clone());
                }
            }
            Envelope::Heartbeat | Envelope::Notice(_) => self.touch(now),
            Envelope::UnknownKind => return,
        }
        self.generation += 1;
    }

    /// 交给本次订阅一条**已经解析过**的日志记录。调用方负责保证它属于这
    /// 条订阅的 flow——共享订阅按 flow 分桶，读到这里的事件不会串流。
    pub fn feed_event(&mut self, event: LiveEvent, now: Instant) -> bool {
        self.mark_input(now);
        self.on_event(event);
        self.generation += 1;
        true
    }

    /// 链路被对端关闭或读失败时由连接层调用：内容保留，状态改成不实时。
    pub fn closed(&mut self, reason: impl Into<String>) {
        self.disconnect(reason);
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
        self.valid_lines += 1;
        self.touch(now);
    }

    /// 只刷新「这条链路还活着」，不增加任何计数。
    ///
    /// 共享订阅里，信封（心跳、notice）属于**整条连接**；把它们也算进某一次运行
    /// 的条数，会让「这条运行收到多少条记录」虚高，而那个数字正是用户拿来判断
    /// 「它还在动吗」的依据。
    fn touch(&mut self, now: Instant) {
        self.last_input = Some(now);
        if !matches!(self.state, LiveState::Streaming) {
            self.state = LiveState::Streaming;
        }
    }

    /// 记一行**无法解析**的字节。共享订阅层自己分流，需要的是记账而不是解析，
    /// 所以给它一条直接入口；语义与 `accept_line` 的 junk 分支一致：只计数、
    /// 只留前几条原文，绝不刷新存活时间。
    pub fn penalise_junk(&mut self, raw: &str) {
        self.total_lines += 1;
        self.penalise(format!("无法解析的中继数据 · {}", clip(raw, 160)));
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

        // 一条 mismatch **事实**需要证据说明值确实对不上，只有两种：
        //
        // 1. 行里已经写出具体字段名（`mismatch on ['correlation_id']`）。
        // 2. 这是 daemon 的权威失败记录（`exited with code N`），正文里提到了
        //    mismatch——节点因此退出了。
        //
        // 其余的「提到 mismatch」只是配置叙述：失败那条流里的
        // `[echo] inject mismatch seq=0`（在说它注入了错位，还没验），健康那条流
        // 里的 `inject_mismatch=False`（在说不注入）。它们都不构成故障，尤其不能
        // 让健康流继承一条错误。
        if let Some(line) = event.mismatch_line() {
            if event.is_node_exit() || is_concrete_mismatch(&line) {
                self.mismatch = Some(line);
            }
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

}

/// 把一行原始字节分类。中继信封要求 `schema` 与 [`PROTOCOL`] 完全相等。
///
/// 共享订阅层用它来决定：信封给所有观察者，事件只给对应 flow，垃圾字节只计数。
pub fn classify(raw: &str) -> Incoming {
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
    /// 半行缓冲溢出过一次：对端大概没在发 NDJSON。由调用方取走并记一笔。
    overflowed: bool,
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
                        overflowed: false,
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
        let read = self.read_lines(|line| {
            run.accept_line(line, now);
        });
        if std::mem::take(&mut self.overflowed) {
            run.note_overflow();
        }
        read
    }

    /// 取走「半行缓冲溢出」这件事，取走后清零。共享订阅的泵线程用它记账。
    pub fn take_overflow(&mut self) -> bool {
        std::mem::take(&mut self.overflowed)
    }

    /// 把目前可读的数据读完，**每一行**原样交给 `sink`。
    ///
    /// 共享订阅层要把不同的行交给不同的 flow，所以读取与解释必须能分开：
    /// 这里只管切行（含半行缓冲、对端关闭时交出尾巴），怎么处理交给调用方。
    /// `Ok(n)` 是本次读到的字节数（0 表示暂无新数据，不是关闭）；`Err` 表示
    /// 链路结束，调用方应转成一次断开。
    pub fn read_lines(&mut self, mut sink: impl FnMut(&str)) -> io::Result<usize> {
        let mut chunk = [0u8; 8192];
        let mut total = 0usize;
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    // 对端关闭：先把缓冲里没换行的尾巴交出去，再报断开。
                    self.flush_tail(&mut sink);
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
                    self.flush_tail(&mut sink);
                    return Err(error);
                }
            }
            if total >= MAX_READ_PER_POLL {
                break;
            }
        }
        self.drain_lines(&mut sink);
        Ok(total)
    }

    fn drain_lines(&mut self, sink: &mut impl FnMut(&str)) {
        let mut start = 0usize;
        while let Some(offset) = self.buffer[start..].iter().position(|byte| *byte == b'\n') {
            let end = start + offset;
            let line = String::from_utf8_lossy(&self.buffer[start..end]).into_owned();
            sink(&line);
            start = end + 1;
        }
        if start > 0 {
            self.buffer.drain(0..start);
        }
        // 缓冲溢出只说明对端没在发 NDJSON：丢弃并让界面看见，不无限增长。
        if self.buffer.len() > MAX_BUFFER {
            self.buffer.clear();
            self.overflowed = true;
        }
    }

    fn flush_tail(&mut self, sink: &mut impl FnMut(&str)) {
        if self.buffer.is_empty() {
            return;
        }
        let line = String::from_utf8_lossy(&self.buffer).into_owned();
        self.buffer.clear();
        sink(&line);
    }
}

/// 板端地址。只做解析；没有凭据、没有 URL scheme。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

impl Address {
    /// 地址只写主机与端口。带 scheme 的 URL（`tcp://tdpi:7401`）被拒绝，而不是
    /// 把 `tcp://tdpi` 当成主机名去解析——那只会得到一句难懂的 DNS 错误。
    pub fn parse(text: &str) -> Option<Self> {
        let parsed = Self::parse_raw(text)?;
        (!parsed.host.contains(['/', ' ', '\t'])).then_some(parsed)
    }

    fn parse_raw(text: &str) -> Option<Self> {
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
    const SINK_STDOUT: &str = include_str!("../../tests/fixtures/live/sink-stdout.jsonl");
    const SINK_RAISE: &str = include_str!("../../tests/fixtures/live/sink-raise.jsonl");
    const DAEMON_DEBUG: &str = include_str!("../../tests/fixtures/live/daemon-debug.jsonl");
    const DAEMON_ERROR: &str = include_str!("../../tests/fixtures/live/daemon-error.jsonl");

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
    fn the_failed_node_and_its_correlation_error_survive_in_the_run() {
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

        // 日志与离线导出的 `logs.txt` 同形：界面两条来源显示同样的话。
        let raw: Vec<&str> = run
            .logs()
            .iter()
            .filter(|line| line.from_node("f071_sink"))
            .map(|line| line.raw.as_str())
            .collect();
        assert!(
            raw.iter().any(|line| line.contains("07:29:10 stdout f071_sink: [sink] FAIL")),
            "{raw:?}"
        );
        assert!(
            raw.iter().any(|line| line.contains("exited with code 1")),
            "权威失败行也要进日志：{raw:?}"
        );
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
        assert!(!run.nodes().iter().any(|row| row.health() == LiveHealth::Failed));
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
        assert!(run.nodes().iter().any(|row| row.health() == LiveHealth::Failed));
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
    fn a_live_node_only_reports_what_the_daemon_actually_said() {
        // 板端只转发日志：没有 pid、没有 cpu、没有重启次数。这些读数的界面
        // 文字（unknown 而不是 0）在节点状态插件的投影测试里核对；这里确认
        // 数据层根本没有可被误读成「观测到 0」的字段，也没有替它们编值。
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
        let node = &run.nodes()[0];
        assert_eq!(node.node, "f071_sink");
        assert_eq!(node.health(), LiveHealth::Failed);
        assert_eq!(node.exit_code, Some(1), "退出码是 daemon 明说的");
        assert_eq!(run.mismatch().map(|m| m.contains("correlation_id")), Some(true));
        // 复原出来的节点行在节点状态插件里只有这些字段可填（见
        // `plugins/node_status/src/lib.rs` 的投影），没有 pid/cpu/memory/restarts。
        assert_eq!(run.nodes().len(), 1);
    }

    #[test]
    fn a_config_echo_saying_no_injection_is_not_a_mismatch() {
        // 真实双流夹具里健康那条运行只有这一行：
        // `[echo] run_id=f072-multi-qkz4Mlsr-b inject_mismatch=False`。
        // 它说的是「这次不注入错位」，是健康的自述。把它当成故障，健康流就会凭空
        // 多出一条错误——联调时正是这条断言挂了。
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", Instant::now());
        run.accept_line(
            &event(
                "f071_echo",
                "flow-b",
                "stdout",
                None,
                "[echo] run_id=f072-multi-qkz4Mlsr-b inject_mismatch=False",
            ),
            Instant::now(),
        );
        assert_eq!(run.mismatch(), None, "配置自述不是故障");
        assert_eq!(run.nodes().len(), 1);
        assert_eq!(run.nodes()[0].health(), LiveHealth::Unknown, "也不能把节点判成失败");
    }

    #[test]
    fn an_injection_echo_alone_does_not_establish_a_mismatch() {
        // 失败那条流里也有 `[echo] inject mismatch seq=0`：它在说「我注入了错位」，
        // 还没验。真正的故障证据是 sink 的 FAIL 行与 daemon 的退出记录。
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", Instant::now());
        for seq in 0..3 {
            run.accept_line(
                &event("f071_echo", "flow-a", "stdout", None, &format!("[echo] inject mismatch seq={seq}")),
                Instant::now(),
            );
        }
        assert_eq!(run.mismatch(), None, "注入自述本身不是「值对不上」");
    }

    #[test]
    fn a_mismatch_is_still_reported_when_the_values_really_differ() {
        // 收紧之后不能把真故障一起丢掉：具体取值行与权威退出记录都仍要说出来。
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", Instant::now());
        run.accept_line(
            &event(
                "f071_sink",
                "flow-a",
                "stdout",
                None,
                "[sink] FAIL seq=0 mismatch_on=['correlation_id']",
            ),
            Instant::now(),
        );
        assert_eq!(
            run.mismatch(),
            // `mismatch()` 借出本体的 `&str`，这里就按借出的形状比。
            Some("[sink] FAIL seq=0 mismatch_on=['correlation_id']")
        );

        // 再来一条只有注入自述的运行：仍不得被它顶掉或伪造。
        let mut other = LiveRun::new();
        other.begin("tdpi:7401", Instant::now());
        other.accept_line(
            &event("f071_echo", "flow-b", "stdout", None, "[echo] inject mismatch seq=0"),
            Instant::now(),
        );
        assert_eq!(other.mismatch(), None);
    }

    #[test]
    fn the_word_mismatch_inside_an_identifier_is_ignored() {
        assert!(!mentions_mismatch("inject_mismatch=False"));
        assert!(!mentions_mismatch("[echo] run_id=x inject_mismatch=True"));
        assert!(mentions_mismatch("mismatch on ['correlation_id']"));
        assert!(mentions_mismatch("[echo] inject mismatch seq=0"));
        // 具体取值那种写法由 `is_concrete_mismatch` 认，词边界不认是刻意的。
        assert!(!mentions_mismatch("mismatch_on=['correlation_id']"));
        assert!(is_concrete_mismatch("mismatch_on=['correlation_id']"));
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
