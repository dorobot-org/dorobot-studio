//! PC 侧的 Zenoh 订阅：连一条板端发布器，收记录、看存活、查快照。
//!
//! D-090 把旧的 TCP 行中继换成了 Zenoh pub/sub。这一层只做板 → PC 的事：
//!
//! - 订阅 `dviz/<robot>/f072/logs`，把每条 dviz `log` 信封还原成一条 dora 记录；
//! - 订阅 `dviz/<robot>/f072/alive` 的 liveliness，令牌消失才算发布者走了；
//! - 订阅 `dviz/<robot>/f072/state`，板端自己说「我结束了」时立刻知道，不用
//!   等到超过静默阈值去猜（stdin EOF 之后板端还会留着快照一段时间，光靠
//!   「没动静了」会把正常收尾说成停滞）；
//! - 连上时查一次 `dviz/<robot>/f072/snapshot`，用板端手里的摘要给界面打底。
//!
//! # 一台地址可能挂着不止一块板
//!
//! `dviz/<robot>/f072/...` 的第一段是**设备名**，同一台 PC 连同一个 endpoint
//! 时，端点上可能同时有 `tdpi`、`f071` 两台发布器在跑。若订阅写成
//! `dviz/*/f072/logs`，别台的故障会进到当前设备的界面里，"这台板没事"这句话
//! 就成了假的。因此：
//!
//! 1. 设备名要么由用户明确给出（`tdpi@192.168.1.9:7447`），要么在只有一台时
//!    自动采用并在界面上写明是哪一个；
//! 2. 有**多台**时不开流，把候选交给界面让用户选（[`Opened::Ambiguous`]）；
//! 3. 认准之后，日志、存活、状态、快照**全部**用这一个具体 key，通配只用在
//!    这一次发现上。
//!
//! # 为什么还原成「记录」而不是直接造事件
//!
//! 板端发的是 dviz 信封，里面 `data.metadata` 恰好带着 daemon 原来的
//! `dataflow_id` / `target` / `timestamp`。把它们拼回 dora 那一行的 JSON 原文，
//! 就能原样交给 [`super::run::classify`] —— 失败判定、分流行、剥控制符、截断
//! 这些规则只有一份实现。另开一条平行的解析路径迟早会和它分叉。
//!
//! # 为什么没有回写
//!
//! 这条通道只有板 → PC。PC 唯一发出的请求是查快照，它不改变板上任何状态；这个
//! 文件里没有 `put`，也没有凭据。

use super::run::{parse_snapshot, Address, SnapshotSeed};
use serde_json::{json, Value};
use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zenoh::{sample::SampleKind, Wait};

/// 板端 key 的根段，与 `zenoh_board.py` 的 `--robot`/`f072` 约定一致。
pub const APP: &str = "f072";

/// 没有明确设备名时用的名字：与板端脚本的 `--robot` 默认值一致。
pub const DEFAULT_ROBOT: &str = "tdpi";

/// 一次 `drain` 最多拿出多少条。溢出时丢最旧的：界面要的是「最近在发生什么」，
/// 不是完整历史，而完整历史在板端快照里。
const RING: usize = 512;

/// 单条 payload 上限。板端每条记录的正文已截到 2 KiB，8 MiB 只是防呆。
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;

/// 等查询回复的时间。板子不在时不要卡住「连接」这一步太久。
const QUERY_TIMEOUT: Duration = Duration::from_millis(1200);

/// 板端发来的一件事。
pub enum Arrival {
    /// 一条 dora 记录的 JSON 原文，交给 `classify`。
    Record(String),
    /// 发布者说它还在（liveliness 令牌存在）。
    Alive,
    /// 发布者的令牌消失了：它是真的走了，不是「安静的」。
    Gone,
    /// 板端主动声明的运行状态（`streaming` / `ended` / `closed`）。
    State(BoardState),
}

/// 板端在 `.../state` 上声明的一句话。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardState {
    /// `streaming` / `ended` / `closed`。
    pub state: String,
    /// 为什么结束（`upstream ended · stdin EOF` 之类）。只有 `ended` 才有。
    pub ended_by: Option<String>,
}

impl BoardState {
    /// 板端已经收工。`closed` 是同一件事的更后一步：连快照都不再提供。
    pub fn is_over(&self) -> bool {
        matches!(self.state.as_str(), "ended" | "closed")
    }

    /// 给界面看的一句话：谁结束的，写得越具体越好。
    pub fn reason(&self) -> String {
        match self.ended_by.as_deref().map(str::trim) {
            Some(by) if !by.is_empty() => by.to_string(),
            _ => "板端已结束".to_string(),
        }
    }
}

/// 打开一条链路的结果。
pub enum Opened {
    /// 设备名已确定，可以收消息了。
    Streaming(Box<Link>),
    /// 这台地址上有不止一台设备，必须由用户选一个。
    Ambiguous(Vec<String>),
    /// 连不上：原因原文，界面直接展示。
    Unreachable(String),
}

/// 按地址打开一条订阅。设备名确定之前不收任何记录。
pub fn open(address: &Address) -> Opened {
    let endpoint = format!("tcp/{}:{}", address.host, address.port);
    // `zenoh::open(Config)` 给的是 `OpenBuilder`，打开动作发生在 `.wait()`：
    // 所以 `Ok/Err` 只可能出现在 `wait()` 这一层，别写成两层。
    let session = match zenoh::open(config(&endpoint)).wait() {
        Ok(session) => session,
        Err(error) => return Opened::Unreachable(format!("连不上 {endpoint} · {error}")),
    };

    // 设备名：用户写明了就用他写的；没写明就先问一次端点上都有谁。
    let robot = match address.robot.as_deref() {
        Some(robot) => robot.to_string(),
        None => {
            let mut found = robots_on(&session);
            found.sort();
            found.dedup();
            match found.len() {
                0 => DEFAULT_ROBOT.to_string(),
                1 => found.remove(0),
                _ => {
                    let _ = session.close().wait();
                    return Opened::Ambiguous(found);
                }
            }
        }
    };

    match Link::subscribe(session, &robot) {
        Ok(link) => Opened::Streaming(Box::new(link)),
        Err(error) => Opened::Unreachable(error),
    }
}

/// 问一次端点上现在有哪些设备名。只用一次通配，之后一律具体 key。
fn robots_on(session: &zenoh::Session) -> Vec<String> {
    let mut robots = Vec::new();
    for (key, _) in query(session, &format!("dviz/*/{APP}/snapshot")) {
        if let Some(robot) = robot_of(&key) {
            robots.push(robot);
        }
    }
    robots
}

/// 发一次查询，把回复（key, 正文）收齐。
///
/// **必须真的等回复**：`get(..).callback(..).wait()` 的 `wait()` 只代表 Zenoh
/// 受理了这次查询，回包是之后才到的。用回调 + 立刻取走结果，等于在回包到达之前
/// 就把篮子拿走——重连时面板因此一片空白，而同一时刻板端明明回了一份 `ended`
/// 快照。所以这里走阻塞收：`wait()` 拿到接收端，再有界地一条条收，直到对端说
/// 完了或超时。与 `api/telemetry/receiver.rs::get_descriptor` 同一套写法。
fn query(session: &zenoh::Session, key: &str) -> Vec<(String, String)> {
    let replies = match session.get(key.to_string()).timeout(QUERY_TIMEOUT).wait() {
        // 会话已经关了：这次查询根本没发出去，也没有回复可等。
        Err(_) => return Vec::new(),
        Ok(replies) => replies,
    };
    let deadline = Instant::now() + QUERY_TIMEOUT;
    let mut found = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Ok(Some(reply)) = replies.recv_timeout(left) else {
            // 对端说完了（`None`），或者超时、或者会话关了：都到此为止。
            break;
        };
        let Ok(sample) = reply.result() else { continue };
        let bytes = sample.payload().to_bytes();
        if bytes.len() > MAX_PAYLOAD {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        found.push((sample.key_expr().as_str().to_string(), text.to_string()));
    }
    found
}

/// 一条已经确定了设备名的订阅。
pub struct Link {
    session: zenoh::Session,
    robot: String,
    /// 三个订阅者。**故意不写具体类型**：zenoh 的 handler 泛型是它自己的实现
    /// 细节，写死会在小版本之间漂移。它们只需活到 `Link` 被丢弃为止（丢弃即
    /// 退订），收到的东西已经推进下面三个队列。
    _logs: Box<dyn Any>,
    _alive: Box<dyn Any>,
    _state: Box<dyn Any>,
    /// 原样留**字节**，不在这里转文本：头/身边界由 [`record_of`] 按格式切，
    /// 二进制尾巴不该让整条消息在收的时候就丢掉。
    logs: Arc<Mutex<VecDeque<Vec<u8>>>>,
    alive: Arc<Mutex<VecDeque<SampleKind>>>,
    states: Arc<Mutex<VecDeque<BoardState>>>,
    /// 已经见过令牌，才能把「令牌消失」当回事：订阅那一刻 Zenoh 也会先回放已有
    /// 的令牌，回放里没有 Delete，不该因此判成断开。
    seen_alive: bool,
    /// 不是 `log` 信封的消息条数（例如未来加了别的类型）。
    skipped: usize,
}

impl Link {
    fn subscribe(session: zenoh::Session, robot: &str) -> Result<Self, String> {
        let router = format!("dviz/{robot}/{APP}");
        let logs: Arc<Mutex<VecDeque<Vec<u8>>>> = Arc::new(Mutex::new(VecDeque::new()));
        let alive: Arc<Mutex<VecDeque<SampleKind>>> = Arc::new(Mutex::new(VecDeque::new()));
        let states: Arc<Mutex<VecDeque<BoardState>>> = Arc::new(Mutex::new(VecDeque::new()));

        let log_sink = Arc::clone(&logs);
        let log_sub = session
            .declare_subscriber(format!("{router}/logs"))
            .callback(move |sample| {
                // 正文可能是任意字节，收的时候就别判 UTF-8：那是 `record_of` 的事，
                // 而且它只看头部。
                push(&log_sink, sample.payload().to_bytes().to_vec());
            })
            .wait()
            .map_err(|error| format!("订阅日志失败 · {error}"))?;

        let alive_sink = Arc::clone(&alive);
        let alive_sub = session
            .liveliness()
            .declare_subscriber(format!("{router}/alive"))
            .history(true)
            .callback(move |sample| push(&alive_sink, sample.kind()))
            .wait()
            .map_err(|error| format!("订阅存活令牌失败 · {error}"))?;

        let state_sink = Arc::clone(&states);
        let state_sub = session
            .declare_subscriber(format!("{router}/state"))
            .callback(move |sample| {
                let bytes = sample.payload().to_bytes();
                let Ok(text) = std::str::from_utf8(&bytes) else { return };
                if let Some(state) = parse_state(text) {
                    push(&state_sink, state);
                }
            })
            .wait()
            .map_err(|error| format!("订阅状态失败 · {error}"))?;

        Ok(Self {
            session,
            robot: robot.to_string(),
            _logs: Box::new(log_sub),
            _alive: Box::new(alive_sub),
            _state: Box::new(state_sub),
            logs,
            alive,
            states,
            seen_alive: false,
            skipped: 0,
        })
    }

    /// 这条链路认准的设备名。界面必须显示它：同一地址上有过两台时，用户得知道
    /// 现在看的是哪一台。
    pub fn robot(&self) -> &str {
        &self.robot
    }

    /// 不是 `log` 信封的消息条数。界面不必展示，测试用它。
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// 问板端要一次快照。
    ///
    /// 用**已经确定的那个具体 key**：通配只用在发现设备名那一步。所以别台的
    /// 快照不可能被当成这一台的摘要。
    pub fn snapshot(&mut self) -> Option<SnapshotSeed> {
        let key = format!("dviz/{}/{APP}/snapshot", self.robot);
        for (from, body) in query(&self.session, &key) {
            // 回复的 key 必须就是本设备的那一个。板端一直回自己的具体 key；
            // 万一有实现对通配查询回通配 key，这里也不接受。
            if from != key {
                continue;
            }
            if let Some(seed) = parse_snapshot(&body) {
                return Some(seed);
            }
        }
        None
    }

    /// 把已经到达的消息摊平。
    pub fn drain(&mut self) -> Vec<Arrival> {
        let mut out = Vec::new();
        loop {
            let next = {
                let mut guard = self.logs.lock().unwrap_or_else(|error| error.into_inner());
                guard.pop_front()
            };
            let Some(bytes) = next else { break };
            match record_of(&bytes) {
                Some(record) => out.push(Arrival::Record(record)),
                None => self.skipped += 1,
            }
        }
        loop {
            let next = {
                let mut guard = self.alive.lock().unwrap_or_else(|error| error.into_inner());
                guard.pop_front()
            };
            let Some(kind) = next else { break };
            match kind {
                SampleKind::Put => {
                    self.seen_alive = true;
                    out.push(Arrival::Alive);
                }
                SampleKind::Delete => {
                    // 没见过令牌就收到的 Delete 不算断开：那只是「本来就没有」。
                    if self.seen_alive {
                        out.push(Arrival::Gone);
                    }
                }
            }
        }
        loop {
            let next = {
                let mut guard = self.states.lock().unwrap_or_else(|error| error.into_inner());
                guard.pop_front()
            };
            let Some(state) = next else { break };
            out.push(Arrival::State(state));
        }
        out
    }

    /// 关会话。订阅者随 `Link` 一起丢弃（丢弃即退订），这里只关共享的那一份。
    ///
    /// `Session` 是克隆共享的：关掉克隆就等于关掉这条会话，所以不需要把字段
    /// 移动出去。
    pub fn close(&mut self) {
        let session = self.session.clone();
        let _ = session.close().wait();
    }
}

fn push<T>(sink: &Arc<Mutex<VecDeque<T>>>, value: T) {
    let mut guard = sink.lock().unwrap_or_else(|error| error.into_inner());
    if guard.len() >= RING {
        guard.pop_front();
    }
    guard.push_back(value);
}

fn config(endpoint: &str) -> zenoh::Config {
    let mut config = zenoh::Config::default();
    for (key, value) in [
        ("mode", r#""peer""#.to_string()),
        (
            "connect/endpoints",
            serde_json::to_string(&[endpoint]).unwrap_or_else(|_| "[]".to_string()),
        ),
        // 板端自己监听；PC 不监听，免得同一台机器上开两次就抢端口。
        ("listen/endpoints", "[]".to_string()),
        // 组播发现关掉：办公网里可能还有别人的会话，我们只连用户写的那个端点。
        ("scouting/multicast/enabled", "false".to_string()),
        ("transport/shared_memory/enabled", "false".to_string()),
        (
            "connect/timeout_ms",
            super::run::CONNECT_TIMEOUT.as_millis().to_string(),
        ),
    ] {
        let _ = config.insert_json5(key, &value);
    }
    config
}

/// `dviz/tdpi/f072/logs` → `tdpi`。
fn robot_of(key: &str) -> Option<String> {
    let mut parts = key.split('/');
    if parts.next()? != "dviz" {
        return None;
    }
    let robot = parts.next()?;
    (parts.next()? == APP && !robot.is_empty()).then(|| robot.to_string())
}

/// 解析板端 `.../state` 的一句话。认不出就当我没听见，不猜。
fn parse_state(raw: &str) -> Option<BoardState> {
    let head = raw.split('\n').next().unwrap_or(raw);
    let value: Value = serde_json::from_str(head).ok()?;
    let object = value.as_object()?;
    let state = object.get("state").and_then(Value::as_str)?.trim();
    if state.is_empty() {
        return None;
    }
    Some(BoardState {
        state: state.to_string(),
        ended_by: object
            .get("ended_by")
            .and_then(Value::as_str)
            .map(|by| by.trim().to_string())
            .filter(|by| !by.is_empty()),
    })
}

/// dviz `log` 信封 → 一条 dora 记录的 JSON 原文。
///
/// 只认 `type: "log"`。`metadata` 里缺什么就少什么：板端为空的值本来就没写进去，
/// 这里也不补——补出来的 `dataflow_id` 会让一条无主的记录看起来像某次运行。
pub fn record_of(payload: &[u8]) -> Option<String> {
    if payload.len() > MAX_PAYLOAD {
        return None;
    }
    // dviz 的信封是「JSON 头 + \n + 二进制正文」；日志消息没有正文，常常连换行
    // 都没有。先在**字节**上按第一个 `\n` 切开，只把头部转成文本——正文是任意
    // 字节，整体 `from_utf8` 会被正文里的非法序列连累，把一个完全正常的头判成
    // 垃圾。这个 `\n` 就是格式规定的头/身边界。
    let head_bytes = match payload.iter().position(|byte| *byte == b'\n') {
        Some(at) => &payload[..at],
        None => payload,
    };
    let head = std::str::from_utf8(head_bytes).ok()?;
    let value: Value = serde_json::from_str(head).ok()?;
    let object = value.as_object()?;
    if object.get("type").and_then(Value::as_str)? != "log" {
        return None;
    }
    let data = object.get("data")?.as_object()?;
    let text_of = |source: &serde_json::Map<String, Value>, key: &str| {
        source.get(key).and_then(Value::as_str).map(str::to_string)
    };
    let metadata = data.get("metadata").and_then(Value::as_object);
    let meta = |key: &str| metadata.and_then(|metadata| text_of(metadata, key));

    let mut record = serde_json::Map::new();
    let level = text_of(data, "level").unwrap_or_else(|| "INFO".to_string());
    record.insert("level".into(), level.into());
    record.insert(
        "message".into(),
        text_of(data, "message").unwrap_or_default().into(),
    );
    for (key, value) in [
        ("node_id", text_of(data, "node_id")),
        ("dataflow_id", meta("dataflow_id")),
        ("target", meta("target")),
        ("timestamp", meta("timestamp")),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            record.insert(key.to_string(), value.into());
        }
    }
    serde_json::to_string(&Value::Object(record)).ok()
}

/// 板端 `.../state` 的正文。板端脚本与这里必须同形，测试两边各写一份。
pub fn state_message(state: &str, ended_by: Option<&str>) -> String {
    let mut body = json!({ "schema": "dorobot-live-status/2", "state": state });
    if let Some(by) = ended_by.filter(|by| !by.trim().is_empty()) {
        body["ended_by"] = Value::String(by.to_string());
    }
    body.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(json: &str) -> Vec<u8> {
        json.as_bytes().to_vec()
    }

    #[test]
    fn a_log_envelope_becomes_a_dora_record() {
        let payload = envelope(
            r#"{"type":"log","timestamp":null,"data":{"level":"ERROR","message":"exited with code 1 with stderr output:","node_id":"f071_sink","metadata":{"dataflow_id":"01a23afa-d8b9-7c44-84be-5ada96f2f2f3","target":"daemon","timestamp":"2026-12-03T08:17:29.677432377Z"}}}"#,
        );
        let record = record_of(&payload).expect("a log envelope");
        let value: Value = serde_json::from_str(&record).unwrap();
        assert_eq!(value["level"], "ERROR");
        assert_eq!(value["node_id"], "f071_sink");
        assert_eq!(
            value["dataflow_id"], "01a23afa-d8b9-7c44-84be-5ada96f2f2f3",
            "metadata 里的 dataflow_id 必须提到顶层，否则整条记录无处归类"
        );
        assert_eq!(value["target"], "daemon");
        assert_eq!(value["timestamp"], "2026-12-03T08:17:29.677432377Z");
    }

    /// 拼出来的记录要能被现成的分类器当成一条**真事件**，而不是垃圾。
    #[test]
    fn the_record_is_what_the_shared_classifier_expects() {
        use super::super::run::{classify, Incoming};
        let payload = envelope(
            r#"{"type":"log","data":{"level":"ERROR","message":"exited with code 1","node_id":"f071_sink","metadata":{"dataflow_id":"f1","target":"daemon"}}}"#,
        );
        let record = record_of(&payload).expect("a log envelope");
        match classify(&record) {
            Incoming::Event(event) => {
                assert_eq!(event.dataflow_id.as_deref(), Some("f1"));
                assert_eq!(event.node_id.as_deref(), Some("f071_sink"));
                assert!(event.is_node_exit(), "daemon 的退出记录就是失败判据");
            }
            Incoming::Envelope(_) | Incoming::Junk => panic!("不该被归成信封或垃圾"),
        }
    }

    #[test]
    fn a_binary_tail_after_the_header_is_ignored() {
        let mut payload = envelope(
            r#"{"type":"log","data":{"level":"INFO","message":"hello","node_id":"n","metadata":{"dataflow_id":"f1"}}}"#,
        );
        payload.push(b'\n');
        payload.extend_from_slice(&[0x00, 0xff, 0x10]);
        let record = record_of(&payload).expect("header parses");
        assert!(record.contains("hello"));
    }

    #[test]
    fn another_type_is_not_a_record() {
        assert!(record_of(&envelope(r#"{"type":"status","data":{}}"#)).is_none());
        assert!(record_of(b"not json at all").is_none());
    }

    #[test]
    fn a_record_without_a_run_stays_without_one() {
        // 板端对没有 dataflow_id 的记录只发 notice，不发日志；若真的来了，也不能
        // 在 PC 侧凭空补一个 id。
        let payload = envelope(
            r#"{"type":"log","data":{"level":"INFO","message":"x","node_id":"n","metadata":{}}}"#,
        );
        let record = record_of(&payload).expect("still a record");
        let value: Value = serde_json::from_str(&record).unwrap();
        assert!(value.get("dataflow_id").is_none());
    }

    #[test]
    fn the_robot_comes_from_the_key() {
        assert_eq!(robot_of("dviz/tdpi/f072/logs").as_deref(), Some("tdpi"));
        assert_eq!(robot_of("dviz/tdpi/f072/alive").as_deref(), Some("tdpi"));
        assert_eq!(robot_of("dviz/tdpi/f072/snapshot").as_deref(), Some("tdpi"));
        assert_eq!(robot_of("dviz//f072/logs"), None);
        assert_eq!(robot_of("other/tdpi/f072/logs"), None);
    }

    /// 状态消息与板端同形；缺 `ended_by` 时不要编一个。
    #[test]
    fn a_state_message_is_read_verbatim() {
        let body = state_message("ended", Some("upstream ended · stdin EOF"));
        let parsed = parse_state(&body).expect("state");
        assert_eq!(parsed.state, "ended");
        assert!(parsed.is_over());
        assert_eq!(parsed.reason(), "upstream ended · stdin EOF");

        let bare = parse_state(&state_message("streaming", None)).expect("state");
        assert_eq!(bare.state, "streaming");
        assert!(!bare.is_over());
        assert_eq!(bare.reason(), "板端已结束");

        assert!(parse_state("not json").is_none());
        assert!(parse_state(r#"{"state":""}"#).is_none());
    }

    /// 板端的两种收尾都要被认成「不再实时」，而 `streaming` 不许被误认。
    #[test]
    fn only_ended_and_closed_end_the_stream() {
        for state in ["ended", "closed"] {
            assert!(parse_state(&state_message(state, None)).unwrap().is_over());
        }
        assert!(!parse_state(&state_message("streaming", None)).unwrap().is_over());
    }

    /// 两个队列的容量上限：爆量时丢最旧的，不无限长。
    #[test]
    fn the_ring_drops_the_oldest_instead_of_growing() {
        let sink: Arc<Mutex<VecDeque<u32>>> = Arc::new(Mutex::new(VecDeque::new()));
        for index in 0..(RING as u32 + 10) {
            push(&sink, index);
        }
        let guard = sink.lock().unwrap();
        assert_eq!(guard.len(), RING);
        assert_eq!(guard.front().copied(), Some(10), "最旧的十条被丢掉了");
    }
}
