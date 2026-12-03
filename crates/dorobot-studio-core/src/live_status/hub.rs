//! 进程级的共享订阅注册表：同一 `host:port` 一条 TCP，多个观察者共用。
//!
//! 一个 [`Feed`] 拥有那条连接和它的泵线程，每个界面拿一个 [`Subscription`]。
//! 用户在一次会话里切十次页面，板端也只看到一条连接，故障现场不会因为切页而
//! 重连、重放或丢掉。观察者计数是显式的：最后一个观察者离开才停泵、才关连接。
//!
//! 每条 flow 一个 [`LiveRun`]。中继是**广播**：一条连接上会同时出现多条
//! `dataflow_id`（板上实测样本 `preflight/pc.ndjson` 里就有两条，一条 `f071_sink`
//! 失败、一条健康）。按 flow 分桶之后，界面选谁就只看谁，选中的 flow 消失时是
//! 「未关联」，绝不改拿另一条的数据顶上。
//!
//! 没有自动发现：地址只能来自用户输入，这里不扫描网段、不探测端口。也没有回写
//! 入口，协议本身只有板 → PC 一个方向。

use super::run::{classify, Address, Incoming, LiveHealth, LiveLink, LiveRun, LiveState};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, Weak,
    },
    thread,
    time::{Duration, Instant},
};

/// 泵线程的轮询间隔。与面板的读取节奏同量级：故障现场在半秒内出现，又不会把
/// 每个连接变成忙循环。
const PUMP_EVERY: Duration = Duration::from_millis(100);

/// 一条 flow 的摘要，用来让用户在界面上**明确选择**看哪条运行。
///
/// 每个数字都来自链路上真实收到的记录：没收到任何该 flow 的事件，就不会有这条
/// 摘要。这里不推测、不补零。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowSummary {
    /// `dataflow_id` 原文。
    pub id: String,
    pub nodes: usize,
    pub failed: usize,
    pub first_at: Option<String>,
    pub last_at: Option<String>,
    /// 收到的有效记录条数，用来区分「刚出现」与「一直在跑」。
    pub events: u64,
}

impl FlowSummary {
    /// 界面上指代这条运行的短标签：末 8 个字符足够在同一块板上区分，又不至于让
    /// 底部一行被整串 UUID 占满。
    ///
    /// 按**字符**截断而不是字节：`dataflow_id` 目前都是 ASCII，但字符串一旦来自
    /// 外部输入，按字节切就可能切在 UTF-8 中间而 panic。
    pub fn short_id(&self) -> String {
        let total = self.id.chars().count();
        if total <= 8 {
            return self.id.clone();
        }
        self.id.chars().skip(total - 8).collect()
    }
}

struct Inner {
    /// 连接层自己的记录：`hello` 的主机名、链路状态，以及不属于任何 flow 的
    /// daemon 全局行都留在这里。
    link: LiveRun,
    /// 按 flow 分桶，保持首次出现的顺序（用户看到的列表顺序就是它们出现的顺序）。
    flows: Vec<(String, LiveRun)>,
    /// 断开原因；`None` 表示仍在读。
    closed: Option<String>,
}

impl Inner {
    fn new() -> Self {
        Self {
            link: LiveRun::new(),
            flows: Vec::new(),
            closed: None,
        }
    }

    fn flow_mut(&mut self, id: &str) -> Option<&mut LiveRun> {
        self.flows
            .iter_mut()
            .find(|(key, _)| key == id)
            .map(|(_, run)| run)
    }
}

/// 一条地址上的共享订阅。
pub struct Feed {
    /// 规范化后的 `host:port`，也是注册表的键。
    address: String,
    inner: Mutex<Inner>,
    /// 在册观察者数量。显式计数：不靠 `Arc::strong_count` 去猜「还有没有人要」，
    /// 那种判断会和泵线程手里那份引用互相干扰。
    observers: AtomicUsize,
    stop: AtomicBool,
}

impl Feed {
    pub fn address(&self) -> &str {
        &self.address
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // 泵线程里任何一处 panic 都不该让界面永久卡死：中毒的锁照样读。
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// 中继 `hello` 里声明的板端主机名。
    pub fn hostname(&self) -> Option<String> {
        let inner = self.lock();
        inner
            .link
            .hostname()
            .map(str::to_string)
            .or_else(|| inner.flows.iter().find_map(|(_, run)| run.hostname().map(str::to_string)))
    }

    /// 链路状态。断开后是 [`LiveState::Disconnected`]；内容仍在快照里。
    pub fn state(&self) -> LiveState {
        let inner = self.lock();
        match &inner.closed {
            Some(reason) => LiveState::Disconnected {
                reason: reason.clone(),
            },
            None => inner.link.state().clone(),
        }
    }

    /// 链路级告警（读错误、无法解析的字节、缓冲溢出）。
    pub fn notices(&self) -> Vec<String> {
        let inner = self.lock();
        let mut notices = inner.link.notices().to_vec();
        if let Some(reason) = &inner.closed {
            notices.push(format!("link closed · {reason}"));
        }
        notices
    }

    /// 这条会话是否已经结束（连不上或对端关闭）。结束的会话不再分发数据；
    /// 用户要重新连接时由 [`subscribe`] 开一个**新**会话，而不是复活这一条。
    pub fn is_closed(&self) -> bool {
        self.lock().closed.is_some()
    }

    /// 目前在链路上看到的运行，按首次出现顺序。
    pub fn flows(&self) -> Vec<FlowSummary> {
        let inner = self.lock();
        inner
            .flows
            .iter()
            .map(|(id, run)| FlowSummary {
                id: id.clone(),
                nodes: run.nodes().len(),
                failed: run
                    .nodes()
                    .iter()
                    .filter(|node| node.health() == LiveHealth::Failed)
                    .count(),
                first_at: run.first_event_at().map(str::to_string),
                last_at: run.last_event_at().map(str::to_string),
                events: run.valid_lines(),
            })
            .collect()
    }

    /// 内容版本号：所有 flow 与连接事实之和。观察者据此决定要不要重算文字。
    pub fn generation(&self) -> u64 {
        let inner = self.lock();
        let flows: u64 = inner.flows.iter().map(|(_, run)| run.generation()).sum();
        flows + inner.link.generation()
    }

    /// 取某条 flow 的一份副本。`None` 表示这条 flow 不在本链路上——界面必须
    /// 显示「未关联」，不能拿别的 flow 顶上。
    pub fn view(&self, flow: &str) -> Option<LiveRun> {
        let inner = self.lock();
        inner
            .flows
            .iter()
            .find(|(key, _)| key == flow)
            .map(|(_, run)| run.clone())
    }

    /// 第一条 flow 的 id（用户还没选时给一个明确的默认）。
    pub fn first_flow(&self) -> Option<String> {
        self.lock().flows.first().map(|(id, _)| id.clone())
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// 把一行分派到对应的桶。返回这一行是否算有效输入。
    fn route(&self, raw: &str) {
        let now = Instant::now();
        let mut inner = self.lock();
        match classify(raw) {
            Incoming::Envelope(envelope) => {
                // 信封没有 flow 字段，属于整条连接：链路自己完整处理（计数、告警、
                // 主机名），每条已知 flow 只同步「这条连接还活着」与主机名。
                //
                // 不能整份扇进每个 flow：心跳会让每一次运行都显得「刚收到数据」，
                // 用户看到的记录条数也会凭空变多。每次运行动没动，只由它自己的
                // 记录说话。
                inner.link.feed_envelope(&envelope, now);
                for (_, run) in inner.flows.iter_mut() {
                    run.observe_envelope(&envelope, now);
                }
            }
            Incoming::Event(event) => {
                match event.dataflow_id.clone() {
                    Some(id) => {
                        if inner.flow_mut(&id).is_none() {
                            // 第一次见到这条 flow：它的视图从此刻开始，不继承任何
                            // 别人的事实，也不重放之前的行。
                            let host = inner.link.hostname().map(str::to_string);
                            let address = self.address.clone();
                            let mut run = LiveRun::new();
                            run.begin(&address, now);
                            if let Some(host) = host.as_deref() {
                                run.set_hostname(host);
                            }
                            inner.flows.push((id.clone(), run));
                        }
                        if let Some(run) = inner.flow_mut(&id) {
                            run.feed_event(*event, now);
                        }
                    }
                    // daemon 的全局行（没有 flow 字段）：留在连接层，不硬塞进某次运行。
                    None => {
                        inner.link.feed_event(*event, now);
                    }
                }
            }
            Incoming::Junk => {
                // junk 不是任何 flow 的事实，也不保活：只记在连接层。
                inner.link.penalise_junk(raw);
            }
        }
    }

    /// 读缓冲溢出：字节在**解析之前**就丢了，无法判断丢的是哪一条运行的记录。
    ///
    /// 因此只在连接层记一次，不给每条 flow 都盖一个「你的数据可能不全」的戳：
    /// 那会把一次丢包说成每一条运行各自出过问题。用户看到的是链路上的一条告警。
    fn note_overflow(&self) {
        self.lock().link.note_overflow();
    }

    /// 每轮泵之后推进一次时间：静默降级要能被看见。
    fn tick(&self) {
        let now = Instant::now();
        let mut inner = self.lock();
        inner.link.tick(now);
        for (_, run) in inner.flows.iter_mut() {
            run.tick(now);
        }
    }

    fn mark_closed(&self, reason: String) {
        let mut inner = self.lock();
        if inner.closed.is_none() {
            inner.closed = Some(reason.clone());
        }
        inner.link.disconnect(reason.clone());
        for (_, run) in inner.flows.iter_mut() {
            run.disconnect(reason.clone());
        }
    }
}

/// 一个观察者的句柄。析构即退订；最后一个观察者离开时停泵并关连接。
pub struct Subscription {
    feed: Arc<Feed>,
}

impl Subscription {
    pub fn address(&self) -> &str {
        self.feed.address()
    }
    /// 底层会话。同一地址的多个观察者拿到的是同一个 `Arc`。
    pub fn feed(&self) -> &Arc<Feed> {
        &self.feed
    }
}

impl std::ops::Deref for Subscription {
    type Target = Feed;
    fn deref(&self) -> &Self::Target {
        &self.feed
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if self.feed.observers.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.feed.stop();
            let mut registry = registry_lock();
            // 只摘掉**这一条**会话：同一地址可能已经开了更新的会话，那一条不能
            // 被旧的析构顺手删掉。
            let same = registry
                .get(&self.feed.address)
                .is_some_and(|weak| std::ptr::eq(weak.as_ptr(), Arc::as_ptr(&self.feed)));
            if same {
                registry.remove(&self.feed.address);
            }
        }
    }
}

/// 一个**不持有**会话的旁观句柄。
///
/// 底部状态条要在每个页面上都显示同一条链路，但它不该是「谁在用」的那个
/// 观察者：如果它也计一份观察者，用户在详情面板点「断开」后连接会因为这个
/// 旁观者仍被计着而不肯关，屏幕上就会出现「点了断开却还在收数据」。
///
/// 所以这里只拿 [`Weak`]：它读得到当前事实，却不能让会话活着。会话真正结束
/// （最后一个观察者离开）时它自然失效，调用方据此改说「已结束」并保留手里
/// 最后那份快照。
pub struct Watcher {
    feed: Weak<Feed>,
}

impl Watcher {
    /// 会话是否还活着（还有观察者，且没有被关掉）。
    pub fn is_alive(&self) -> bool {
        self.feed
            .upgrade()
            .is_some_and(|feed| !feed.is_closed() && !feed.is_stopped())
    }

    /// 规范化后的 `host:port`。会话已释放时返回 `None`。
    pub fn address(&self) -> Option<String> {
        self.feed.upgrade().map(|feed| feed.address.clone())
    }

    pub fn hostname(&self) -> Option<String> {
        self.feed.upgrade().and_then(|feed| feed.hostname())
    }

    pub fn state(&self) -> Option<LiveState> {
        self.feed.upgrade().map(|feed| feed.state())
    }

    pub fn flows(&self) -> Vec<FlowSummary> {
        self.feed
            .upgrade()
            .map(|feed| feed.flows())
            .unwrap_or_default()
    }

    pub fn view(&self, flow: &str) -> Option<LiveRun> {
        self.feed.upgrade().and_then(|feed| feed.view(flow))
    }

    /// 链路级告警（读错误、无法解析的字节、缓冲溢出）。
    pub fn notices(&self) -> Vec<String> {
        self.feed
            .upgrade()
            .map(|feed| feed.notices())
            .unwrap_or_default()
    }
}

/// 旁观一条已存在的会话；没有在册会话时返回 `None`。
///
/// 这与 [`subscribe`] 的区别只在所有权：`subscribe` 会**建立**连接并让它活着，
/// 这里只读已经有人建好的那条。地址由 [`open_addresses`] 列出的规范键给出。
pub fn watch(address: &str) -> Option<Watcher> {
    let key = match Address::parse(address) {
        Some(parsed) => format!("{}:{}", parsed.host, parsed.port),
        None => address.trim().to_string(),
    };
    let registry = registry_lock();
    registry
        .get(&key)
        .and_then(Weak::upgrade)
        .map(|feed| Watcher {
            feed: Arc::downgrade(&feed),
        })
}

/// 当前在册且仍活着的会话地址，按 `host:port` 排序（注册表本身就是有序的）。
///
/// 只列真正有人订阅的会话：面板不会因此凭空多出一条连接，也不做发现。
pub fn open_addresses() -> Vec<String> {
    let registry = registry_lock();
    registry
        .iter()
        .filter_map(|(key, weak)| {
            let feed = weak.upgrade()?;
            (!feed.is_closed() && !feed.is_stopped()).then(|| key.clone())
        })
        .collect()
}

static REGISTRY: OnceLock<Mutex<BTreeMap<String, Weak<Feed>>>> = OnceLock::new();

fn registry_lock() -> MutexGuard<'static, BTreeMap<String, Weak<Feed>>> {
    REGISTRY
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// 订阅一个板端地址。同一地址重复调用返回同一条连接的另一个观察者。
///
/// 地址语法由 [`Address`] 校验：`host:port`、`host`（默认端口）、`[v6]:port`。
/// 没有凭据，也没有 URL scheme。
///
/// 已经断开的会话不会被复活：那会把旧故障和新的连线混成一次「运行」。这里会开
/// 一条新会话，旧会话的观察者（还有人在看的旧快照）继续持有它，直到他们离开。
pub fn subscribe(address: &str) -> Result<Subscription, String> {
    let parsed = Address::parse(address)
        .ok_or_else(|| format!("地址需写成 host:port（IPv6 用 [addr]:port）· {}", address.trim()))?;
    let key = format!("{}:{}", parsed.host, parsed.port);

    let mut registry = registry_lock();
    if let Some(existing) = registry.get(&key).and_then(Weak::upgrade) {
        if !existing.is_closed() && !existing.is_stopped() {
            existing.observers.fetch_add(1, Ordering::SeqCst);
            return Ok(Subscription { feed: existing });
        }
    }

    let feed = Arc::new(Feed {
        address: key.clone(),
        inner: Mutex::new(Inner::new()),
        observers: AtomicUsize::new(1),
        stop: AtomicBool::new(false),
    });
    registry.insert(key, Arc::downgrade(&feed));
    drop(registry);

    spawn_pump(Arc::downgrade(&feed));
    Ok(Subscription { feed })
}

/// 泵线程：建链、读行、分发、推进时间，直到没人要或对端关闭。
///
/// 线程只持 `Weak`：观察者全部离开后 `Arc` 归零，升级失败线程自然退出，不需要
/// 谁去 join，也不会因为线程手里那份引用而让连接迟迟不关。
fn spawn_pump(weak: Weak<Feed>) {
    let name = weak
        .upgrade()
        .map(|feed| format!("live-status {}", feed.address))
        .unwrap_or_else(|| "live-status".to_string());
    let _ = thread::Builder::new().name(name).spawn(move || {
        let Some(feed) = weak.upgrade() else { return };
        let mut link = match LiveLink::connect(&feed.address) {
            Ok(link) => link,
            Err(error) => {
                feed.mark_closed(format!("connect failed · {error}"));
                return;
            }
        };
        // 建链成功之后才让连接层进入 `Connecting`：`begin` 会清空这一层的事实，
        // 放在前面就会把「连不上」的原因一起抹掉。此刻还没有任何行被分发，所以
        // 这里不会丢掉历史。
        feed.lock().link.begin(&feed.address, Instant::now());
        loop {
            if feed.is_stopped() {
                break;
            }
            match link.read_lines(|line| feed.route(line)) {
                Ok(_) => {}
                Err(error) => {
                    feed.mark_closed(error.to_string());
                    break;
                }
            }
            if link.take_overflow() {
                feed.note_overflow();
            }
            feed.tick();
            thread::sleep(PUMP_EVERY);
        }
    });
}
