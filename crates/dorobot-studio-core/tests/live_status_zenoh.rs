//! 同一个 endpoint 上挂着两台板时，PC 只收自己认准的那一台。
//!
//! 这是 D-090 里最容易被忽略、后果又最严重的一条：`dviz/<robot>/f072/...` 的第一
//! 段是设备名。若订阅写成通配，同机另一台的故障会流进这块面板，"这台板没事"
//! 就成了假的。测试用一台真实 Zenoh peer 冒充"板"（监听 + 两台设备的 key），
//! 再用真订阅去连，全程走 loopback TCP，不开组播、不复用前缀。

use dorobot_studio_core::live_status::{open_zen, Address, Arrival, ZenLink, ZenOpened};
use serde_json::{json, Value};
use std::{
    any::Any,
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
use zenoh::{qos::CongestionControl, Wait};

/// 查询与订阅都要一点时间在 peer 之间传播；测试给到 5 秒就够。
const SETTLE: Duration = Duration::from_secs(5);

const TDPI: &str = "01a23afb-18b6-7a04-ae24-c69b9440edda";
const F071: &str = "01a23afa-d8b9-7c44-84be-5ada96f2f2f3";

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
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

/// 冒充板子：监听一个端口，并在上面同时挂两台设备的三个 key。
struct Board {
    session: zenoh::Session,
    port: u16,
    /// 存活令牌与快照 queryable 的句柄。
    ///
    /// **必须留着**：Zenoh 的声明在句柄被丢弃时隐式撤销。把它们当临时值丢掉，
    /// 板子就只剩一个空的监听端口——查询回不了话，`robots_on` 什么都看不到，
    /// 于是"只有一台"的假象把三台设备的测试全带偏了。类型写 `Any` 是为了不把
    /// Zenoh 的泛型参数钉进来（它属于实现细节，小版本之间会变）。
    _handles: Vec<Box<dyn Any>>,
}

impl Board {
    fn new(robots: &[&str]) -> Self {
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
        let session = zenoh::open(config).wait().unwrap();

        let mut handles: Vec<Box<dyn Any>> = Vec::new();
        for robot in robots {
            let router = format!("dviz/{robot}/f072");
            // 存活令牌：板端发布器在跑。
            let token = session
                .liveliness()
                .declare_token(format!("{router}/alive"))
                .wait()
                .unwrap();
            handles.push(Box::new(token));
            // 快照 queryable：**只回自己的具体 key**，与 zenoh_board.py 相同。
            let key = format!("{router}/snapshot");
            let body = snapshot_for(robot).to_string();
            // 回调里要回的是「自己的那个 key」，所以另留一份：`declare_queryable`
            // 拿走一份所有权，闭包再拿走另一份，两边都不借用对方的变量。
            let reply_key = key.clone();
            let queryable = session
                .declare_queryable(key)
                .callback(move |query| {
                    let _ = query
                        .reply(reply_key.clone(), body.clone().into_bytes())
                        .wait();
                })
                .wait()
                .unwrap();
            handles.push(Box::new(queryable));
        }
        Self {
            session,
            port,
            _handles: handles,
        }
    }

    fn address(&self, robot: Option<&str>) -> Address {
        Address {
            host: "127.0.0.1".to_string(),
            port: self.port,
            robot: robot.map(str::to_string),
        }
    }

    /// 一块"板"上报一次日志，并**等订阅者出现**再发。
    ///
    /// 只用于「应该有订阅者」的那一侧：等匹配上了再 `put`，才谈得上「收得到」。
    fn log(&self, robot: &str, node: &str, flow: &str, level: &str, message: &str) {
        self.publish_log(robot, node, flow, level, message, true);
    }

    /// 一块"板"上报一次日志，但**不等**订阅者：用来发「不该有人收」的那一份。
    ///
    /// 等匹配在这里是等不到的死路——正因为没人订阅才要发。消息照样真的上了
    /// 线；面板若写成通配订阅，它就会出现在界面上。
    fn foreign_log(&self, robot: &str, node: &str, flow: &str, level: &str, message: &str) {
        self.publish_log(robot, node, flow, level, message, false);
    }

    fn publish_log(
        &self,
        robot: &str,
        node: &str,
        flow: &str,
        level: &str,
        message: &str,
        expect_match: bool,
    ) {
        let key = format!("dviz/{robot}/f072/logs");
        let publisher = self
            .session
            // 发布器拿走一份所有权；`key` 还要留给下面那句断言里的报错文案。
            .declare_publisher(key.clone())
            .congestion_control(CongestionControl::Block)
            .wait()
            .unwrap();
        let payload = json!({
            "type": "log",
            "timestamp": null,
            "data": {
                "level": level,
                "message": message,
                "node_id": node,
                "metadata": {
                    "dataflow_id": flow,
                    "target": if level == "ERROR" { "daemon" } else { "node" },
                    "timestamp": "2026-12-03T08:17:29.677432377Z",
                    "stream": if level == "ERROR" { "stderr" } else { "stdout" },
                },
            },
        })
        .to_string();
        if expect_match {
            // 订阅是后声明的：等它匹配上再发，免得 put 打在空气里。
            assert!(
                wait_until(SETTLE, || publisher
                    .matching_status()
                    .wait()
                    .is_ok_and(|status| status.matching())),
                "订阅者没有出现：{key}"
            );
        }
        publisher.put(payload.into_bytes()).wait().unwrap();
    }
}

/// 只取记录：liveliness 的「还在」也会出现在同一个队列里，那不是数据。
fn records(link: &mut ZenLink) -> Vec<String> {
    link.drain()
        .into_iter()
        .filter_map(|arrival| match arrival {
            Arrival::Record(record) => Some(record),
            _ => None,
        })
        .collect()
}

/// 两块板各自的快照。条数与失败都不同，混淆时一眼能看出来。
fn snapshot_for(robot: &str) -> Value {
    match robot {
        "tdpi" => json!({
            "schema": "dorobot-live-status/2",
            "host": "tdpi",
            "state": "streaming",
            "notices": [],
            "runs": [{
                "dataflow_id": TDPI,
                "events": 50,
                "nodes": [{ "node_id": "f071_echo", "events": 50 }]
            }]
        }),
        _ => json!({
            "schema": "dorobot-live-status/2",
            "host": robot,
            "state": "ended",
            "notices": ["upstream ended · stdin EOF"],
            "runs": [{
                "dataflow_id": F071,
                "events": 58,
                "nodes": [{
                    "node_id": "f071_sink",
                    "events": 30,
                    "exit_code": 1,
                    "message": "exited with code 1 with stderr output:\n mismatch on ['correlation_id']"
                }]
            }]
        }),
    }
}

/// 认准 `tdpi` 之后，别台（`f071`）的日志与快照都进不来。
#[test]
fn one_endpoint_two_boards_only_the_named_one_is_read() {
    let board = Board::new(&["tdpi", "f071"]);
    let mut link = match open_zen(&board.address(Some("tdpi"))) {
        ZenOpened::Streaming(link) => link,
        ZenOpened::Ambiguous(sources) => panic!("名字已经给定了，不该再问：{sources:?}"),
        ZenOpened::Unreachable(error) => panic!("连不上测试 peer：{error}"),
    };

    // 快照必须是 tdpi 自己的那一份。
    let mut snapshot = None;
    for _ in 0..40 {
        if let Some(found) = link.snapshot() {
            snapshot = Some(found);
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let snapshot = snapshot.expect("tdpi 的快照应当查得到");
    assert_eq!(
        snapshot.runs.len(),
        1,
        "别台的运行不该出现在这台板的快照里"
    );
    assert_eq!(snapshot.runs[0].dataflow_id, TDPI);
    assert_eq!(snapshot.runs[0].events, 50);
    assert_eq!(snapshot.host.as_deref(), Some("tdpi"));

    // 别台发故障：一条都不许进来。
    board.foreign_log(
        "f071",
        "f071_sink",
        F071,
        "ERROR",
        "exited with code 1 with stderr output:\n mismatch on ['correlation_id']",
    );
    thread::sleep(Duration::from_millis(600));
    let foreign = records(&mut link);
    assert!(
        foreign.is_empty(),
        "别台的记录不得进来：{foreign:?}"
    );

    // 本台发一条：必须收得到，且归属正确。
    board.log("tdpi", "f071_echo", TDPI, "INFO", "[echo] run_id=x inject_mismatch=False");
    let mut got = Vec::new();
    for _ in 0..40 {
        got.extend(records(&mut link));
        if !got.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(got.len(), 1, "本台的记录要收得到：{got:?}");
    let value: Value = serde_json::from_str(&got[0]).unwrap();
    assert_eq!(value["dataflow_id"], TDPI);
    assert_eq!(value["node_id"], "f071_echo");
    assert_eq!(value["level"], "INFO");

    // 再等一会儿，确认别台没有渗进来。
    thread::sleep(Duration::from_millis(400));
    assert!(records(&mut link).is_empty(), "别台的记录持续不得进来");
}

/// 没写设备名又有多台：返回候选，不猜、不连。
#[test]
fn an_endpoint_with_two_boards_returns_the_choices_instead_of_picking() {
    let board = Board::new(&["tdpi", "f071"]);
    match open_zen(&board.address(None)) {
        ZenOpened::Ambiguous(mut sources) => {
            sources.sort();
            assert_eq!(sources, vec!["f071".to_string(), "tdpi".to_string()]);
        }
        ZenOpened::Streaming(_) => panic!("两台板时不许自己挑一台"),
        ZenOpened::Unreachable(error) => panic!("连不上测试 peer：{error}"),
    }
}

/// 只有一台时自动采用，并且能说出是哪一台——用户不必写设备名，但界面得写明。
#[test]
fn a_single_board_is_adopted_and_named() {
    let board = Board::new(&["tdpi"]);
    let mut link = match open_zen(&board.address(None)) {
        ZenOpened::Streaming(link) => link,
        ZenOpened::Ambiguous(sources) => panic!("只有一台，不该问：{sources:?}"),
        ZenOpened::Unreachable(error) => panic!("连不上测试 peer：{error}"),
    };
    assert_eq!(link.robot(), "tdpi", "自动采用也要说得出是哪一台");
    let mut got = false;
    for _ in 0..40 {
        if link.snapshot().is_some() {
            got = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(got, "单台时快照也要查得到");
}
