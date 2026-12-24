//! F-07.2 四层实时诊断指标与按设备/时间窗历史查询（Zenoh 客户端，当前为库 / API 层能力）。
//!
//! > **当前边界说明**：本模块当前仅作为 `dorobot-studio-core` 的库与客户端 API 层能力提供
//! > （配套单测与 Zenoh 集成测试），**尚未接入 Studio 前端面板 UI**；待前端诊断视图落地后
//! > 再统一对接渲染。
//!
//! 与 [`super::zen`] 的 `#67` 实时日志/快照通道（`dviz/<robot>/f072/*`）互补：
//!
//! - 实时四层指标：`robot/<robot_id>/diagnostics/metrics`（硬件 CPU/内存/NPU、
//!   中间件 Dora 版本与存活节点、驱动 `arp_sdk` 版本与控制状态、任务层 `#67`
//!   实时通道状态）；
//! - 历史窗口查询：`robot/<target_robot>/diagnostics/history?device_id=...;start_ts=...;end_ts=...`
//!   （遵循 Zenoh 1.x 标准 `;` 参数分隔语法，按设备 ID 与起止时间戳精确过滤板端
//!   环形缓冲区中的历史样本）。
//!
//! 保持只读契约：客户端只做订阅（`declare_subscriber`）与查询（`session.get`），
//! 不向板端写入任何控制指令。

use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use zenoh::Wait;

/// 实时指标环形缓冲上限：UI 与测试取最新样本，满时丢弃最旧条目。
const METRICS_RING_CAP: usize = 512;

/// 单包字节上限（8 MiB），防止异常回复撑爆内存。
const MAX_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

/// 硬件层 NPU 运行状态（如昇腾 Ascend 310B1 `npu-smi info` 采样）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NpuMetrics {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aicore_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_used_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 第一层：硬件层指标（板型、CPU 负载、内存、NPU）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareLayerMetrics {
    #[serde(default)]
    pub board: String,
    #[serde(default)]
    pub cpu_load1: f64,
    #[serde(default)]
    pub mem_used_mb: f64,
    #[serde(default)]
    pub mem_total_mb: f64,
    #[serde(default)]
    pub npu: NpuMetrics,
}

/// 第二层：中间件层指标（Dora 版本、活动数据流名称/UUID 与存活节点数）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MiddlewareLayerMetrics {
    #[serde(default)]
    pub dora_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_uuid: Option<String>,
    #[serde(default)]
    pub nodes_alive: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
}

/// 第三层：驱动与控制层指标（`arp_sdk` 版本、机器人控制状态与指令计数）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DriverLayerMetrics {
    #[serde(default)]
    pub arp_sdk_version: String,
    #[serde(default)]
    pub robot_state: String,
    #[serde(default)]
    pub executed_counts: BTreeMap<String, u64>,
}

/// 第四层：任务与统一实时状态通道层指标（`#67` 活动通道与实时流状态）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskLayerMetrics {
    #[serde(default)]
    pub active_channel: String,
    #[serde(default)]
    pub live_state: String,
}

/// 四层实时运行指标聚合结构。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FourLayers {
    pub hardware: HardwareLayerMetrics,
    pub middleware: MiddlewareLayerMetrics,
    pub driver: DriverLayerMetrics,
    pub task: TaskLayerMetrics,
}

/// 板端发布到 `robot/<robot_id>/diagnostics/metrics` 的单条四层诊断样本。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FourLayerMetrics {
    pub ts_s: f64,
    pub device_id: String,
    #[serde(default)]
    pub host: String,
    pub layers: FourLayers,
}

/// 按设备与时间窗的历史查询请求参数。
#[derive(Clone, Debug, PartialEq)]
pub struct DiagnosticsHistoryQuery {
    pub target_robot: String,
    pub device_id: Option<String>,
    pub start_ts: f64,
    pub end_ts: f64,
}

impl DiagnosticsHistoryQuery {
    /// 生成 Zenoh 1.x 标准查询 selector（参数以 `;` 分隔）：
    /// `robot/<target_robot>/diagnostics/history?device_id=...;start_ts=...;end_ts=...`。
    pub fn selector(&self) -> Result<String, String> {
        let base = history_key(&self.target_robot)?;
        if !self.start_ts.is_finite() || !self.end_ts.is_finite() {
            return Err("历史查询时间戳必须是有限浮点数".to_string());
        }
        if self.start_ts > self.end_ts {
            return Err(format!(
                "历史查询起始时间 ({}) 不能大于结束时间 ({})",
                self.start_ts, self.end_ts
            ));
        }
        let mut params = Vec::with_capacity(3);
        if let Some(dev) = self.device_id.as_deref().map(str::trim) {
            if !dev.is_empty() {
                validate_token("device_id", dev)?;
                params.push(format!("device_id={dev}"));
            }
        }
        params.push(format!("start_ts={}", self.start_ts));
        params.push(format!("end_ts={}", self.end_ts));
        Ok(format!("{base}?{}", params.join(";")))
    }
}

/// 板端 `robot/<target_robot>/diagnostics/history` 返回的历史查询响应。
///
/// 不变量：`count == items.len()`（即本次实际返回的样本条数）；若命中总数超过单次
/// 返回上限或请求起点早于环形缓冲区淘汰边界，`total_matched` 与 `truncated` 显式标明。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticsHistoryReply {
    pub device_id: String,
    pub start_ts: f64,
    pub end_ts: f64,
    pub count: usize,
    #[serde(default)]
    pub total_matched: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub items: Vec<FourLayerMetrics>,
}

fn validate_token(label: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} 不能为空"));
    }
    if trimmed != value
        || trimmed.chars().any(|ch| {
            matches!(
                ch,
                '/' | '?' | '&' | ';' | '#' | '*' | '$' | '=' | ' '
            )
        })
    {
        return Err(format!("{label} 含非法字符: {value}"));
    }
    Ok(())
}

/// 构造 `robot/<robot_id>/diagnostics/metrics` 具体 key（禁止通配符注入）。
pub fn metrics_key(robot_id: &str) -> Result<String, String> {
    validate_token("robot_id", robot_id)?;
    Ok(format!("robot/{robot_id}/diagnostics/metrics"))
}

/// 构造 `robot/<robot_id>/diagnostics/history` 具体 key（禁止通配符注入）。
pub fn history_key(robot_id: &str) -> Result<String, String> {
    validate_token("robot_id", robot_id)?;
    Ok(format!("robot/{robot_id}/diagnostics/history"))
}

struct MetricsQueue {
    items: Mutex<VecDeque<FourLayerMetrics>>,
    ready: Condvar,
    malformed: Mutex<usize>,
}

impl MetricsQueue {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            malformed: Mutex::new(0),
        }
    }

    fn push(&self, sample: FourLayerMetrics) {
        let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= METRICS_RING_CAP {
            guard.pop_front();
        }
        guard.push_back(sample);
        self.ready.notify_one();
    }

    fn note_malformed(&self) {
        let mut guard = self.malformed.lock().unwrap_or_else(|e| e.into_inner());
        *guard = guard.saturating_add(1);
    }
}

/// 四层实时诊断指标订阅句柄。丢弃该句柄即自动退订。
pub struct MetricsSubscription {
    robot_id: String,
    key: String,
    _subscriber: Box<dyn Any + Send + Sync>,
    queue: Arc<MetricsQueue>,
}

impl MetricsSubscription {
    /// 订阅绑定的目标机器人 ID。
    pub fn robot_id(&self) -> &str {
        &self.robot_id
    }

    /// 订阅的具体 Zenoh key（`robot/<robot_id>/diagnostics/metrics`）。
    pub fn key(&self) -> &str {
        &self.key
    }

    /// 被忽略的非法/超限消息计数（供诊断与测试核查）。
    pub fn malformed_count(&self) -> usize {
        *self
            .queue
            .malformed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// 阻塞等待下一条 [`FourLayerMetrics`]，超时返回 `None`。
    pub fn recv_timeout(&self, timeout: Duration) -> Option<FourLayerMetrics> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.queue.items.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(front) = guard.pop_front() {
                return Some(front);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let (next_guard, wait_res) = self
                .queue
                .ready
                .wait_timeout(guard, left)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if wait_res.timed_out() {
                return guard.pop_front();
            }
        }
    }

    /// 非阻塞取出当前已缓冲的全部 [`FourLayerMetrics`]。
    pub fn drain(&self) -> Vec<FourLayerMetrics> {
        let mut guard = self.queue.items.lock().unwrap_or_else(|e| e.into_inner());
        guard.drain(..).collect()
    }
}

/// 在既有 Zenoh `Session` 上订阅指定设备的四层实时诊断指标。
pub fn subscribe_four_layer_metrics(
    session: &zenoh::Session,
    robot_id: &str,
) -> Result<MetricsSubscription, String> {
    let key = metrics_key(robot_id)?;
    let queue = Arc::new(MetricsQueue::new());
    let sink = Arc::clone(&queue);

    let subscriber = session
        .declare_subscriber(key.clone())
        .callback(move |sample| {
            let bytes = sample.payload().to_bytes();
            if bytes.len() > MAX_PAYLOAD_BYTES {
                sink.note_malformed();
                return;
            }
            match serde_json::from_slice::<FourLayerMetrics>(&bytes) {
                Ok(parsed) => sink.push(parsed),
                Err(_) => sink.note_malformed(),
            }
        })
        .wait()
        .map_err(|err| format!("订阅四层诊断指标失败 ({key}) · {err}"))?;

    Ok(MetricsSubscription {
        robot_id: robot_id.to_string(),
        key,
        _subscriber: Box::new(subscriber),
        queue,
    })
}

fn normalize_history_reply(mut reply: DiagnosticsHistoryReply) -> Result<DiagnosticsHistoryReply, String> {
    if reply.count != reply.items.len() {
        return Err(format!(
            "历史诊断回复条数不一致: count={} 但 items.len()={}",
            reply.count,
            reply.items.len()
        ));
    }
    if reply.total_matched < reply.count {
        reply.total_matched = reply.count;
    }
    if reply.total_matched > reply.count {
        reply.truncated = true;
    }
    Ok(reply)
}

/// 按设备 ID 与时间窗查询板端历史诊断指标。
///
/// 通过 Zenoh `session.get("robot/<target_robot>/diagnostics/history?device_id=...;start_ts=...;end_ts=...")`
/// 请求板端历史缓冲区，仅接受具体 key `robot/<target_robot>/diagnostics/history` 的回复，
/// 并严格校验返回值的 `count == items.len()` 一致性。
pub fn query_diagnostics_history(
    session: &zenoh::Session,
    target_robot: &str,
    filter_device_id: Option<&str>,
    start_ts: f64,
    end_ts: f64,
    timeout: Duration,
) -> Result<DiagnosticsHistoryReply, String> {
    let req = DiagnosticsHistoryQuery {
        target_robot: target_robot.to_string(),
        device_id: filter_device_id.map(str::to_string),
        start_ts,
        end_ts,
    };
    let selector = req.selector()?;
    let expected_key = history_key(target_robot)?;

    let replies = session
        .get(&selector)
        .timeout(timeout)
        .wait()
        .map_err(|err| format!("发起历史诊断查询失败 ({selector}) · {err}"))?;

    let deadline = Instant::now() + timeout;
    let mut last_error: Option<String> = None;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Ok(Some(reply)) = replies.recv_timeout(left) else {
            break;
        };
        match reply.result() {
            Ok(sample) => {
                if sample.key_expr().as_str() != expected_key {
                    continue;
                }
                let bytes = sample.payload().to_bytes();
                if bytes.len() > MAX_PAYLOAD_BYTES {
                    last_error = Some("历史诊断回复超过 8 MiB 上限".to_string());
                    continue;
                }
                match serde_json::from_slice::<DiagnosticsHistoryReply>(&bytes) {
                    Ok(parsed) => match normalize_history_reply(parsed) {
                        Ok(valid) => return Ok(valid),
                        Err(err) => last_error = Some(err),
                    },
                    Err(err) => {
                        last_error = Some(format!("解析历史诊断回复失败 · {err}"));
                    }
                }
            }
            Err(err) => {
                let bytes = err.payload().to_bytes();
                let detail = std::str::from_utf8(&bytes).unwrap_or("query error");
                last_error = Some(format!("板端拒绝历史诊断查询 · {detail}"));
            }
        }
    }

    Err(last_error.unwrap_or_else(|| format!("历史诊断查询超时或无回复 ({selector})")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_310b1_four_layer_metrics_payload() {
        let raw = r#"{
            "ts_s": 1797825872.853,
            "device_id": "tdpi-g1-310b1",
            "host": "tdpi",
            "layers": {
                "hardware": {
                    "board": "TDPI-V2-Ascend310B1",
                    "cpu_load1": 4.27,
                    "mem_used_mb": 937.1,
                    "mem_total_mb": 31637.4,
                    "npu": {
                        "available": true,
                        "chip": "Ascend310B1",
                        "temp_c": 45.0,
                        "aicore_pct": 0.0,
                        "mem_used_mb": 605.0
                    }
                },
                "middleware": {
                    "dora_version": "1.1.0",
                    "flow_name": "arp_310b1_live",
                    "flow_uuid": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                    "nodes_alive": 3
                },
                "driver": {
                    "arp_sdk_version": "0.2.0a2",
                    "robot_state": "HOLDING",
                    "executed_counts": { "motion": 1, "nav": 1, "arm": 1, "total": 3 }
                },
                "task": {
                    "active_channel": "dviz/tdpi-g1-310b1/f072/*",
                    "live_state": "streaming"
                }
            }
        }"#;

        let parsed: FourLayerMetrics = serde_json::from_str(raw).expect("valid 4-layer metrics");
        assert_eq!(parsed.device_id, "tdpi-g1-310b1");
        assert_eq!(parsed.host, "tdpi");
        assert!(parsed.layers.hardware.npu.available);
        assert_eq!(
            parsed.layers.hardware.npu.chip.as_deref(),
            Some("Ascend310B1")
        );
        assert_eq!(parsed.layers.hardware.npu.temp_c, Some(45.0));
        assert_eq!(parsed.layers.middleware.dora_version, "1.1.0");
        assert_eq!(parsed.layers.middleware.nodes_alive, 3);
        assert_eq!(parsed.layers.driver.arp_sdk_version, "0.2.0a2");
        assert_eq!(parsed.layers.driver.executed_counts.get("total"), Some(&3));
        assert_eq!(parsed.layers.task.live_state, "streaming");
    }

    #[test]
    fn history_selector_uses_zenoh_semicolon_params_and_rejects_bad_inputs() {
        let q = DiagnosticsHistoryQuery {
            target_robot: "tdpi-g1-310b1".to_string(),
            device_id: Some("tdpi-g1-310b1".to_string()),
            start_ts: 100.0,
            end_ts: 200.5,
        };
        assert_eq!(
            q.selector().unwrap(),
            "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1;start_ts=100;end_ts=200.5"
        );

        let no_dev = DiagnosticsHistoryQuery {
            target_robot: "tdpi-g1-310b1".to_string(),
            device_id: None,
            start_ts: 0.0,
            end_ts: 10.0,
        };
        assert_eq!(
            no_dev.selector().unwrap(),
            "robot/tdpi-g1-310b1/diagnostics/history?start_ts=0;end_ts=10"
        );

        assert!(metrics_key("bad/*").is_err());
        assert!(history_key("bad?x=1").is_err());
        assert!(history_key("bad;x=1").is_err());
        let inject_dev = DiagnosticsHistoryQuery {
            target_robot: "tdpi-g1-310b1".to_string(),
            device_id: Some("bot;start_ts=0".to_string()),
            start_ts: 10.0,
            end_ts: 20.0,
        };
        assert!(inject_dev.selector().is_err());

        let reversed = DiagnosticsHistoryQuery {
            target_robot: "tdpi-g1-310b1".to_string(),
            device_id: None,
            start_ts: 50.0,
            end_ts: 10.0,
        };
        assert!(reversed.selector().is_err());
    }

    #[test]
    fn normalize_history_reply_enforces_count_matches_items_len() {
        let mismatched = DiagnosticsHistoryReply {
            device_id: "tdpi-g1-310b1".to_string(),
            start_ts: 0.0,
            end_ts: 100.0,
            count: 5,
            total_matched: 5,
            truncated: false,
            items: Vec::new(),
        };
        assert!(normalize_history_reply(mismatched).is_err());

        let truncated_reply = DiagnosticsHistoryReply {
            device_id: "tdpi-g1-310b1".to_string(),
            start_ts: 0.0,
            end_ts: 100.0,
            count: 0,
            total_matched: 10,
            truncated: false,
            items: Vec::new(),
        };
        let normalized = normalize_history_reply(truncated_reply).unwrap();
        assert_eq!(normalized.count, 0);
        assert_eq!(normalized.total_matched, 10);
        assert!(normalized.truncated);

        let evicted_window_reply = DiagnosticsHistoryReply {
            device_id: "tdpi-g1-310b1".to_string(),
            start_ts: 0.0,
            end_ts: 500.0,
            count: 0,
            total_matched: 0,
            truncated: true,
            items: Vec::new(),
        };
        let normalized_evicted = normalize_history_reply(evicted_window_reply).unwrap();
        assert_eq!(normalized_evicted.count, 0);
        assert_eq!(normalized_evicted.total_matched, 0);
        assert!(normalized_evicted.truncated);
    }
}
