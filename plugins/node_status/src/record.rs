//! 读取 `dorobot status --export` 生成的运行记录目录。
//!
//! 记录 schema 为 `dorobot-run-record/1`，一次采集写出这些文件：
//!
//! - `meta.json`：采集元数据（时间、flow、主机、coordinator、代码版本、tail 行数）
//! - `summary.json`：采集命令的结果（`capture_status`、`run_outcome`、失败命令）
//! - `nodes.txt`：`dora node list` 的 NDJSON，每行一个节点
//! - `logs.txt`：`dora logs --all-nodes` 的尾部，`HH:MM:SS stream node: text`
//! - `commands.json`：每条采集命令的 argv、返回码与耗时
//! - `artifacts.json`：文件清单（字节数与 sha256）
//! - `dora-version.txt`：采集时的 dora-cli 版本
//!
//! 这一层只读取和解释文件，不接触界面，也不推断数据流是否通过：导出器本身
//! 明确声明 `run_outcome = not_evaluated`，判定要看记录里的 sink 输出。

use serde_json::Value;
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

/// 导出器写进 `meta.json` 的 schema 标识。
pub const RECORD_SCHEMA: &str = "dorobot-run-record/1";

/// 一次导出期望包含的文件；缺失的会作为「无数据」显式列出。
pub const EXPECTED_FILES: [&str; 7] = [
    "meta.json",
    "summary.json",
    "nodes.txt",
    "logs.txt",
    "commands.json",
    "artifacts.json",
    "dora-version.txt",
];

/// 单个文件的读取上限。真实记录都在几十 KB 量级；设限是为了让选错目录
/// （例如整盘、日志库）时仍然快速失败而不是把界面拖死。
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

use dorobot_studio_core::live_status::run::LiveRun;

/// 一行日志与行数上限都来自共享的数据层：离线导入和实时订阅显示的是同一种
/// 记录，不该有两份定义各说各话。
pub use dorobot_studio_core::live_status::model::{LogLine, MAX_LOG_LINES};

/// 面板最多列出的节点行数；超出部分汇总成一条提示。
pub const MAX_NODE_ROWS: usize = 100;

/// 节点状态取自 `nodes.txt` 的 `status` 字段，原样保留字符串，再映射到枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeHealth {
    Running,
    Failed,
    Stopped,
    /// 记录里出现但不在已知词汇内；界面显示原始字符串。
    Unknown,
}

impl NodeHealth {
    fn parse(status: &str) -> Self {
        match status.trim().to_ascii_lowercase().as_str() {
            "running" => Self::Running,
            "failed" => Self::Failed,
            "stopped" | "stopping" | "exited" => Self::Stopped,
            _ => Self::Unknown,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRow {
    pub node: String,
    /// 原始状态字符串，例如 `Running` / `Failed`。
    pub status: String,
    pub pid: String,
    pub cpu: String,
    pub memory: String,
    pub restarts: String,
    /// 实时输入/事件速率（十分之一 Hz，例如 `100` 表示 `10.0/s`）。
    pub input_rate_tenth_hz: Option<u32>,
    /// coordinator 上报的队列积压（`pending_messages`）。
    pub pending_messages: Option<u64>,
}

impl NodeRow {
    pub fn health(&self) -> NodeHealth {
        NodeHealth::parse(&self.status)
    }

    pub fn format_rate(&self) -> Option<String> {
        self.input_rate_tenth_hz
            .map(|tenth| format!("{}.{}", tenth / 10, tenth % 10))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRecord {
    pub name: String,
    pub returncode: Option<i64>,
    pub timed_out: bool,
    pub error_kind: Option<String>,
}

/// 一次导出目录的只读快照。字段为 `None` 表示该文件缺失或不含该字段。
#[derive(Clone, Debug, Default)]
pub struct ExportRecord {
    pub dir: PathBuf,
    pub schema: Option<String>,
    pub captured_at: Option<String>,
    pub flow: Option<String>,
    pub hostname: Option<String>,
    pub dora_version: Option<String>,
    pub invocation: Option<String>,
    pub coordinator: Option<String>,
    pub code_sha: Option<String>,
    pub code_dirty: Option<bool>,
    pub tail: Option<u64>,
    pub capture_status: Option<String>,
    pub run_outcome: Option<String>,
    pub run_outcome_note: Option<String>,
    pub complete: Option<bool>,
    pub failed_commands: Vec<String>,
    pub commands: Vec<CommandRecord>,
    pub artifacts: Vec<String>,
    pub nodes: Vec<NodeRow>,
    pub logs: Vec<LogLine>,
    /// 已读到并解析的文件名。
    pub present: Vec<String>,
    /// 期望但缺失（或无法读取）的文件名。
    pub missing: Vec<String>,
    /// 读取或解析时发现的问题，原样呈现给用户。
    pub warnings: Vec<String>,
}

impl ExportRecord {
    pub fn has_data(&self) -> bool {
        !self.nodes.is_empty() || !self.logs.is_empty()
    }
    pub fn failed_nodes(&self) -> impl Iterator<Item = &NodeRow> {
        self.nodes
            .iter()
            .filter(|row| row.health() == NodeHealth::Failed)
    }
    pub fn log_count_for(&self, node: &str) -> usize {
        self.logs.iter().filter(|line| line.from_node(node)).count()
    }
    pub fn node_names(&self) -> Vec<String> {
        self.nodes.iter().map(|row| row.node.clone()).collect()
    }
}

/// 把一次实时订阅投影成 [`ExportRecord`]，让失败卡片、节点表、日志区复用同一
/// 套渲染。
///
/// `dir` 填的是用户输入的地址，只作标识；来源行由 `report::live_source_line`
/// 生成，不会被说成 “Offline export”。
///
/// 实时链路上**没有** pid / cpu / 内存 / 重启次数：这几个字段留空字符串，界面
/// 写 `unknown`。写成 `0` 等于把「没观测到」说成「观测到 0 次」——这正是联验时
/// 被指出的那类错误。
pub fn from_live(run: &LiveRun) -> ExportRecord {
    let nodes = run
        .nodes()
        .iter()
        .map(|node| NodeRow {
            node: node.node.clone(),
            status: node.health().status().to_string(),
            pid: String::new(),
            cpu: String::new(),
            memory: String::new(),
            restarts: String::new(),
            input_rate_tenth_hz: node.input_rate_tenth_hz,
            pending_messages: node.pending_messages,
        })
        .collect();
    ExportRecord {
        dir: PathBuf::from(run.target()),
        flow: run.dataflow_id().map(str::to_string),
        hostname: run.hostname().map(str::to_string),
        nodes,
        logs: run.logs().to_vec(),
        warnings: run.warnings(),
        ..Default::default()
    }
}

/// 导入失败的原因。目录不存在与「目录里没有记录」分开，便于用户改正。
/// 「存在但读不了」（权限、I-O 错误）也单列：把它说成「找不到」会让用户
/// 一直去翻路径，而不是去改权限。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    NotFound(PathBuf),
    NotADirectory(PathBuf),
    NoRecordFiles(PathBuf),
    /// 目录或记录文件存在，但读取失败（`EACCES`、`EIO` 等）。
    Unreadable(PathBuf, String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(dir) if dir.as_os_str().is_empty() => {
                write!(f, "Export folder not found · no folder given")
            }
            Self::NotFound(dir) => write!(f, "Export folder not found · {}", dir.display()),
            Self::NotADirectory(dir) => write!(
                f,
                "Not a folder · {} · choose the folder that holds meta.json",
                dir.display()
            ),
            Self::NoRecordFiles(dir) => write!(
                f,
                "No run record in {} · expected meta.json, nodes.txt or logs.txt",
                dir.display()
            ),
            Self::Unreadable(dir, error) => write!(
                f,
                "Cannot read the run record in {} · {error} · check file permissions",
                dir.display()
            ),
        }
    }
}

/// 读取一个导出目录。缺失的文件记入 `missing`，可解析的文件照常展示。
pub fn load(dir: &Path) -> Result<ExportRecord, LoadError> {
    if dir.as_os_str().is_empty() {
        return Err(LoadError::NotFound(PathBuf::new()));
    }
    match fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(LoadError::NotADirectory(dir.to_path_buf())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(LoadError::NotFound(dir.to_path_buf()))
        }
        // 目录在，但进不去/读不了：这是权限或 I/O 问题，不是「找不到」。
        Err(error) => {
            return Err(LoadError::Unreadable(dir.to_path_buf(), error.to_string()))
        }
    }

    let mut record = ExportRecord {
        dir: dir.to_path_buf(),
        ..Default::default()
    };
    let mut shelf = Shelf::default();

    if let Some(text) = shelf.take(dir, "meta.json") {
        read_meta(&text, &mut record);
    }
    if let Some(text) = shelf.take(dir, "summary.json") {
        read_summary(&text, &mut record);
    }
    if let Some(text) = shelf.take(dir, "nodes.txt") {
        record.nodes = parse_nodes(&text, &mut record.warnings);
        if record.nodes.len() > MAX_NODE_ROWS {
            // 只限制表格显示，不截断数据：失败节点判定与日志归属要用完整列表，
            // 否则排在后面的失败节点会凭空消失，失败的运行看起来是健康的。
            record.warnings.push(format!(
                "nodes.txt · {} nodes · the table lists the first {MAX_NODE_ROWS}",
                record.nodes.len()
            ));
        }
    }
    // 日志读尾部：一次采集的崩溃堆栈总在最后，读开头会让失败现场消失。
    if let Some(text) = shelf.take_tail(dir, "logs.txt") {
        // 节点可能上百个、日志几百行：用集合做归属判断，避免每行都扫全表。
        let known: std::collections::HashSet<&str> =
            record.nodes.iter().map(|row| row.node.as_str()).collect();
        let (mut lines, total) = parse_logs(&text, &known, &mut record.warnings);
        if total > lines.len() {
            record.warnings.push(format!(
                "logs.txt · {total} lines · showing the last {}",
                lines.len()
            ));
        }
        record.logs = std::mem::take(&mut lines);
    }
    if let Some(text) = shelf.take(dir, "commands.json") {
        record.commands = parse_commands(&text, &mut record.warnings);
    }
    if let Some(text) = shelf.take(dir, "artifacts.json") {
        record.artifacts = parse_artifacts(&text, &mut record.warnings);
    }
    if let Some(text) = shelf.take(dir, "dora-version.txt") {
        record.dora_version = first_line(&text);
    }
    // 清单外的文件不计入预期集合，但保持目录只读，不做增删。
    for name in EXPECTED_FILES {
        if !shelf.present.contains(&name) && !shelf.missing.contains(&name) {
            shelf.missing.push(name);
        }
    }
    let unreadable = shelf.unreadable.take();
    record.present = shelf.present.into_iter().map(str::to_string).collect();
    record.missing = shelf.missing.into_iter().map(str::to_string).collect();
    record.warnings.extend(shelf.warnings);

    // 目录里一个记录文件都没有（空目录、选错路径）：这是「不是导出」而不是
    // 「导出里没有数据」，两者要分开告诉用户。
    if !record.has_data() && record.present.is_empty() {
        // 文件在、但一个都读不了（典型是权限）：报告真实原因，别让用户以为
        // 自己选错了目录，也别让「meta.json 明明在」变成可疑现象。
        if let Some(error) = unreadable {
            return Err(LoadError::Unreadable(dir.to_path_buf(), error));
        }
        return Err(LoadError::NoRecordFiles(dir.to_path_buf()));
    }
    // schema 不符时仍然展示内容，只是明确标注。
    if let Some(schema) = record.schema.as_deref() {
        if schema != RECORD_SCHEMA {
            record.warnings.push(format!(
                "Unexpected record schema · {schema} · this panel reads {RECORD_SCHEMA}"
            ));
        }
    }
    Ok(record)
}

#[derive(Default)]
struct Shelf {
    present: Vec<&'static str>,
    missing: Vec<&'static str>,
    warnings: Vec<String>,
    /// 第一个「文件存在但读不了」的 I/O 错误，用于把权限问题与「没有记录」分开。
    unreadable: Option<String>,
}

impl Shelf {
    fn take(&mut self, dir: &Path, name: &'static str) -> Option<String> {
        self.take_with(dir, name, false)
    }

    /// 读文件尾部。日志的语义是「最后若干行」，大文件时保留结尾。
    fn take_tail(&mut self, dir: &Path, name: &'static str) -> Option<String> {
        self.take_with(dir, name, true)
    }

    fn take_with(&mut self, dir: &Path, name: &'static str, tail: bool) -> Option<String> {
        let path = dir.join(name);
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.missing.push(name);
                return None;
            }
            Err(error) => {
                self.missing.push(name);
                self.note_unreadable(name, &error);
                self.warnings
                    .push(format!("Cannot read {name} · {error}"));
                return None;
            }
        };
        if meta.is_dir() {
            self.missing.push(name);
            self.warnings
                .push(format!("{name} is a folder, not a file"));
            return None;
        }
        if !meta.is_file() {
            // 管道、fifo、设备节点之类都按「读不到」处理：读它们没有上限可言。
            self.missing.push(name);
            self.warnings
                .push(format!("{name} is not a regular file · skipped"));
            return None;
        }
        // 所有读取都走同一条限量路径，绝不 fs::read 整个文件：文件在
        // metadata 与读取之间增长时，上限依然成立。截断标志与「是否正好落在
        // 行首」都取自同一个已打开的 File，不看可能滞后的目录元数据。
        let read = match read_side(&path, MAX_FILE_BYTES, tail) {
            Ok(read) => read,
            Err(error) => {
                self.missing.push(name);
                self.note_unreadable(name, &error);
                self.warnings
                    .push(format!("Cannot read {name} · {error}"));
                return None;
            }
        };
        let RawRead {
            mut bytes,
            at_line_start,
            truncated,
        } = read;
        if truncated && !at_line_start {
            // 从一行中间开始读：首行是残行，丢掉，避免日志里出现半截句子。
            // 偏移正好落在行首时（前一字节是换行）保留首行，不许少一行。
            Self::drop_partial_first_line(&mut bytes);
        }
        self.present.push(name);
        if truncated {
            self.warnings.push(format!(
                "{name} larger than {} KiB · showing the {} {} KiB only",
                MAX_FILE_BYTES / 1024,
                if tail { "last" } else { "first" },
                MAX_FILE_BYTES / 1024
            ));
        }
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn drop_partial_first_line(bytes: &mut Vec<u8>) {
        match bytes.iter().position(|byte| *byte == b'\n') {
            // Drain 用作语句，读完即释放借用；两个分支都归一为 `()`。
            Some(index) => {
                bytes.drain(..=index);
            }
            None => bytes.clear(),
        }
    }

    fn note_unreadable(&mut self, name: &'static str, error: &io::Error) {
        if self.unreadable.is_none() {
            self.unreadable = Some(format!("{name} · {error}"));
        }
    }
}

/// 一次限量读取的结果。
struct RawRead {
    bytes: Vec<u8>,
    /// 读取起点是否正好落在行首。头部读取恒为真（文件开头就是行首）。
    at_line_start: bool,
    /// 文件是否长于上限。取自同一个已打开的 File，而不是目录里的元数据。
    truncated: bool,
}

/// 读文件开头或结尾的至多 `limit` 字节。
///
/// 两条路径都用 `take(limit)` 封住上限：文件在读的过程中变大，也不会把
/// 整份内容拉进内存。`tail` 为真时读结尾，并回报起点是否落在行首 ——
/// 起点前一字节是 `\n` 时首行是完整行，不能当残行丢掉。
fn read_side(path: &Path, limit: u64, tail: bool) -> io::Result<RawRead> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    if !tail {
        // 多读 1 字节：metadata 滞后时，长度判断仍以真实读到的内容为准。
        let mut bytes = Vec::new();
        (&mut file)
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)?;
        let over = bytes.len() as u64 > limit;
        if over {
            bytes.truncate(limit as usize);
        }
        return Ok(RawRead {
            bytes,
            at_line_start: true,
            truncated: len > limit || over,
        });
    }
    if len <= limit {
        // 短文件：同样用 take 封顶，读的时候文件增长也不会无限读下去。
        let mut bytes = Vec::new();
        (&mut file).take(limit).read_to_end(&mut bytes)?;
        let over = bytes.len() as u64 > limit || file.metadata()?.len() > limit;
        if bytes.len() as u64 > limit {
            bytes.truncate(limit as usize);
        }
        return Ok(RawRead {
            bytes,
            // 整份文件：首行天然完整。
            at_line_start: true,
            truncated: over,
        });
    }
    let start = len - limit;
    // 用同一个已打开的 File 判断偏移前一字节，避免元数据与实际内容错位。
    file.seek(SeekFrom::Start(start - 1))?;
    let mut previous = [0u8; 1];
    file.read_exact(&mut previous)?;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    (&mut file).take(limit).read_to_end(&mut bytes)?;
    Ok(RawRead {
        bytes,
        at_line_start: previous[0] == b'\n',
        truncated: true,
    })
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn read_meta(text: &str, record: &mut ExportRecord) {
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            record
                .warnings
                .push(format!("meta.json is not valid JSON · {error}"));
            return;
        }
    };
    let string = |key: &str| value[key].as_str().map(str::to_owned);
    record.schema = string("schema");
    record.captured_at = string("created_at");
    record.flow = string("flow");
    record.hostname = string("hostname");
    record.tail = value["tail"].as_u64();
    record.invocation = value["invocation"].as_array().map(|argv| {
        argv.iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    });
    record.coordinator = {
        let addr = value["coordinator"]["addr"].as_str().unwrap_or_default();
        let port = value["coordinator"]["port"]
            .as_u64()
            .map(|port| port.to_string())
            .or_else(|| value["coordinator"]["port"].as_str().map(str::to_owned));
        match (addr.is_empty(), port) {
            (true, _) => None,
            (false, Some(port)) => Some(format!("{addr}:{port}")),
            (false, None) => Some(addr.to_owned()),
        }
    };
    record.code_sha = value["code"]["sha"]
        .as_str()
        .filter(|sha| !sha.is_empty())
        .map(str::to_owned);
    record.code_dirty = value["code"]["dirty"].as_bool();
}

fn read_summary(text: &str, record: &mut ExportRecord) {
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            record
                .warnings
                .push(format!("summary.json is not valid JSON · {error}"));
            return;
        }
    };
    record.capture_status = value["capture_status"].as_str().map(str::to_owned);
    record.run_outcome = value["run_outcome"].as_str().map(str::to_owned);
    record.run_outcome_note = value["run_outcome_note"].as_str().map(str::to_owned);
    record.complete = value["complete"].as_bool();
    record.failed_commands = value["failed_commands"]
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
}

fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => String::new(),
    }
}

fn parse_nodes(text: &str, warnings: &mut Vec<String>) -> Vec<NodeRow> {
    let mut rows = Vec::new();
    let mut skipped = 0usize;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            skipped += 1;
            continue;
        };
        let node = as_text(&value["node"]);
        if node.is_empty() {
            skipped += 1;
            continue;
        }
        rows.push(NodeRow {
            node,
            status: as_text(&value["status"]),
            pid: as_text(&value["pid"]),
            cpu: as_text(&value["cpu"]),
            memory: as_text(&value["memory"]),
            restarts: as_text(&value["restarts"]),
            input_rate_tenth_hz: value
                .get("input_rate_hz")
                .and_then(Value::as_f64)
                .filter(|r| r.is_finite() && *r >= 0.0)
                .map(|r| (r * 10.0).round().min(u32::MAX as f64) as u32),
            pending_messages: value.get("pending_messages").and_then(Value::as_u64),
        });
    }
    if skipped > 0 {
        warnings.push(format!("nodes.txt · {skipped} line(s) ignored (not node JSON)"));
    }
    rows
}

/// 返回（保留的行，解析到的总行数）。超出上限时保留靠近结尾的行，
/// 与 `--tail` 的语义一致：越靠后越接近现场。
fn parse_logs(
    text: &str,
    known_nodes: &std::collections::HashSet<&str>,
    warnings: &mut Vec<String>,
) -> (Vec<LogLine>, usize) {
    let mut lines = Vec::new();
    let mut unstructured = 0usize;
    let mut total = 0usize;
    for raw in text.lines() {
        let raw = raw.trim_end();
        if raw.trim().is_empty() {
            continue;
        }
        total += 1;
        match split_log_line(raw, known_nodes) {
            Some(line) => lines.push(line),
            None => {
                unstructured += 1;
                // 保留原文，不猜测节点或时间。
                lines.push(LogLine {
                    at: String::new(),
                    stream: String::new(),
                    node: None,
                    text: raw.to_owned(),
                    raw: raw.to_owned(),
                });
            }
        }
    }
    if unstructured > 0 {
        warnings.push(format!(
            "logs.txt · {unstructured} line(s) without a `time stream node:` prefix"
        ));
    }
    if lines.len() > MAX_LOG_LINES {
        lines.drain(..lines.len() - MAX_LOG_LINES);
    }
    (lines, total)
}

fn split_log_line(raw: &str, known_nodes: &std::collections::HashSet<&str>) -> Option<LogLine> {
    let mut parts = raw.splitn(3, ' ');
    let at = parts.next()?;
    if !looks_like_clock(at) {
        return None;
    }
    let stream = parts.next()?;
    let rest = parts.next().unwrap_or_default();
    let (node, text) = match rest.split_once(": ") {
        Some((name, text)) => {
            let trusted = if known_nodes.is_empty() {
                looks_like_node(name)
            } else {
                known_nodes.contains(name)
            };
            if trusted {
                (Some(name.to_owned()), text.to_owned())
            } else {
                (None, rest.to_owned())
            }
        }
        None => (None, rest.to_owned()),
    };
    Some(LogLine {
        at: at.to_owned(),
        stream: stream.to_owned(),
        node,
        text,
        raw: raw.to_owned(),
    })
}

fn looks_like_clock(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() >= 8
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[2] == b':'
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
}

fn looks_like_node(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 64
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn parse_commands(text: &str, warnings: &mut Vec<String>) -> Vec<CommandRecord> {
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            warnings.push(format!("commands.json is not valid JSON · {error}"));
            return Vec::new();
        }
    };
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| CommandRecord {
                    name: as_text(&item["name"]),
                    returncode: item["returncode"].as_i64(),
                    timed_out: item["timed_out"].as_bool().unwrap_or(false),
                    error_kind: item["error_kind"]
                        .as_str()
                        .filter(|kind| !kind.is_empty())
                        .map(str::to_owned),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_artifacts(text: &str, warnings: &mut Vec<String>) -> Vec<String> {
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            warnings.push(format!("artifacts.json is not valid JSON · {error}"));
            return Vec::new();
        }
    };
    let mut names: Vec<String> = value
        .as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}
