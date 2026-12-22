//! F-07.2（#24）四层实时诊断指标、按设备与时间窗历史查询及 `#67` 断连重连集成测试。
//!
//! 1. 默认必跑（无 `#[ignore]`）：本机真实 Zenoh TCP 回环（禁组播与共享内存），覆盖：
//!    - `subscribe_four_layer_metrics` 实时接收与解码；
//!    - `query_diagnostics_history`（Zenoh 1.x `;` 参数分隔、`count == items.len()` 截断不变量、
//!      本机+时间窗命中、异设备返回 0 条、超时间窗返回 0 条）；
//!    - 同会话下 `open_zen` `#67` 快照（真实测试日志事件驱动，无伪造心跳）+ 优雅断连演练检出
//!      `Gone / is_over()` + 重连恢复快照。
//! 2. 跨机真板联调入口（`#[ignore]`）：`cross_machine_310b1_arp_studio_e2e`：
//!    - 默认只跑只读 `f07_2`；仅当显式设置 `BOARD_E2E_ALLOW_CONTROL=1`（或 `BOARD_E2E_TASKS`
//!      显式包含 `f03_1`）时才执行租约/急停/航点控制，并通过 RAII `ArpLeaseGuard` 保证中途
//!      panic 时自动释放 lease 且校验 `maintain_lease()`；
//!    - 历史查询窗口以板端实测 `live_metric.ts_s` 为时间锚点，消除跨机时钟偏差；
//!    - 所有指标与执行差值从真实 RPC 响应计算，`status: "PASS"` 仅在全部断言通过后写入。

use dorobot_studio_core::{
    arp_backend::{
        ArpError, ArpRemoteBackend, ArpRemoteControl, ArpState, ArpWsClient, TeleopMode, VerbSet,
    },
    live_status::{
        history_key, metrics_key, open_zen, query_diagnostics_history,
        subscribe_four_layer_metrics, zen::state_message, Address, Arrival,
        DiagnosticsHistoryReply, DriverLayerMetrics, FourLayerMetrics, FourLayers,
        HardwareLayerMetrics, MiddlewareLayerMetrics, NpuMetrics, TaskLayerMetrics, ZenOpened,
    },
};
use serde_json::{json, Value};
use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    env, fs,
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;
use zenoh::{qos::CongestionControl, Wait};

const SETTLE: Duration = Duration::from_secs(5);
const ROBOT_ID: &str = "tdpi-g1-310b1";
const FLOW_UUID: &str = "01a296c5-b009-7fa5-9ddb-299246015f2c";

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind loopback ephemeral port")
        .local_addr()
        .expect("local_addr")
        .port()
}

fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn open_peer_client(endpoint: &str) -> zenoh::Session {
    let endpoints = serde_json::to_string(&[endpoint]).unwrap();
    let mut config = zenoh::Config::default();
    for (key, value) in [
        ("mode", r#""peer""#),
        ("connect/endpoints", endpoints.as_str()),
        ("listen/endpoints", "[]"),
        ("connect/timeout_ms", "5000"),
        ("scouting/multicast/enabled", "false"),
        ("transport/shared_memory/enabled", "false"),
    ] {
        config.insert_json5(key, value).expect("zenoh peer config");
    }
    zenoh::open(config).wait().expect("open zenoh peer client")
}

fn sample_metric(device_id: &str, ts_s: f64, live_state: &str) -> FourLayerMetrics {
    let mut counts = BTreeMap::new();
    counts.insert("motion".to_string(), 1);
    counts.insert("total".to_string(), 1);
    FourLayerMetrics {
        ts_s,
        device_id: device_id.to_string(),
        host: "tdpi".to_string(),
        layers: FourLayers {
            hardware: HardwareLayerMetrics {
                board: "TDPI-V2-Ascend310B1".to_string(),
                cpu_load1: 2.35,
                mem_used_mb: 937.1,
                mem_total_mb: 31637.4,
                npu: NpuMetrics {
                    available: true,
                    chip: Some("Ascend310B1".to_string()),
                    temp_c: Some(45.0),
                    aicore_pct: Some(8.0),
                    mem_used_mb: Some(605.0),
                    error: None,
                },
            },
            middleware: MiddlewareLayerMetrics {
                dora_version: "1.1.0".to_string(),
                flow_name: Some("arp_310b1_live".to_string()),
                flow_uuid: Some(FLOW_UUID.to_string()),
                nodes_alive: 3,
                nodes: vec![
                    "sensor_source".to_string(),
                    "sensorsync_align3".to_string(),
                    "telemetry_sink".to_string(),
                ],
            },
            driver: DriverLayerMetrics {
                arp_sdk_version: "0.2.0a2".to_string(),
                robot_state: "HOLDING".to_string(),
                executed_counts: counts,
            },
            task: TaskLayerMetrics {
                active_channel: format!("dviz/{device_id}/f072/*"),
                live_state: live_state.to_string(),
            },
        },
    }
}

/// 同时兼容 Zenoh 1.x 标准 `;` 分隔与 `&` 分隔查询参数。
fn parse_query_params(selector_or_params: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let qs = match selector_or_params.split_once('?') {
        Some((_, rest)) => rest,
        None => selector_or_params,
    };
    for part in qs.split([';', '&']) {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            out.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    out
}

struct SimulatedDiagnosticsBoard {
    session: zenoh::Session,
    port: u16,
    robot_id: String,
    history: Arc<Mutex<Vec<FourLayerMetrics>>>,
    last_selector: Arc<Mutex<String>>,
    node_events: Arc<Mutex<BTreeMap<String, usize>>>,
    max_reply_items: Arc<Mutex<usize>>,
    _history_qble: Box<dyn Any>,
    live_handles: Vec<Box<dyn Any>>,
}

impl SimulatedDiagnosticsBoard {
    fn new(robot_id: &str) -> Self {
        let port = free_port();
        let mut config = zenoh::Config::default();
        config.insert_json5("mode", r#""peer""#).unwrap();
        config
            .insert_json5("listen/endpoints", &format!(r#"["tcp/127.0.0.1:{port}"]"#))
            .unwrap();
        config.insert_json5("connect/endpoints", "[]").unwrap();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        config
            .insert_json5("transport/shared_memory/enabled", "false")
            .unwrap();
        let session = zenoh::open(config).wait().expect("open board peer");

        let mut initial_nodes = BTreeMap::new();
        for name in ["sensor_source", "sensorsync_align3", "telemetry_sink"] {
            initial_nodes.insert(name.to_string(), 0usize);
        }
        let node_events = Arc::new(Mutex::new(initial_nodes));
        let history: Arc<Mutex<Vec<FourLayerMetrics>>> = Arc::new(Mutex::new(Vec::new()));
        let last_selector = Arc::new(Mutex::new(String::new()));
        let max_reply_items = Arc::new(Mutex::new(200usize));

        let history_sink = Arc::clone(&history);
        let selector_sink = Arc::clone(&last_selector);
        let cap_sink = Arc::clone(&max_reply_items);
        let hist_key = history_key(robot_id).unwrap();
        let reply_hist_key = hist_key.clone();

        let history_qble = session
            .declare_queryable(hist_key)
            .callback(move |query| {
                let selector = query.selector().to_string();
                *selector_sink.lock().unwrap() = selector.clone();
                let raw_params = query.parameters().as_str();
                let params = if !raw_params.is_empty() {
                    parse_query_params(raw_params)
                } else {
                    parse_query_params(&selector)
                };
                let dev = params.get("device_id").cloned().unwrap_or_default();
                let start_ts: f64 = params
                    .get("start_ts")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.0);
                let end_ts: f64 = params
                    .get("end_ts")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(f64::MAX);

                let matched: Vec<FourLayerMetrics> = {
                    let guard = history_sink.lock().unwrap();
                    guard
                        .iter()
                        .filter(|m| {
                            (dev.is_empty() || dev == "*" || m.device_id == dev)
                                && (start_ts <= m.ts_s && m.ts_s <= end_ts)
                        })
                        .cloned()
                        .collect()
                };
                let cap = *cap_sink.lock().unwrap();
                let total_matched = matched.len();
                let skip = total_matched.saturating_sub(cap);
                let items: Vec<FourLayerMetrics> = matched.into_iter().skip(skip).collect();
                let count = items.len();
                let reply = DiagnosticsHistoryReply {
                    device_id: if dev.is_empty() { "*".to_string() } else { dev },
                    start_ts,
                    end_ts,
                    count,
                    total_matched,
                    truncated: total_matched > count,
                    items,
                };
                let payload = serde_json::to_vec(&reply).unwrap();
                let _ = query.reply(reply_hist_key.clone(), payload).wait();
            })
            .wait()
            .expect("declare history queryable");

        let mut board = Self {
            session,
            port,
            robot_id: robot_id.to_string(),
            history,
            last_selector,
            node_events,
            max_reply_items,
            _history_qble: Box::new(history_qble),
            live_handles: Vec::new(),
        };
        board.connect_live_channel();
        board
    }

    fn endpoint(&self) -> String {
        format!("tcp/127.0.0.1:{}", self.port)
    }

    fn address(&self) -> Address {
        Address {
            host: "127.0.0.1".to_string(),
            port: self.port,
            robot: Some(self.robot_id.clone()),
        }
    }

    fn last_selector(&self) -> String {
        self.last_selector.lock().unwrap().clone()
    }

    fn set_max_reply_items(&self, cap: usize) {
        *self.max_reply_items.lock().unwrap() = cap;
    }

    fn connect_live_channel(&mut self) {
        self.live_handles.clear();
        let router = format!("dviz/{}/f072", self.robot_id);
        let token = self
            .session
            .liveliness()
            .declare_token(format!("{router}/alive"))
            .wait()
            .expect("declare liveliness token");
        self.live_handles.push(Box::new(token));

        let snap_key = format!("{router}/snapshot");
        let reply_snap_key = snap_key.clone();
        let robot_id = self.robot_id.clone();
        let events_ref = Arc::clone(&self.node_events);
        let snap_qble = self
            .session
            .declare_queryable(snap_key)
            .callback(move |query| {
                let guard = events_ref.lock().unwrap();
                let total_events: usize = guard.values().copied().sum();
                let nodes: Vec<Value> = guard
                    .iter()
                    .map(|(nid, ev)| json!({ "node_id": nid, "events": *ev }))
                    .collect();
                let body = json!({
                    "schema": "dorobot-live-status/2",
                    "host": "tdpi",
                    "robot_id": robot_id,
                    "state": "streaming",
                    "notices": [],
                    "runs": [{
                        "dataflow_id": FLOW_UUID,
                        "events": total_events,
                        "nodes": nodes,
                    }]
                })
                .to_string();
                let _ = query
                    .reply(reply_snap_key.clone(), body.into_bytes())
                    .wait();
            })
            .wait()
            .expect("declare snapshot queryable");
        self.live_handles.push(Box::new(snap_qble));

        self.session
            .put(
                format!("{router}/state"),
                state_message("streaming", None).into_bytes(),
            )
            .wait()
            .expect("publish streaming state");
    }

    fn disconnect_live_channel(&mut self) {
        let router = format!("dviz/{}/f072", self.robot_id);
        self.session
            .put(
                format!("{router}/state"),
                state_message("ended", Some("controlled F-07.2 disconnect drill")).into_bytes(),
            )
            .wait()
            .expect("publish ended state");
        thread::sleep(Duration::from_millis(60));
        self.live_handles.clear();
    }

    fn publish_metric(&self, sample: FourLayerMetrics, expect_subscriber: bool) {
        self.history.lock().unwrap().push(sample.clone());
        let key = metrics_key(&self.robot_id).unwrap();
        let publisher = self
            .session
            .declare_publisher(key.clone())
            .congestion_control(CongestionControl::Block)
            .wait()
            .expect("declare metrics publisher");
        if expect_subscriber {
            assert!(
                wait_until(SETTLE, || {
                    publisher
                        .matching_status()
                        .wait()
                        .is_ok_and(|st| st.matching())
                }),
                "四层指标订阅者未匹配: {key}"
            );
        }
        publisher
            .put(serde_json::to_vec(&sample).unwrap())
            .wait()
            .expect("publish metric");
    }

    /// 模拟真实 Dora 节点产生一条日志事件（驱动快照 `events` 真实增长）。
    fn emit_real_node_log(&self, node_id: &str, message: &str) {
        {
            let mut guard = self.node_events.lock().unwrap();
            *guard.entry(node_id.to_string()).or_insert(0) += 1;
        }
        let key = format!("dviz/{}/f072/logs", self.robot_id);
        let publisher = self
            .session
            .declare_publisher(key.clone())
            .congestion_control(CongestionControl::Block)
            .wait()
            .expect("declare log publisher");
        assert!(
            wait_until(SETTLE, || {
                publisher
                    .matching_status()
                    .wait()
                    .is_ok_and(|st| st.matching())
            }),
            "#67 日志订阅者未匹配: {key}"
        );
        let envelope = json!({
            "type": "log",
            "timestamp": null,
            "data": {
                "level": "INFO",
                "message": message,
                "node_id": node_id,
                "metadata": {
                    "dataflow_id": FLOW_UUID,
                    "target": "node",
                    "timestamp": "2026-12-21T04:04:36Z",
                    "stream": "stdout",
                }
            }
        });
        publisher
            .put(serde_json::to_vec(&envelope).unwrap())
            .wait()
            .expect("publish real node log");
    }
}

#[test]
fn four_layer_metrics_history_query_and_live_reconnect_over_zenoh() {
    let mut board = SimulatedDiagnosticsBoard::new(ROBOT_ID);
    let client = open_peer_client(&board.endpoint());

    // 1. 订阅实时四层指标并验证 recv_timeout + drain 强类型解码
    let metrics_sub =
        subscribe_four_layer_metrics(&client, ROBOT_ID).expect("subscribe 4-layer metrics");
    assert_eq!(metrics_sub.robot_id(), ROBOT_ID);

    board.publish_metric(sample_metric(ROBOT_ID, 1000.0, "streaming"), true);
    let first = metrics_sub
        .recv_timeout(SETTLE)
        .expect("receive first 4-layer metric sample");
    assert_eq!(first.device_id, ROBOT_ID);
    assert_eq!(first.host, "tdpi");
    assert!(first.layers.hardware.npu.available);
    assert_eq!(
        first.layers.hardware.npu.chip.as_deref(),
        Some("Ascend310B1")
    );
    assert_eq!(first.layers.middleware.dora_version, "1.1.0");
    assert_eq!(first.layers.middleware.nodes_alive, 3);
    assert_eq!(first.layers.driver.arp_sdk_version, "0.2.0a2");
    assert_eq!(first.layers.task.live_state, "streaming");

    for ts in [1010.0, 1020.0, 1030.0] {
        board.publish_metric(sample_metric(ROBOT_ID, ts, "streaming"), true);
    }
    assert!(
        wait_until(SETTLE, || !metrics_sub.drain().is_empty()),
        "后续指标样本应可通过 drain 取出"
    );

    // 2. 按设备 + 时间窗执行 Zenoh 历史查询（验证 `;` 标准参数语法、count == items.len() 与截断标记）
    let mut matched = None;
    for _ in 0..25 {
        if let Ok(reply) = query_diagnostics_history(
            &client,
            ROBOT_ID,
            Some(ROBOT_ID),
            1005.0,
            1025.0,
            Duration::from_millis(1500),
        ) {
            matched = Some(reply);
            break;
        }
        thread::sleep(Duration::from_millis(80));
    }
    let matched = matched.expect("query matching history window");
    assert!(
        board.last_selector().contains(';'),
        "Zenoh 1.x 查询参数必须使用 `;` 分隔: {}",
        board.last_selector()
    );
    assert!(!board.last_selector().contains('&'));
    assert_eq!(matched.device_id, ROBOT_ID);
    assert_eq!(matched.count, 2);
    assert_eq!(matched.count, matched.items.len());
    assert_eq!(matched.total_matched, 2);
    assert!(!matched.truncated);
    let matched_ts: Vec<f64> = matched.items.iter().map(|m| m.ts_s).collect();
    assert_eq!(matched_ts, vec![1010.0, 1020.0]);

    // 单次返回上限截断时，必须保持 count == items.len() 且 total_matched / truncated 诚实反映
    board.set_max_reply_items(1);
    let truncated = query_diagnostics_history(
        &client,
        ROBOT_ID,
        Some(ROBOT_ID),
        1005.0,
        1035.0,
        SETTLE,
    )
    .expect("query truncated history window");
    assert_eq!(truncated.count, 1);
    assert_eq!(truncated.items.len(), 1);
    assert_eq!(truncated.total_matched, 3);
    assert!(truncated.truncated);
    assert_eq!(truncated.items[0].ts_s, 1030.0);
    board.set_max_reply_items(200);

    let foreign = query_diagnostics_history(
        &client,
        ROBOT_ID,
        Some("nonexistent-bot"),
        0.0,
        99_999.0,
        SETTLE,
    )
    .expect("query foreign device history");
    assert_eq!(foreign.count, 0, "异设备过滤必须返回 0 条");
    assert_eq!(foreign.total_matched, 0);
    assert!(!foreign.truncated);
    assert!(foreign.items.is_empty());

    let out_of_window = query_diagnostics_history(
        &client,
        ROBOT_ID,
        Some(ROBOT_ID),
        5_000.0,
        6_000.0,
        SETTLE,
    )
    .expect("query out-of-window history");
    assert_eq!(out_of_window.count, 0, "超出时间窗必须返回 0 条");
    assert!(out_of_window.items.is_empty());

    // 3. 同一端点上 `open_zen` 接入 `#67` 实时通道：初始零伪造快照 -> 真实节点日志 -> 断连演练 -> 重连恢复
    let mut link = match open_zen(&board.address()) {
        ZenOpened::Streaming(link) => link,
        ZenOpened::Ambiguous(list) => panic!("已指定设备名不该返回 Ambiguous: {list:?}"),
        ZenOpened::Unreachable(err) => panic!("open_zen 连接失败: {err}"),
    };

    let mut seed = None;
    for _ in 0..40 {
        if let Some(found) = link.snapshot() {
            seed = Some(found);
            break;
        }
        thread::sleep(Duration::from_millis(80));
    }
    let seed = seed.expect("首次 #67 快照应当可读");
    assert_eq!(seed.host.as_deref(), Some("tdpi"));
    assert_eq!(seed.runs.len(), 1);
    assert_eq!(seed.runs[0].dataflow_id, FLOW_UUID);
    assert_eq!(
        seed.runs[0].events, 0,
        "无真实节点日志前 events 必须诚实为 0"
    );

    board.emit_real_node_log("sensor_source", "[sensor_source] emitted frame seq=1");
    let mut saw_alive = false;
    let mut saw_record = false;
    assert!(
        wait_until(SETTLE, || {
            for item in link.drain() {
                match item {
                    Arrival::Alive => saw_alive = true,
                    Arrival::Record(rec) if rec.contains("emitted frame seq=1") => {
                        saw_record = true
                    }
                    _ => {}
                }
            }
            saw_alive && saw_record
        }),
        "应当同时收到 #67 Arrival::Alive 与真实节点日志记录"
    );

    board.disconnect_live_channel();
    let mut saw_disconnect = false;
    assert!(
        wait_until(SETTLE, || {
            for item in link.drain() {
                match item {
                    Arrival::Gone => saw_disconnect = true,
                    Arrival::State(st) if st.is_over() => saw_disconnect = true,
                    _ => {}
                }
            }
            saw_disconnect
        }),
        "断连后 Studio 必须检出 Gone 或 BoardState::is_over()"
    );
    link.close();
    drop(link);

    board.connect_live_channel();
    let mut link2 = match open_zen(&board.address()) {
        ZenOpened::Streaming(link) => link,
        other => panic!(
            "重连 open_zen 失败: {}",
            match other {
                ZenOpened::Ambiguous(s) => format!("ambiguous {s:?}"),
                ZenOpened::Unreachable(e) => e,
                ZenOpened::Streaming(_) => unreachable!(),
            }
        ),
    };
    let mut recon_seed = None;
    for _ in 0..40 {
        if let Some(found) = link2.snapshot() {
            recon_seed = Some(found);
            break;
        }
        thread::sleep(Duration::from_millis(80));
    }
    let recon_seed = recon_seed.expect("重连后应当恢复读取新快照");
    assert_eq!(recon_seed.host.as_deref(), Some("tdpi"));
    assert_eq!(recon_seed.runs.len(), 1);
    assert_eq!(recon_seed.runs[0].events, 1);

    board.emit_real_node_log("telemetry_sink", "[sink] aligned triple seq=1");
    assert!(
        wait_until(SETTLE, || {
            link2.drain().into_iter().any(|item| match item {
                Arrival::Record(rec) => rec.contains("aligned triple seq=1"),
                _ => false,
            })
        }),
        "重连后应当继续接收真实节点日志"
    );
    link2.close();
}

// =============================================================================
// 跨机 310B1 真板正式联调入口（`--ignored`）
// =============================================================================

/// RAII 租约释放守卫：中途任何断言 panic 时自动归还 ARP lease，防止板端遗留锁死租约。
struct ArpLeaseGuard(Option<ArpRemoteBackend<ArpWsClient>>);

impl ArpLeaseGuard {
    fn new(backend: ArpRemoteBackend<ArpWsClient>) -> Self {
        Self(Some(backend))
    }

    fn as_mut(&mut self) -> &mut ArpRemoteBackend<ArpWsClient> {
        self.0.as_mut().expect("ArpRemoteBackend active")
    }

    fn release_now(&mut self) -> Result<(), ArpError> {
        if let Some(mut arp) = self.0.take() {
            if !matches!(arp.state(), ArpState::Disconnected | ArpState::Connected) {
                arp.release_lease()?;
            }
        }
        Ok(())
    }
}

impl Drop for ArpLeaseGuard {
    fn drop(&mut self) {
        if let Some(mut arp) = self.0.take() {
            if !matches!(arp.state(), ArpState::Disconnected | ArpState::Connected) {
                let _ = arp.release_lease();
            }
        }
    }
}

fn env_flag(name: &str) -> bool {
    env::var(name)
        .ok()
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
}

fn open_board_zenoh_client(endpoint: &str) -> zenoh::Session {
    let endpoints = serde_json::to_string(&[endpoint]).unwrap();
    let mut config = zenoh::Config::default();
    for (key, value) in [
        ("mode", r#""client""#),
        ("connect/endpoints", endpoints.as_str()),
        ("connect/timeout_ms", "5000"),
        ("scouting/multicast/enabled", "false"),
        ("scouting/gossip/enabled", "false"),
        ("transport/shared_memory/enabled", "false"),
    ] {
        config.insert_json5(key, value).expect("zenoh client config");
    }
    zenoh::open(config)
        .wait()
        .expect("open zenoh client session to 310B1 board")
}

fn arp_rpc_with_auth(
    session: &zenoh::Session,
    robot_id: &str,
    verb: &str,
    args: Value,
    drill_token: Option<&str>,
    timeout: Duration,
) -> Value {
    let resp_key = format!("robot/{robot_id}/cmd/response");
    let req_key = format!("robot/{robot_id}/cmd/request");
    let sub = session
        .declare_subscriber(&resp_key)
        .wait()
        .expect("subscribe cmd/response");
    thread::sleep(Duration::from_millis(80));
    let id = format!("req-{}", Uuid::new_v4());
    let mut envelope = json!({
        "envelope_version": "1.0",
        "spec_version": "1.0.0",
        "request_id": id,
        "target": robot_id,
        "verb": verb,
        "args": args,
    });
    if let Some(tok) = drill_token {
        envelope["auth"] = json!({ "token": tok });
    }
    session
        .put(&req_key, serde_json::to_vec(&envelope).unwrap())
        .wait()
        .expect("put cmd/request");

    let deadline = Instant::now() + timeout;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match sub.recv_timeout(left) {
            Ok(Some(sample)) => {
                let bytes = sample.payload().to_bytes();
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    if v.get("request_id").and_then(Value::as_str) == Some(id.as_str()) {
                        return v;
                    }
                }
            }
            _ => break,
        }
    }
    panic!("ARP RPC timeout for verb={verb} request_id={id}");
}

fn arp_rpc(
    session: &zenoh::Session,
    robot_id: &str,
    verb: &str,
    args: Value,
    timeout: Duration,
) -> Value {
    arp_rpc_with_auth(session, robot_id, verb, args, None, timeout)
}

/// 解析要执行的跨机子项：默认仅运行只读 `f07_2`，只有显式 `BOARD_E2E_ALLOW_CONTROL=1`
/// 或 `BOARD_E2E_TASKS` 显式列出 `f03_1` 时才允许触发租约/急停/航点控制。
fn parse_selected_tasks(has_ws_url: bool, allow_control_env: bool) -> (BTreeSet<String>, bool) {
    if let Ok(raw) = env::var("BOARD_E2E_TASKS") {
        let parsed: BTreeSet<String> = raw
            .split(',')
            .map(|s| {
                s.trim()
                    .to_ascii_lowercase()
                    .replace('-', "_")
                    .replace('.', "_")
            })
            .filter(|s| !s.is_empty())
            .collect();
        if !parsed.is_empty() {
            let allow_control = allow_control_env || parsed.contains("f03_1");
            return (parsed, allow_control);
        }
    }
    if allow_control_env && has_ws_url {
        let all = ["f03_1", "f05_1", "f03_2", "f07_1", "f07_2"]
            .into_iter()
            .map(str::to_string)
            .collect();
        (all, true)
    } else {
        (["f07_2"].into_iter().map(str::to_string).collect(), false)
    }
}

#[test]
#[ignore = "requires live 310B1 board ARP stack (set BOARD_E2E_* env vars)"]
fn cross_machine_310b1_arp_studio_e2e() {
    let zenoh_endpoint = env::var("BOARD_E2E_ZENOH_ENDPOINT")
        .unwrap_or_else(|_| "tcp/192.168.1.100:17447".to_string());
    let board_host = env::var("BOARD_E2E_HOST").unwrap_or_else(|_| "192.168.1.100".to_string());
    let zenoh_port: u16 = env::var("BOARD_E2E_ZENOH_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .or_else(|| {
            zenoh_endpoint
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse().ok())
        })
        .unwrap_or(17447);
    let robot_id =
        env::var("BOARD_E2E_ROBOT_ID").unwrap_or_else(|_| "tdpi-g1-310b1".to_string());
    let ws_url = env::var("BOARD_E2E_WS_URL").ok().filter(|s| !s.is_empty());
    let token = env::var("BOARD_E2E_TOKEN").ok().filter(|s| !s.is_empty());
    let report_path = env::var("BOARD_E2E_REPORT_PATH")
        .ok()
        .filter(|s| !s.is_empty());
    let disconnect_verb = env::var("BOARD_E2E_DISCONNECT_VERB")
        .unwrap_or_else(|_| "diagnostics.disconnect_live".to_string());
    let reconnect_verb = env::var("BOARD_E2E_RECONNECT_VERB")
        .unwrap_or_else(|_| "diagnostics.reconnect_live".to_string());
    let drill_token = env::var("BOARD_E2E_DRILL_TOKEN")
        .ok()
        .filter(|s| !s.is_empty());
    let skip_drill = env_flag("BOARD_E2E_SKIP_DRILL");
    let expect_live_logs = env_flag("BOARD_E2E_EXPECT_LIVE_LOGS");

    let (tasks, allow_control) =
        parse_selected_tasks(ws_url.is_some(), env_flag("BOARD_E2E_ALLOW_CONTROL"));
    let session = open_board_zenoh_client(&zenoh_endpoint);

    let safety_sub = if tasks.contains("f05_1") {
        Some(
            session
                .declare_subscriber(format!("robot/{robot_id}/safety_event"))
                .wait()
                .expect("subscribe safety_event"),
        )
    } else {
        None
    };
    let state_sub = if allow_control && tasks.contains("f03_1") {
        Some(
            session
                .declare_subscriber(format!("robot/{robot_id}/state"))
                .wait()
                .expect("subscribe state"),
        )
    } else {
        None
    };
    let metrics_sub = if tasks.contains("f07_2") {
        Some(
            subscribe_four_layer_metrics(&session, &robot_id)
                .expect("subscribe_four_layer_metrics on 310B1"),
        )
    } else {
        None
    };
    thread::sleep(Duration::from_millis(200));

    let mut report = serde_json::Map::new();
    report.insert(
        "evidence_class".into(),
        json!("BOARD_310B1_PC_STUDIO_REAL_ARP"),
    );
    report.insert("board_host".into(), json!(board_host));
    report.insert("robot_id".into(), json!(robot_id));
    report.insert("zenoh_endpoint".into(), json!(zenoh_endpoint));
    if let Some(ref url) = ws_url {
        report.insert("ws_url".into(), json!(url));
    }

    let mut lease_guard: Option<ArpLeaseGuard> = None;
    let mut caps_model = String::new();

    if allow_control && tasks.contains("f03_1") {
        let url = ws_url
            .as_deref()
            .expect("BOARD_E2E_WS_URL required when f03_1 control is enabled");
        let tok = token
            .as_deref()
            .expect("BOARD_E2E_TOKEN required when f03_1 control is enabled");
        let client =
            ArpWsClient::new(url, tok, &robot_id, session.clone()).expect("ArpWsClient::new");
        let mut arp = ArpRemoteBackend::new(client);
        arp.connect().expect("Studio ARP connect to 310B1");
        caps_model = arp.capabilities().expect("310B1 capabilities").model.clone();
        assert_eq!(arp.verb_set(), VerbSet::Generic);
        arp.open_and_claim_lease()
            .expect("claim ARP lease on 310B1");
        let mut guard = ArpLeaseGuard::new(arp);
        assert_eq!(guard.as_mut().state(), ArpState::LeaseHeld);
        guard
            .as_mut()
            .maintain_lease()
            .expect("ARP lease heartbeat healthy after claim");

        guard
            .as_mut()
            .enable_teleop(TeleopMode::LowcmdSim)
            .expect("enable teleop on 310B1");
        assert_eq!(guard.as_mut().state(), ArpState::TeleopEnabled);
        guard.as_mut().emergency_stop().expect("estop on 310B1");
        assert_eq!(guard.as_mut().state(), ArpState::Estopped);
        guard
            .as_mut()
            .stand_up_reset()
            .expect("reset/rearm on 310B1");
        assert!(matches!(
            guard.as_mut().state(),
            ArpState::LeaseHeld | ArpState::Connected
        ));
        if guard.as_mut().state() == ArpState::Connected {
            guard
                .as_mut()
                .open_and_claim_lease()
                .expect("reclaim lease after reset");
        }
        guard
            .as_mut()
            .maintain_lease()
            .expect("ARP lease heartbeat healthy after reset");
        lease_guard = Some(guard);
    }

    if tasks.contains("f05_1") {
        let m_ok = arp_rpc(
            &session,
            &robot_id,
            "f051.check_motion",
            json!({"vx": 0.4, "vy": 0.0, "omega": 0.2, "duration": 1.0}),
            Duration::from_secs(5),
        );
        assert_eq!(m_ok["ok"], true, "valid motion must pass: {m_ok}");
        let m_bad = arp_rpc(
            &session,
            &robot_id,
            "f051.check_motion",
            json!({"vx": 5.0, "vy": 0.0, "omega": 0.0, "duration": 1.0}),
            Duration::from_secs(5),
        );
        assert_eq!(m_bad["ok"], false, "oob motion must reject: {m_bad}");
        assert_eq!(m_bad["code"], "E_PARAM_OUT_OF_RANGE");
        assert_eq!(
            m_bad["data"]["executed_total"], m_ok["data"]["executed_total"],
            "rejected motion must not change executed_total"
        );

        let n_ok = arp_rpc(
            &session,
            &robot_id,
            "f051.check_nav",
            json!({"x": 2.0, "y": 2.0, "yaw_rad": 0.1}),
            Duration::from_secs(5),
        );
        assert_eq!(n_ok["ok"], true, "valid nav must pass: {n_ok}");
        let n_bad = arp_rpc(
            &session,
            &robot_id,
            "f051.check_nav",
            json!({"x": 4.0, "y": 4.0, "yaw_rad": 0.0}),
            Duration::from_secs(5),
        );
        assert_eq!(n_bad["ok"], false, "obstacle nav must reject: {n_bad}");
        assert_eq!(n_bad["code"], "E_NAV_OBSTACLE");
        assert_eq!(
            n_bad["data"]["executed_total"], n_ok["data"]["executed_total"],
            "rejected nav must not change executed_total"
        );

        let a_ok = arp_rpc(
            &session,
            &robot_id,
            "f051.check_arm",
            json!({"joints_rad": [0.3, -0.4, 0.5, 0.0, 0.2, -0.1]}),
            Duration::from_secs(5),
        );
        assert_eq!(a_ok["ok"], true, "valid arm must pass: {a_ok}");
        let a_bad = arp_rpc(
            &session,
            &robot_id,
            "f051.check_arm",
            json!({"joints_rad": [3.8, 0.0, 0.0, 0.0, 0.0, 0.0]}),
            Duration::from_secs(5),
        );
        assert_eq!(a_bad["ok"], false, "oob arm must reject: {a_bad}");
        assert_eq!(a_bad["code"], "E_JOINT_LIMIT_EXCEEDED");

        let valid_executed_total = a_ok["data"]["executed_total"]
            .as_i64()
            .expect("a_ok.data.executed_total must be integer");
        let after_reject_total = a_bad["data"]["executed_total"]
            .as_i64()
            .expect("a_bad.data.executed_total must be integer");
        let rejected_executed_delta = after_reject_total - valid_executed_total;
        assert_eq!(
            rejected_executed_delta, 0,
            "rejected arm command must not alter executed_total"
        );

        let mut safety_events = Vec::new();
        if let Some(ref sub) = safety_sub {
            while let Ok(Some(sample)) = sub.recv_timeout(Duration::from_millis(250)) {
                if let Ok(v) = serde_json::from_slice::<Value>(&sample.payload().to_bytes()) {
                    safety_events.push(v);
                }
            }
        }
        assert!(
            safety_events.len() >= 3,
            "expected >=3 safety_event messages from 310B1, got {}",
            safety_events.len()
        );
        report.insert(
            "f05_1".into(),
            json!({
                "passed": true,
                "valid_executed_total": valid_executed_total,
                "rejected_executed_delta": rejected_executed_delta,
                "safety_events_received": safety_events.len(),
                "cases": {
                    "motion_valid": m_ok["data"],
                    "motion_oob_reject": {"code": m_bad["code"], "msg": m_bad["msg"], "data": m_bad["data"]},
                    "nav_valid": n_ok["data"],
                    "nav_obstacle_reject": {"code": n_bad["code"], "msg": n_bad["msg"], "data": n_bad["data"]},
                    "arm_valid": a_ok["data"],
                    "arm_oob_reject": {"code": a_bad["code"], "msg": a_bad["msg"], "data": a_bad["data"]},
                },
            }),
        );
    }

    if allow_control && tasks.contains("f03_1") {
        if let Some(ref mut guard) = lease_guard {
            guard
                .as_mut()
                .maintain_lease()
                .expect("ARP lease heartbeat healthy before waypoints");
        }
        let mut waypoints = Vec::new();
        for (wp_id, x, y) in [("wp-1", 1.5, 1.0), ("wp-2", 2.5, 6.0), ("wp-3", 7.0, 8.0)] {
            let r = arp_rpc(
                &session,
                &robot_id,
                "f031.submit_waypoint",
                json!({"waypoint_id": wp_id, "x": x, "y": y}),
                Duration::from_secs(5),
            );
            assert_eq!(r["ok"], true, "valid waypoint failed: {r}");
            assert_eq!(
                r["data"]["task_states"],
                json!(["ACCEPTED", "RUNNING", "SUCCEEDED"])
            );
            waypoints.push(r["data"].clone());
        }
        let wp_bad = arp_rpc(
            &session,
            &robot_id,
            "f031.submit_waypoint",
            json!({"waypoint_id": "wp-obstacle", "x": 4.0, "y": 4.0}),
            Duration::from_secs(5),
        );
        assert_eq!(wp_bad["ok"], false, "obstacle waypoint must reject: {wp_bad}");
        let mut state_samples = 0usize;
        if let Some(ref sub) = state_sub {
            while let Ok(Some(_)) = sub.recv_timeout(Duration::from_millis(200)) {
                state_samples += 1;
                if state_samples >= 3 {
                    break;
                }
            }
        }
        assert!(state_samples >= 1, "expected live robot/state samples");
        report.insert(
            "f03_1".into(),
            json!({
                "passed": true,
                "model": caps_model,
                "verb_set": "Generic",
                "lease_teleop_estop_rearm_verified": true,
                "waypoints_succeeded": waypoints,
                "obstacle_waypoint_rejected": {"code": wp_bad["code"], "msg": wp_bad["msg"], "data": wp_bad["data"]},
                "live_state_samples_received": state_samples,
            }),
        );
    }

    if tasks.contains("f03_2") {
        let sync_sub = session
            .declare_subscriber(format!("robot/{robot_id}/sensorsync/status"))
            .wait()
            .expect("subscribe sensorsync/status");
        thread::sleep(Duration::from_millis(100));
        let sync_resp = arp_rpc(
            &session,
            &robot_id,
            "f032.get_sensorsync",
            json!({}),
            Duration::from_secs(5),
        );
        assert_eq!(sync_resp["ok"], true, "f032.get_sensorsync failed: {sync_resp}");
        let sync_sample = sync_sub
            .recv_timeout(Duration::from_secs(5))
            .expect("recv sensorsync")
            .expect("sensorsync sample");
        let sync_payload: Value =
            serde_json::from_slice(&sync_sample.payload().to_bytes()).expect("sync json");
        assert!(sync_payload["aligned_triples"].as_u64().unwrap_or(0) >= 40);
        assert!(sync_payload["max_skew_ms"].as_f64().unwrap_or(999.0) <= 50.0);
        report.insert(
            "f03_2".into(),
            json!({
                "passed": true,
                "sensorsync": sync_payload,
            }),
        );
    }

    if tasks.contains("f07_1") {
        let f071_resp = arp_rpc(
            &session,
            &robot_id,
            "f071.run_cli_and_export",
            json!({}),
            Duration::from_secs(30),
        );
        assert_eq!(f071_resp["ok"], true, "f071 CLI/export failed: {f071_resp}");
        let f071 = f071_resp["data"].clone();
        assert_eq!(f071["status_json_rc"], 0);
        assert_eq!(f071["logs_all_rc"], 0);
        assert_eq!(f071["status_export_rc"], 0);
        report.insert(
            "f07_1".into(),
            json!({
                "passed": true,
                "live_cli_and_bundle": f071,
            }),
        );
    }

    if tasks.contains("f07_2") {
        let addr = Address {
            host: board_host.clone(),
            port: zenoh_port,
            robot: Some(robot_id.clone()),
        };
        let mut link = match open_zen(&addr) {
            ZenOpened::Streaming(l) => l,
            ZenOpened::Ambiguous(list) => panic!("unexpected ambiguous robots: {list:?}"),
            ZenOpened::Unreachable(err) => panic!("live_status::open_zen failed: {err}"),
        };
        let initial_seed = link.snapshot().expect("initial #67 snapshot seed from 310B1");
        assert!(initial_seed.host.is_some());

        let mut got_alive = false;
        let mut got_records = 0usize;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !(got_alive && (!expect_live_logs || got_records >= 1)) {
            for item in link.drain() {
                match item {
                    Arrival::Alive => got_alive = true,
                    Arrival::Record(_) => got_records += 1,
                    _ => {}
                }
            }
            if got_alive && !expect_live_logs {
                // 再短暂排空一次已到达的真实日志（若有），不依赖伪造心跳凑数
                thread::sleep(Duration::from_millis(120));
                for item in link.drain() {
                    if matches!(item, Arrival::Record(_)) {
                        got_records += 1;
                    }
                }
                break;
            }
            thread::sleep(Duration::from_millis(80));
        }
        assert!(got_alive, "expected Arrival::Alive from 310B1 #67 channel");
        if expect_live_logs {
            assert!(
                got_records >= 1,
                "BOARD_E2E_EXPECT_LIVE_LOGS=1 set, expected >=1 real Dora log record"
            );
        }

        let live_metric = metrics_sub
            .as_ref()
            .expect("metrics_sub")
            .recv_timeout(Duration::from_secs(5))
            .expect("receive FourLayerMetrics from 310B1");
        assert!(live_metric.layers.hardware.npu.available);
        assert_eq!(live_metric.layers.middleware.dora_version, "1.1.0");

        // 以刚收到的板端样本时间戳为基准，消除 PC 与开发板系统时钟偏差
        let anchor_ts = live_metric.ts_s;
        let hist_match = query_diagnostics_history(
            &session,
            &robot_id,
            Some(&robot_id),
            anchor_ts - 120.0,
            anchor_ts + 10.0,
            Duration::from_secs(5),
        )
        .expect("query matching history on 310B1");
        assert_eq!(hist_match.count, hist_match.items.len());
        assert!(
            hist_match.count >= 1,
            "expected >=1 history sample on 310B1 anchored at board ts={anchor_ts}, got {}",
            hist_match.count
        );

        let hist_other = query_diagnostics_history(
            &session,
            &robot_id,
            Some("nonexistent-bot"),
            0.0,
            9_999_999_999.0,
            Duration::from_secs(5),
        )
        .expect("query nonexistent device on 310B1");
        assert_eq!(hist_other.count, 0, "other device filter must return 0");

        let mut graceful_disconnect_drill_detected = false;
        let mut reconnect_snapshot_runs = 0usize;
        if !skip_drill {
            let drill_args = match drill_token.as_deref() {
                Some(tok) => json!({ "drill_token": tok }),
                None => json!({}),
            };
            let disc = arp_rpc_with_auth(
                &session,
                &robot_id,
                &disconnect_verb,
                drill_args.clone(),
                drill_token.as_deref(),
                Duration::from_secs(5),
            );
            assert_eq!(disc["ok"], true, "disconnect drill RPC failed: {disc}");
            let d_deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < d_deadline && !graceful_disconnect_drill_detected {
                for item in link.drain() {
                    match item {
                        Arrival::Gone => graceful_disconnect_drill_detected = true,
                        Arrival::State(st) if st.is_over() => {
                            graceful_disconnect_drill_detected = true
                        }
                        _ => {}
                    }
                }
                thread::sleep(Duration::from_millis(60));
            }
            assert!(
                graceful_disconnect_drill_detected,
                "Studio must detect board #67 channel disconnect drill"
            );
            link.close();
            drop(link);

            let recon = arp_rpc_with_auth(
                &session,
                &robot_id,
                &reconnect_verb,
                drill_args,
                drill_token.as_deref(),
                Duration::from_secs(5),
            );
            assert_eq!(recon["ok"], true, "reconnect drill RPC failed: {recon}");
            thread::sleep(Duration::from_millis(300));
            let mut link2 = match open_zen(&addr) {
                ZenOpened::Streaming(l) => l,
                _ => panic!("reconnect open_zen failed"),
            };
            let recon_seed = link2.snapshot().expect("reconnected #67 snapshot seed");
            reconnect_snapshot_runs = recon_seed.runs.len();
            let mut recon_alive = false;
            let r_deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < r_deadline && !recon_alive {
                for item in link2.drain() {
                    if matches!(item, Arrival::Alive | Arrival::Record(_)) {
                        recon_alive = true;
                    }
                }
                thread::sleep(Duration::from_millis(60));
            }
            assert!(recon_alive, "expected Arrival::Alive after reconnect");
            link2.close();
        } else {
            link.close();
        }

        report.insert(
            "f07_2".into(),
            json!({
                "passed": true,
                "unified_channel": format!("dviz/{robot_id}/f072/{{alive,logs,state,snapshot}}"),
                "initial_snapshot_runs": initial_seed.runs.len(),
                "live_records_received": got_records,
                "four_layer_metric_sample": live_metric,
                "history_query_matched_count": hist_match.count,
                "history_query_total_matched": hist_match.total_matched,
                "history_query_truncated": hist_match.truncated,
                "history_query_other_device_count": hist_other.count,
                "graceful_disconnect_drill_detected": graceful_disconnect_drill_detected,
                "reconnect_snapshot_runs": reconnect_snapshot_runs,
            }),
        );
    }

    if let Some(mut guard) = lease_guard {
        guard
            .as_mut()
            .maintain_lease()
            .expect("ARP lease heartbeat healthy at teardown");
        guard.release_now().expect("release ARP lease on 310B1");
    }

    // 所有断言与租约释放全部通过后，最后写入 status = "PASS"
    report.insert("status".into(), json!("PASS"));

    let report_value = Value::Object(report);
    if let Some(path) = report_path {
        fs::write(
            &path,
            serde_json::to_string_pretty(&report_value).unwrap() + "\n",
        )
        .expect("write BOARD_E2E_REPORT_PATH");
    }
    println!(
        "STUDIO_310B1_ARP_E2E_OK tasks={:?} allow_control={allow_control}",
        tasks.into_iter().collect::<Vec<_>>()
    );
}
