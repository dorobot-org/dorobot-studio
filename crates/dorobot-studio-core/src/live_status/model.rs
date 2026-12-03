//! 板上行流与离线导出共用的一行日志。
//!
//! 离线导入（`dorobot status --export` 的 `logs.txt`）与实时订阅（Zenoh 送来的
//! `dora run --log-format json`）读到的都是「一行就是一条记录」，字段含义相同：
//! 板端时钟、流、节点、正文、原文。放在 core 里是因为两类界面都要显示它，而它
//! 本身不含任何界面或连接语义。

/// 界面一次渲染的日志行数。`--tail 200` 的导出远小于此值；实时链路用同一个
/// 上限，让两条来源的「最近日志」看起来一样长。
pub const MAX_LOG_LINES: usize = 400;

/// 一条日志。`raw` 保留原始那一行，界面直接显示它，不做二次拼装。
///
/// `node` 只在节点名确实可信时才填：离线导入时对照 `nodes.txt`，实时链路里
/// 由 daemon 的 `node_id` 字段给出。正文里出现的冒号不会被当成节点分隔符。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    pub at: String,
    pub stream: String,
    pub node: Option<String>,
    pub text: String,
    pub raw: String,
}

impl LogLine {
    pub fn from_node(&self, node: &str) -> bool {
        self.node.as_deref() == Some(node)
    }
}
