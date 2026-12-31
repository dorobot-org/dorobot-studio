//! 进程级的共享订阅注册表：同一地址一条 Zenoh 会话，多个观察者共用。
//!
//! 一个 [`Feed`] 拥有那次会话和它的泵线程，每个界面拿一个 [`Subscription`]。
//! 用户在一次会话里切十次页面，板端也只看到一条连接，故障现场不会因为切页而
//! 重连、重放或丢掉。观察者计数是显式的：最后一个观察者离开才停泵、才会话。
//!
//! 每条 flow 一个 [`LiveRun`]。板端发布的是**广播**：同一批消息里会同时出现多条
//! `dataflow_id`（板上实测样本 `preflight/pc.ndjson` 里就有两条，一条 `f071_sink`
//! 失败、一条健康）。按 flow 分桶之后，界面选谁就只看谁，选中的 flow 消失时是
//! 「未关联」，绝不改拿另一条的数据顶上。
//!
//! 注册表的键是 [`Address::canonical`]：写了设备名就是 `robot@host:port`，没写就是
//! `host:port`。因此「同一 endpoint 换个设备名」天然是两条互不干扰的会话，而
//! 「没写设备名却不止一台」不会被硬猜成某一台——见 [`LiveState::NeedsChoice`]。
//!
//! 没有自动发现：地址只能来自用户输入，这里不扫描网段、不探测端口。也没有回写
//! 入口：这一层只有板 → PC 一个方向，唯一的请求是查一次快照。

use super::run::{classify, Address, Incoming, LiveHealth, LiveRun, LiveState, SnapshotSeed};
use super::zen::{self, Arrival};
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

/// 周期性快照刷新间隔：跟踪 coordinator 权威节点状态变化（如 `Running` → `Stopped`）
/// 以及中途新启动的数据流，同时不引入高负载查询。
const SNAPSHOT_REFRESH_EVERY: Duration = Duration::from_secs(2);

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
    /// 泵线程已经退出（连不上、板走了、板端宣告结束、或等多块板点明）。
    ///
    /// 与 `closed` 分开：等用户点明哪块板时这条会话既没断也没有内容可回看，
    /// 但泵已经结束了。**不能**拿它去建新订阅——那样用户在同一个地址上再点一次
    /// 「连接」会拿到一个没人读的旧会话，看着像连上了，其实一行数据都不会来。
    finished: AtomicBool,
}

impl Feed {
    pub fn address(&self) -> &str {
        &self.address
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // 泵线程里任何一处 panic 都不该让界面永久卡死：中毒的锁照样读。
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// `hello`（或快照）里声明的板端主机名。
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

    /// 泵线程是否已经退出。退出之后这条会话只能被读、不能再被复用。
    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    fn finish(&self) {
        self.finished.store(true, Ordering::SeqCst);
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
                        // 这条记录归到某次运行，但它同样证明「连接层还听得见」。
                        // 只更新连接层的收发时刻，不动它的行数、节点表和日志：
                        // 否则一条真实故障会让连接层凭空多出几个节点。
                        //
                        // 这一句就是 badge 的依据。少了它，界面上会出现「3 nodes、
                        // 一处真实 fault」和 `Connecting` 同时存在的自相矛盾。
                        inner.link.heard(now);
                        if inner.flow_mut(&id).is_none() {
                            // 第一次见到这条 flow：它的视图从此刻开始，不继承任何
                            // 别人的事实，也不重放之前的行。
                            let host = inner.link.hostname().map(str::to_string);
                            // 设备名只有一个来源：连接层那条记录上的字段。它由
                            // `dviz/<robot>/f072` 这个 key 决定（见 `set_robot`），
                            // 这里再存一份只会两处不同步。
                            let robot = inner.link.robot().map(str::to_string);
                            let address = self.address.clone();
                            let mut run = LiveRun::new();
                            run.begin(&address, now);
                            if let Some(host) = host.as_deref() {
                                run.set_hostname(host);
                            }
                            if let Some(robot) = robot.as_deref() {
                                run.set_robot(robot);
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

    /// 每轮泵之后推进一次时间：静默降级要能被看见。
    fn tick(&self) {
        let now = Instant::now();
        let mut inner = self.lock();
        inner.link.tick(now);
        for (_, run) in inner.flows.iter_mut() {
            run.tick(now);
        }
    }

    /// 把认准的设备名转抄到每一条运行上（含之后新建的那些，见 `route`）。
    ///
    /// 只写在连接层那一条上：它是唯一来源，运行视图都从这里取。
    fn set_robot(&self, robot: &str) {
        let mut inner = self.lock();
        inner.link.set_robot(robot);
        for (_, run) in inner.flows.iter_mut() {
            run.set_robot(robot);
        }
    }

    /// 板端发布器说它还在（liveliness 令牌存在）：只记在链路上，不动计数。
    fn alive(&self) {
        let now = Instant::now();
        let mut inner = self.lock();
        inner.link.alive(now);
        for (_, run) in inner.flows.iter_mut() {
            run.alive(now);
        }
    }

    /// 用板端快照打底。
    ///
    /// 快照是**摘要**：条数、节点、以及 daemon 明说的那次退出。它不含日志正文，
    /// 也不含事件顺序，所以恢复出来的运行会自己声明「只有摘要」。已经因为实时
    /// 消息存在的 flow 不被覆盖：实时那一份更新。
    fn apply_seed(&self, seed: &SnapshotSeed) {
        let now = Instant::now();
        // 板端自己说运行结束了：恢复的是结束后的现场，不是实时流。别的取值
        // （streaming）才继续按实时对待。
        let ended = matches!(seed.state.as_deref(), Some("ended" | "closed"));
        let mut inner = self.lock();
        if let Some(host) = seed.host.as_deref() {
            inner.link.set_hostname(host);
        }
        for notice in &seed.notices {
            inner.link.seed_notice(notice);
        }
        let inner_robot = inner.link.robot().map(str::to_string);
        for run in &seed.runs {
            let index = match inner
                .flows
                .iter()
                .position(|(id, _)| id == &run.dataflow_id)
            {
                Some(index) => index,
                None => {
                    let mut fresh = LiveRun::new();
                    fresh.begin(&self.address, now);
                    if let Some(host) = seed.host.as_deref() {
                        fresh.set_hostname(host);
                    }
                    // 快照里的运行同样要带设备名：它是「这块板上的一条运行」，
                    // 不是「某个地址上的一条运行」。
                    if let Some(robot) = inner_robot.as_deref() {
                        fresh.set_robot(robot);
                    }
                    inner.flows.push((run.dataflow_id.clone(), fresh));
                    inner.flows.len() - 1
                }
            };
            inner.flows[index].1.seed(run, ended, now);
        }
        // 连接层自己也要跟着这份快照落位。重连时这一步最容易漏：快照明明写着
        // `ended`，面板却仍停在 `Connecting`，用户就一直等一个不会来的实时流。
        match seed.state.as_deref() {
            Some("ended" | "closed") => {
                // 已经收工：写成结束，并说明拿到的只是摘要。
                if inner.closed.is_none() {
                    inner.link.seed_end("板端已结束 · 只有快照摘要");
                }
            }
            // 板端自称在跑：**不**据此写「实时」。`LIVE` 只能由收到的记录给出，
            // 否则一份旧快照就能把面板点亮。保持「已连上」，让记录自己说话；
            // 真要一直没记录，界面会诚实地说「安静，不等于坏了」。
            Some(_) => {}
            // 没见过这个字段（旧版板端）：不猜，保持原样。
            None => {}
        }
        inner.link.touch_generation();
    }

    /// 周期性用板端快照静默同步节点权威状态与中途新启的 flow，不注入「只有节点摘要」提示。
    fn refresh_seed(&self, seed: &SnapshotSeed) -> bool {
        let now = Instant::now();
        let mut inner = self.lock();
        let mut any_changed = false;
        if let Some(host) = seed.host.as_deref() {
            let trimmed = host.trim();
            if !trimmed.is_empty() && inner.link.hostname() != Some(trimmed) {
                inner.link.set_hostname(trimmed);
                any_changed = true;
            }
        }
        for notice in &seed.notices {
            let trimmed = notice.trim();
            if !trimmed.is_empty()
                && !inner
                    .link
                    .notices()
                    .iter()
                    .any(|existing| existing == trimmed)
            {
                inner.link.seed_notice(trimmed);
                any_changed = true;
            }
        }
        let inner_robot = inner.link.robot().map(str::to_string);
        for run in &seed.runs {
            let index = match inner
                .flows
                .iter()
                .position(|(id, _)| id == &run.dataflow_id)
            {
                Some(index) => index,
                None => {
                    let mut fresh = LiveRun::new();
                    fresh.begin(&self.address, now);
                    if let Some(host) = seed.host.as_deref() {
                        fresh.set_hostname(host);
                    }
                    if let Some(robot) = inner_robot.as_deref() {
                        fresh.set_robot(robot);
                    }
                    inner.flows.push((run.dataflow_id.clone(), fresh));
                    any_changed = true;
                    inner.flows.len() - 1
                }
            };
            if inner.flows[index].1.refresh_snapshot_run(run, now) {
                any_changed = true;
            }
        }
        if any_changed {
            inner.link.touch_generation();
        }
        any_changed
    }

    /// 同一 endpoint 上有多台板，等用户点明是哪一台。
    ///
    /// 与 [`mark_closed`](Self::mark_closed) 的区别：这不是一条「结束了的链路」，
    /// 而是一条**没法开始**的链路。所以不写 `closed`（那会让界面以为连接已断、
    /// 内容可回看），只把候选留给界面。
    fn mark_needs_choice(&self, sources: Vec<String>) {
        self.lock().link.needs_choice(sources);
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
        // 规范键带上设备名：`f071@board:7447` 与 `tdpi@board:7447` 是两条会话。
        Some(parsed) => parsed.canonical(),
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

/// 当前在册且仍活着的会话地址，按规范键（`[robot@]host:port`）排序。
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
    let parsed = Address::parse(address).ok_or_else(|| {
        format!(
            "地址需写成 [设备名@]host:port（IPv6 用 [addr]:port）· {}",
            address.trim()
        )
    })?;
    let key = parsed.canonical();

    let mut registry = registry_lock();
    if let Some(existing) = registry.get(&key).and_then(Weak::upgrade) {
        // 已经收工的会话不再复用：留着它，用户点「连接」会连到一个没人读的壳。
        if !existing.is_closed() && !existing.is_stopped() && !existing.is_finished() {
            existing.observers.fetch_add(1, Ordering::SeqCst);
            return Ok(Subscription { feed: existing });
        }
    }

    let feed = Arc::new(Feed {
        address: key.clone(),
        inner: Mutex::new(Inner::new()),
        observers: AtomicUsize::new(1),
        stop: AtomicBool::new(false),
        finished: AtomicBool::new(false),
    });
    registry.insert(key, Arc::downgrade(&feed));
    drop(registry);

    spawn_pump(Arc::downgrade(&feed));
    Ok(Subscription { feed })
}

/// 泵线程：建会话、查快照、收消息、推进时间，直到没人要或板端发布器离开。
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
        // 无论从哪条路退出，这条会话都算收工：之后的「连接」必须建新的，不能
        // 复用一个没人读的壳。
        struct Handover<'a>(&'a Feed);
        impl Drop for Handover<'_> {
            fn drop(&mut self) {
                self.0.finish();
            }
        }
        let _handover = Handover(&feed);

        let Some(address) = Address::parse(&feed.address) else {
            feed.mark_closed(format!("地址无法解析 · {}", feed.address));
            return;
        };
        // 建链成功之后才让连接层进入 `Connecting`：`begin` 会清空这一层的事实，
        // 放在前面就会把「连不上」的原因一起抹掉。此刻还没有任何消息被分发，所以
        // 这里不会丢掉历史。
        feed.lock().link.begin(&feed.address, Instant::now());

        let mut link = match zen::open(&address) {
            zen::Opened::Streaming(link) => link,
            // 这个 endpoint 上不止一台板：不猜、不合并，把候选交出去让用户点明。
            zen::Opened::Ambiguous(sources) => {
                feed.mark_needs_choice(sources);
                return;
            }
            zen::Opened::Unreachable(error) => {
                feed.mark_closed(error);
                return;
            }
        };

        // 认准的设备名要写到每一条运行上：同一 endpoint 上可能挂着好几台板，
        // 界面必须说得清「现在看的是哪一台」，否则用户没法判断这块面板是不是
        // 自己以为的那台设备。
        feed.set_robot(link.robot());

        // 先问快照，再收实时消息。顺序不能反：反过来的话，这中间到达的记录会先
        // 把 flow 建起来，随后被快照里的旧摘要盖掉。
        match link.snapshot() {
            Some(seed) => feed.apply_seed(&seed),
            // 查不到快照不是错误：板端可能刚启动（还什么都没发生），也可能这份
            // 实现没有 queryable。实时消息照样能说明问题，界面不必为此报错。
            None => {}
        }

        let mut last_snapshot_refresh = Instant::now();

        loop {
            if feed.is_stopped() {
                break;
            }
            let mut ended = None;
            for arrival in link.drain() {
                match arrival {
                    Arrival::Record(record) => feed.route(&record),
                    Arrival::Alive => feed.alive(),
                    Arrival::Gone => {
                        ended = Some("板端发布器已离开 · 内容保留，不再实时".to_string());
                        break;
                    }
                    // 板端主动宣告收尾。这是**唯一**能把「安静」与「结束」分清的事实：
                    // stdin EOF 之后板端还会留着快照一段时间，若只看「多久没消息」，
                    // 一次正常收尾会被说成停滞，用户就分不清该等还是该走。
                    Arrival::State(state) => {
                        if state.is_over() {
                            ended = Some(format!("板端已结束 · {}", state.reason()));
                            break;
                        }
                    }
                }
            }
            if let Some(reason) = ended {
                feed.mark_closed(reason);
                break;
            }
            if last_snapshot_refresh.elapsed() >= SNAPSHOT_REFRESH_EVERY {
                if let Some(seed) = link.snapshot() {
                    feed.refresh_seed(&seed);
                }
                last_snapshot_refresh = Instant::now();
            }
            feed.tick();
            thread::sleep(PUMP_EVERY);
        }
        link.close();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const FAILED_FLOW: &str = "01a23afa-d8b9-7c44-84be-5ada96f2f2f3";

    /// 一个不起泵线程的会话，只是为了在进程内喂几行真实记录进去。
    fn bare(address: &str) -> Arc<Feed> {
        let feed = Arc::new(Feed {
            address: address.to_string(),
            inner: Mutex::new(Inner::new()),
            observers: AtomicUsize::new(1),
            stop: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        });
        feed.lock().link.begin(address, Instant::now());
        feed
    }

    fn sink_failure() -> String {
        format!(
            r#"{{"dataflow_id":"{FAILED_FLOW}","node_id":"f071_sink","level":"ERROR","target":"daemon","message":"exited with code 1 with stderr output:\nRuntimeError: mismatch on ['correlation_id']","timestamp":"2026-12-03T08:17:31.000Z"}}"#
        )
    }

    fn sink_info() -> String {
        format!(
            r#"{{"dataflow_id":"{FAILED_FLOW}","node_id":"f071_sink","level":"INFO","target":"node","message":"[f071_sink] started","timestamp":"2026-12-03T08:17:30.000Z"}}"#
        )
    }

    /// 真板上出现过的一屏：运行里已经有节点和一处真实故障，badge 却还写着
    /// `Connecting`，十几秒后又变成「No data for 17s」。
    ///
    /// 原因是有 flow 的记录只进了 flow 那个桶，连接层从未记下「我刚收到过东西」。
    /// 但记录到了就是到了：这一侧的收包时间是事实，不能因为分桶而丢掉。
    #[test]
    fn a_flow_record_also_proves_the_link_is_still_hearing_the_board() {
        let feed = bare("tdpi@127.0.0.1:7447");
        assert!(matches!(feed.state(), LiveState::Connecting));

        feed.route(&sink_info());
        feed.route(&sink_failure());
        assert_eq!(
            feed.state(),
            LiveState::Streaming,
            "刚收到记录就不该还写着连接中"
        );

        // 分桶归分桶，连接层不得因此涨出节点或日志：那是这条运行的事实。
        let inner = feed.lock();
        assert!(
            inner.link.nodes().is_empty(),
            "连接层不得凭空多出节点：{:?}",
            inner.link.nodes()
        );
        assert!(
            inner.link.logs().is_empty(),
            "连接层不得收下属于某次运行的日志"
        );
        let flow = inner.flows.first().expect("这条运行应当已经建起来").1.clone();
        assert_eq!(flow.nodes().len(), 1);
        assert!(flow.logs().len() >= 1);
    }

    /// 反之亦然：安静够久仍然是安静的证据，界面回到「停滞」，不假装实时。
    #[test]
    fn silence_still_ends_in_a_stall_even_after_the_link_heard_a_record() {
        let feed = bare("tdpi@127.0.0.1:7447");
        feed.route(&sink_info());
        assert_eq!(feed.state(), LiveState::Streaming);
        feed.lock()
            .link
            .tick(Instant::now() + Duration::from_secs(60));
        assert!(
            matches!(feed.state(), LiveState::Stalled { .. }),
            "没有新消息、也没有存活令牌，就该说停滞：{:?}",
            feed.state()
        );
    }

    /// 重连时板端回一份 `ended` 快照：面板必须写成「已结束」，不能还挂着
    /// 「连接中」——那会让用户一直等一个不会到来的实时流。
    ///
    /// 真板上复现过：同一 endpoint 重连，板端同一时刻明明回了一份带两条真实
    /// flow 的 `ended` 快照，界面上却是一片空态。
    #[test]
    fn an_ended_snapshot_ends_the_link_instead_of_leaving_it_connecting() {
        let feed = bare("tdpi@127.0.0.1:7447");
        feed.lock().link.set_robot("tdpi");
        assert!(matches!(feed.state(), LiveState::Connecting));

        let seed = crate::live_status::parse_snapshot(
            r#"{
                "schema": "dorobot-live-status/2",
                "host": "tdpi",
                "state": "ended",
                "notices": ["upstream ended · stdin EOF"],
                "runs": [
                    {"dataflow_id": "01a23afb-18b6-7a04-ae24-c69b9440edda", "events": 50,
                     "nodes": [{"node_id": "f071_echo", "events": 50}]},
                    {"dataflow_id": "01a23afa-d8b9-7c44-84be-5ada96f2f2f3", "events": 58,
                     "nodes": [{"node_id": "f071_sink", "events": 30, "exit_code": 1}]}
                ]
            }"#,
        )
        .expect("快照应当解析得出来");
        feed.apply_seed(&seed);

        match feed.state() {
            LiveState::Disconnected { reason } => {
                assert!(reason.contains("板端已结束"), "要写清是板端收工了：{reason}");
            }
            other => panic!("ended 快照不该停在 {other:?}"),
        }
        let flows = feed.flows();
        assert_eq!(flows.len(), 2, "快照里的两条运行都要恢复：{flows:?}");
        assert!(
            flows.iter().any(|flow| flow.failed == 1),
            "失败那条的故障要跟着恢复"
        );
        // 摘要不是实时数据：恢复出来的运行不得被说成正在跑。
        let view = feed.view(&flows[0].id).expect("运行视图");
        assert_eq!(view.robot(), Some("tdpi"), "恢复的运行要带着设备名");
        assert!(
            !view.state().is_live(),
            "快照恢复的运行不得标成实时：{:?}",
            view.state()
        );
    }

    /// 板端说自己还在跑时，也不许只凭快照就点亮「实时」。
    #[test]
    fn a_running_snapshot_alone_does_not_claim_the_link_is_live() {
        let feed = bare("tdpi@127.0.0.1:7447");
        let seed = crate::live_status::parse_snapshot(
            r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[]}"#,
        )
        .expect("快照应当解析得出来");
        feed.apply_seed(&seed);
        assert!(
            !feed.state().is_live(),
            "没有收到任何记录，就不能写实时：{:?}",
            feed.state()
        );
    }

    /// 外环同一条 socket 上真实抓到的 130 行，原样喂进来：两条运行各自成桶，
    /// 失败只属于失败的那条。
    ///
    /// 这份夹具是旧 TCP 协议的原始字节，但在 Zenoh 之后它仍然是**真实板端输出**，
    /// 而分桶规则只有一份实现（`classify` + `route`）。所以留着它：换的是传输，
    /// 不是判断。谁要是把分桶写坏了，这里会立刻红。
    #[test]
    fn the_captured_socket_still_keeps_its_two_flows_apart() {
        const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/live/preflight-two-flows.ndjson");
        let feed = bare("tdpi@192.168.1.100:7447");
        let text = std::str::from_utf8(FIXTURE).expect("夹具是 UTF-8");
        let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
        assert_eq!(lines.len(), 130, "夹具就是当时抓到的 130 行");
        for line in &lines {
            feed.route(line);
        }

        let flows = feed.flows();
        assert_eq!(flows.len(), 2, "两条真实运行各成一桶：{flows:?}");
        let failed = flows
            .iter()
            .find(|flow| flow.id == FAILED_FLOW)
            .expect("失败的那条要在");
        let healthy = flows
            .iter()
            .find(|flow| flow.id != FAILED_FLOW)
            .expect("健康的那条要在");
        assert_eq!(failed.failed, 1, "失败只落在 f071_sink 上");
        assert_eq!(healthy.failed, 0, "健康的运行不得继承别人的失败：{healthy:?}");

        // 具体的失败事实要留在它自己的运行里，且带着真正的 exit code。
        let view = feed.view(FAILED_FLOW).expect("失败运行的视图");
        let sink = view
            .nodes()
            .iter()
            .find(|node| node.node == "f071_sink")
            .expect("f071_sink 要在");
        assert_eq!(sink.health(), LiveHealth::Failed);
        assert_eq!(sink.exit_code, Some(1));
        assert!(
            view.mismatch().is_some_and(|line| line.contains("correlation_id")),
            "真正的断言失败要留着：{:?}",
            view.mismatch()
        );

        // 健康那条的节点不得被标坏。
        let healthy_view = feed.view(&healthy.id).expect("健康运行的视图");
        assert!(
            healthy_view
                .nodes()
                .iter()
                .all(|node| node.health() != LiveHealth::Failed),
            "健康运行的节点不得被标坏：{:?}",
            healthy_view.nodes()
        );
    }

    /// 垃圾字节既不算数据，也不保活：面板不许因为它写「实时」。
    #[test]
    fn junk_never_makes_the_link_look_live() {
        let feed = bare("tdpi@127.0.0.1:7447");
        for junk in ["", "  ", "{not json", "]]]", "\u{0}\u{1}"] {
            feed.route(junk);
        }
        assert!(
            !feed.state().is_live(),
            "垃圾不得把链路说成实时：{:?}",
            feed.state()
        );
        assert!(feed.flows().is_empty(), "垃圾不得造出运行");
    }

    /// 已经断开的链路不会被迟到的记录复活。
    #[test]
    fn a_late_record_does_not_revive_a_closed_link() {
        let feed = bare("tdpi@127.0.0.1:7447");
        feed.mark_closed("板端发布器已离开 · 内容保留，不再实时".to_string());
        let before = feed.lock().link.generation();
        feed.route(&sink_info());
        assert_eq!(
            feed.state(),
            LiveState::Disconnected {
                reason: "板端发布器已离开 · 内容保留，不再实时".to_string()
            }
        );
        assert_eq!(feed.lock().link.generation(), before, "断开的链路不该再变");
    }

    #[test]
    fn periodic_refresh_updates_node_health_and_discovers_mid_session_flows_without_stale_notice() {
        let feed = bare("robot-g1-01@127.0.0.1:7447");
        feed.set_robot("robot-g1-01");

        // Initial flow discovered via refresh_seed with authoritative Running status.
        let seed_running = crate::live_status::parse_snapshot(
            r#"{
                "schema": "dorobot-live-status/2",
                "host": "tdpi",
                "state": "streaming",
                "runs": [{
                    "dataflow_id": "flow-coord-a",
                    "events": 2,
                    "nodes": [{"node_id": "g1_status", "events": 2, "status": "Running"}]
                }]
            }"#,
        )
        .expect("running seed");
        assert!(feed.refresh_seed(&seed_running));
        let view_a = feed.view("flow-coord-a").expect("flow-coord-a visible");
        assert_eq!(view_a.robot(), Some("robot-g1-01"));
        assert_eq!(view_a.nodes()[0].health(), LiveHealth::Running);
        assert!(
            view_a.notices().is_empty(),
            "refresh_seed must not inject snapshot-only notice"
        );

        // Flow A transitions to Stopped and Flow B starts mid-session as Running.
        let seed_restarted = crate::live_status::parse_snapshot(
            r#"{
                "schema": "dorobot-live-status/2",
                "host": "tdpi",
                "state": "streaming",
                "runs": [
                    {
                        "dataflow_id": "flow-coord-a",
                        "events": 2,
                        "nodes": [{"node_id": "g1_status", "events": 2, "status": "Stopped"}]
                    },
                    {
                        "dataflow_id": "flow-coord-b",
                        "events": 0,
                        "nodes": [{"node_id": "g1_status", "events": 0, "status": "Running"}]
                    }
                ]
            }"#,
        )
        .expect("restarted seed");
        assert!(feed.refresh_seed(&seed_restarted));

        let flows = feed.flows();
        assert_eq!(flows.len(), 2);
        let view_a_after = feed.view("flow-coord-a").expect("flow-coord-a");
        assert_eq!(view_a_after.nodes()[0].health(), LiveHealth::Stopped);
        assert!(view_a_after.notices().is_empty());

        let view_b = feed.view("flow-coord-b").expect("flow-coord-b");
        assert_eq!(view_b.nodes()[0].health(), LiveHealth::Running);
        assert!(view_b.notices().is_empty());
    }
}
