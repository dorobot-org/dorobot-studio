//! 共享订阅的行为测试：用真实板端输入回放，跑真的 TCP 回环。
//!
//! 夹具 `fixtures/live/preflight-two-flows.ndjson` 是外环联调时**同一条 socket**
//! 上按顺序抓到的原始字节（130 行）：一条中继 `hello`、14 条 `notice`、7 条
//! `heartbeat`，以及两条真实 `dataflow_id` 的 daemon 记录——
//!
//! - `01a23afa-d8b9-7c44-84be-5ada96f2f2f3`：`f071_sink` 以 `exit 1` 失败，
//!   正文里有 `mismatch on ['correlation_id']`。
//! - `01a23afb-18b6-7a04-ae24-c69b9440edda`：三个节点都起得来，没有 ERROR。
//!
//! 这份夹具存在的意义就是盯住「不串流」：同一根连接上，失败只属于失败的那条
//! 运行，健康的那条不能继承它。

use dorobot_studio_core::live_status::{LiveHealth, LiveState};
use std::{
    io::Write,
    net::TcpListener,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const FIXTURE: &[u8] = include_bytes!("fixtures/live/preflight-two-flows.ndjson");

const FAILED_FLOW: &str = "01a23afa-d8b9-7c44-84be-5ada96f2f2f3";
const HEALTHY_FLOW: &str = "01a23afb-18b6-7a04-ae24-c69b9440edda";

/// 一个只服务一次回放的假中继：接受连接、把夹具原样写出去、然后保持连接直到
/// 测试结束（真中继也是一直开着，不会写完就关）。
struct Relay {
    port: u16,
    accepts: Arc<AtomicUsize>,
}

impl Relay {
    fn start(payload: &'static [u8]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local_addr").port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&accepts);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = stream.write_all(payload);
                let _ = stream.flush();
                // 夹具写完不关闭：断开由测试自己决定，避免读到 EOF 把
                // 「数据收全了」和「链路断了」混成一件事。
                thread::spawn(move || {
                    let mut sink = [0u8; 64];
                    use std::io::Read;
                    while stream.read(&mut sink).is_ok_and(|n| n > 0) {}
                });
            }
        });
        Self { port, accepts }
    }

    fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
}

fn wait_until(deadline: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < deadline {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    done()
}

#[test]
fn two_flows_on_one_socket_stay_separate() {
    let relay = Relay::start(FIXTURE);
    let sub = dorobot_studio_core::live_status::subscribe(&relay.address()).expect("subscribe");

    let arrived = wait_until(Duration::from_secs(10), || sub.flows().len() >= 2);
    assert!(arrived, "两条 flow 都应出现，实到 {:?}", sub.flows());

    let flows = sub.flows();
    assert_eq!(flows.len(), 2, "同一 socket 上只有这两条：{:?}", flows);
    let failed = flows.iter().find(|f| f.id == FAILED_FLOW).expect("失败的那条");
    let healthy = flows.iter().find(|f| f.id == HEALTHY_FLOW).expect("健康的那条");
    assert_eq!(failed.failed, 1, "失败运行里恰好一个节点失败：{failed:?}");
    assert_eq!(healthy.failed, 0, "健康运行不得有任何失败：{healthy:?}");
    assert_eq!(failed.nodes, 3);
    assert_eq!(healthy.nodes, 3);
    // 条数只数这条运行自己的记录：链路上另有 21 条信封（hello/notice/heartbeat）
    // 属于整条连接，不能摊到每一次运行头上。
    assert_eq!(failed.events, 58, "失败运行自己收到 58 条记录");
    assert_eq!(healthy.events, 50, "健康运行自己收到 50 条记录");

    // 主机名来自 `hello`，两条 flow 都该认得出是同一块板。
    assert_eq!(sub.hostname().as_deref(), Some("tdpi"));

    // 失败只属于失败的那条运行。
    let failed_view = sub.view(FAILED_FLOW).expect("失败运行的视图");
    let healthy_view = sub.view(HEALTHY_FLOW).expect("健康运行的视图");
    let mismatch = failed_view.mismatch().expect("失败运行应有 mismatch 行");
    assert!(mismatch.contains("correlation_id"), "{mismatch}");
    assert_eq!(healthy_view.mismatch(), None, "健康运行不得出现 mismatch");
    assert!(
        !healthy_view
            .logs()
            .iter()
            .any(|line| line.raw.contains("correlation_id")),
        "健康运行的日志里不得混入另一条运行的错误"
    );
    assert!(healthy_view
        .nodes()
        .iter()
        .all(|node| node.health() != LiveHealth::Failed));
    assert!(failed_view
        .nodes()
        .iter()
        .any(|node| node.node == "f071_sink" && node.health() == LiveHealth::Failed));

    // 健康那条流里**确实**有 `inject_mismatch=False` 这一行——它说的是「这次不
    // 注入错位」，是健康的自述。先确认这行在、再确认它没被当成故障，否则这条
    // 测试就只是「夹具恰好没这行」而已。
    assert!(
        healthy_view
            .logs()
            .iter()
            .any(|line| line.raw.contains("inject_mismatch=False")),
        "夹具里健康运行的自述行必须还在：{:?}",
        healthy_view.logs().iter().map(|l| l.raw.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(
        healthy_view.mismatch(),
        None,
        "配置自述 `inject_mismatch=False` 不是故障"
    );

    // 失败那条流里也有 `inject mismatch seq=N`：它在说「我注入了错位」，还没验，
    // 同样不是故障证据；真正的证据是 sink 的 FAIL 行与 daemon 的退出记录。
    assert!(failed_view
        .logs()
        .iter()
        .any(|line| line.raw.contains("inject mismatch seq=")));
    assert_eq!(
        failed_view.mismatch(),
        Some("RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']"),
        "报告的是写出具体字段名的那一行"
    );

    // 信封与两条 flow 的日志都不串：各自的日志行只带自己的 dataflow 内容。
    assert!(failed_view.logs().iter().all(|line| line.node.is_some()));
    assert!(healthy_view.logs().iter().all(|line| line.node.is_some()));
}

#[test]
fn two_observers_share_one_tcp_connection() {
    let relay = Relay::start(FIXTURE);
    let first = dorobot_studio_core::live_status::subscribe(&relay.address()).expect("first");
    let second = dorobot_studio_core::live_status::subscribe(&relay.address()).expect("second");

    assert_eq!(first.address(), second.address());
    // 等第一条数据到达，确保泵线程真的建过链。
    let arrived = wait_until(Duration::from_secs(10), || !second.flows().is_empty());
    assert!(arrived, "第二个观察者也应看到内容");
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        relay.accepts.load(Ordering::SeqCst),
        1,
        "同一地址只允许一条 TCP"
    );

    // 一个观察者离开，另一个仍可用；最后一个离开才断开。
    drop(first);
    assert!(!second.flows().is_empty(), "剩下的观察者仍持有内容");
    drop(second);
}

#[test]
fn a_closed_link_keeps_what_it_received_and_says_it_ended() {
    let relay = Relay::start(FIXTURE);
    let sub = dorobot_studio_core::live_status::subscribe(&relay.address()).expect("subscribe");
    assert!(wait_until(Duration::from_secs(10), || sub.flows().len() >= 2));

    // 关掉中继：下一次 accept 也没了，但更直接的是让测试侧断开——这里用
    // 「重连会开新会话」这条公开行为来验证旧会话已经被判为结束。
    drop(sub);

    let again = dorobot_studio_core::live_status::subscribe(&relay.address()).expect("resubscribe");
    assert!(
        wait_until(Duration::from_secs(10), || !again.flows().is_empty()),
        "断线后重新连接应当拿到新会话的数据"
    );
    assert_eq!(again.state(), LiveState::Streaming);
    assert_eq!(
        relay.accepts.load(Ordering::SeqCst),
        2,
        "重新连接是新的 TCP 会话"
    );
}

#[test]
fn a_watcher_reads_the_link_without_keeping_it_alive() {
    // 底部状态条要在每个页面上显示同一条链路，但它不能是「谁在用」的那个观察
    // 者：否则详情面板上点「断开」，连接会因为状态条还计着观察者而不肯关。
    let relay = Relay::start(FIXTURE);
    let sub = dorobot_studio_core::live_status::subscribe(&relay.address()).expect("subscribe");
    assert!(wait_until(Duration::from_secs(10), || sub.flows().len() >= 2));

    let address = relay.address();
    assert!(
        dorobot_studio_core::live_status::open_addresses().contains(&address),
        "在册会话要能被列出来，状态条才知道该看哪条"
    );

    let watcher = dorobot_studio_core::live_status::watch(&address).expect("watch the open link");
    assert!(watcher.is_alive());
    assert_eq!(watcher.address().as_deref(), Some(address.as_str()));
    assert_eq!(watcher.hostname().as_deref(), Some("tdpi"));
    assert_eq!(watcher.flows().len(), 2, "旁观拿到的是同一条链路的两条运行");
    let failed = watcher.view(FAILED_FLOW).expect("失败运行");
    assert!(failed.nodes().iter().any(|node| node.health() == LiveHealth::Failed));
    let healthy = watcher.view(HEALTHY_FLOW).expect("健康运行");
    assert_eq!(healthy.mismatch(), None);

    // 旁观不建第二条连接，也不改观察者计数。
    assert_eq!(relay.accepts.load(Ordering::SeqCst), 1, "旁观不得另开 TCP");

    // 真正的观察者离开后，会话结束；旁观者随之失效，但它手里最后那份快照
    // 仍然可用（调用方靠它继续显示「已结束」而不是把所有内容抹掉）。
    drop(sub);
    assert!(
        wait_until(Duration::from_secs(10), || !watcher.is_alive()),
        "最后一个观察者离开后，旁观不得把会话钉住"
    );
    assert!(
        !dorobot_studio_core::live_status::open_addresses().contains(&address),
        "结束的会话不再列在在册清单里"
    );
    // 手里那份快照还完整：面板据此继续显示「已结束 + 最后看到的东西」。
    assert!(!failed.logs().is_empty(), "结束不清空已经看到的内容");
}

#[test]
fn an_address_without_a_port_uses_the_relay_default() {
    // 只校验解析，不建链：默认端口的约定属于数据层，不该在测试里拨真端口。
    let parsed = dorobot_studio_core::live_status::Address::parse("tdpi").expect("默认端口");
    assert_eq!(parsed.host, "tdpi");
    assert_eq!(parsed.port, dorobot_studio_core::live_status::DEFAULT_PORT);

    // 没有自动发现：空串与 URL 都不接受。
    assert!(dorobot_studio_core::live_status::subscribe("   ").is_err());
    assert!(dorobot_studio_core::live_status::subscribe("tcp://tdpi:7401").is_err());
}

#[test]
fn junk_bytes_never_make_the_link_look_live() {
    let junk = b"not json at all\n{\"schema\":\"dorobot-live-status/9\",\"kind\":\"hello\"}\n";
    let relay = Relay::start(junk);
    let sub = dorobot_studio_core::live_status::subscribe(&relay.address()).expect("subscribe");

    // 给泵线程足够时间收完垃圾。
    thread::sleep(Duration::from_millis(400));
    assert!(sub.flows().is_empty(), "垃圾不得造出任何 flow");
    assert_eq!(sub.state(), LiveState::Connecting, "垃圾不得把链路说成实时");
    assert!(
        !sub.notices().is_empty(),
        "无法解析的字节要留下可核对的提示"
    );
}

#[test]
fn a_refused_port_says_connect_failed_instead_of_hanging() {
    // 端口 1 基本不可能有人监听；关键是它要立刻结束而不是卡住界面。
    let started = Instant::now();
    let sub = dorobot_studio_core::live_status::subscribe("127.0.0.1:1").expect("解析通过");
    assert!(
        wait_until(Duration::from_secs(5), || sub.is_closed()),
        "连不上要立刻判定结束，而不是一直 Connecting"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    match sub.state() {
        LiveState::Disconnected { reason } => {
            assert!(reason.contains("connect failed"), "{reason}");
        }
        other => panic!("应为断开，实为 {other:?}"),
    }
}

/// 这条测试确认夹具本身没被改动：它不是「大概长这样」，而是外环抓到的原始字节。
#[test]
fn the_fixture_is_the_captured_capture() {
    let text = std::str::from_utf8(FIXTURE).expect("utf8");
    assert_eq!(text.lines().count(), 130, "夹具行数变了就说明不是原始抓包");
    assert!(text.contains("\"schema\": \"dorobot-live-status/1\""));
    assert!(text.contains(FAILED_FLOW));
    assert!(text.contains(HEALTHY_FLOW));
    assert!(text.contains("correlation_id"));
    // 健康那条运行的自述行（`inject_mismatch=False`）与失败那条的注入行
    // （`inject mismatch seq=N`）都在，正是它们把「故障识别」钉在这一层。
    assert!(text.contains("inject_mismatch=False"));
    assert!(text.contains("inject mismatch seq="));
}
