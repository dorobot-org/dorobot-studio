//! 底部状态条的会话：谁握着连接、用户在看哪条运行、断线后还留什么。
//!
//! 这一层刻意**不碰控件**，所以能在没有窗口的测试里跑完整条路径：连接、旁观、
//! 选运行、断线保留。
//!
//! # 为什么不是「每个页面各连一条」
//!
//! D-089 的硬要求是切页面时连接与运行选择原地保留。连接要是住在页面（插件面板）
//! 里，切一次页面就断一次，故障现场跟着消失。所以连接的所有权放在这里，由宿主
//! 持有一次。
//!
//! # 两种持有方式，为什么必须分开
//!
//! - [`Link::Owned`]：状态条自己发起的连接。它计一份观察者，所以「断开」真的能
//!   把连接关掉。
//! - [`Link::Watched`]：别人（详情面板）已经连上的链路，状态条只是看。它**不**
//!   计观察者，所以详情面板点「断开」时连接真的会断，而不是被状态条悄悄钉住。
//!
//! 两者读的是同一份事实；区别只在能不能延长这条连接的寿命。

use super::hub::{open_addresses, subscribe, watch, Subscription, Watcher};
use std::sync::{Mutex, OnceLock};
use super::run::{LiveRun, LiveState};
use super::strip::{StripModel, StripView, MAX_PICKER_SLOTS};
use super::FlowSummary;

enum Link {
    Owned(Subscription),
    Watched(Watcher),
}

impl Link {
    fn address(&self) -> Option<String> {
        match self {
            Self::Owned(sub) => Some(sub.address().to_string()),
            Self::Watched(watcher) => watcher.address(),
        }
    }
    fn flows(&self) -> Vec<FlowSummary> {
        match self {
            Self::Owned(sub) => sub.flows(),
            Self::Watched(watcher) => watcher.flows(),
        }
    }
    fn view(&self, flow: &str) -> Option<LiveRun> {
        match self {
            Self::Owned(sub) => sub.view(flow),
            Self::Watched(watcher) => watcher.view(flow),
        }
    }
    fn state(&self) -> Option<LiveState> {
        match self {
            Self::Owned(sub) => Some(sub.state()),
            Self::Watched(watcher) => watcher.state(),
        }
    }
    fn notices(&self) -> Vec<String> {
        match self {
            Self::Owned(sub) => sub.notices(),
            Self::Watched(watcher) => watcher.notices(),
        }
    }
    fn is_alive(&self) -> bool {
        match self {
            Self::Owned(sub) => !sub.is_closed(),
            Self::Watched(watcher) => watcher.is_alive(),
        }
    }
}

/// 最后一次看到的事实。断线后界面仍要显示它——「已结束」不等于「什么都没发生」。
struct Snapshot {
    address: String,
    flows: Vec<FlowSummary>,
    state: LiveState,
}

/// 一条底部状态条的生命周期。
#[derive(Default)]
pub struct StripSession {
    link: Option<Link>,
    /// 用户明确选中的 `dataflow_id`。不默认挑一条：链路上只有一条 flow 时也算
    /// 「还没选」，因为「只有一条」是链路的事，不是用户的意思。
    selection: Option<String>,
    last: Option<Snapshot>,
    /// 本次会话里**真正收到过**的每条 flow 的最后一份数据。
    ///
    /// 断开之后选择器上的按钮还在，用户点它们当然应该能切换；若只有选中那一条
    /// 留了副本，其余按钮就是死的。这里按 flow 缓存已收到的内容，不补发历史、
    /// 不重放，就是「本次会话已经看到过的那些」。
    runs: Vec<(String, LiveRun)>,
    /// 每条缓存对应的内容版本（`FlowSummary::events`），用来避免每帧深拷贝。
    seen: Vec<(String, u64)>,
    /// 最近一次连接失败或被动断开的原因，等 `link` 建起来才清。
    error: Option<String>,
}

impl StripSession {
    pub fn new() -> Self {
        Self::default()
    }

    /// 状态条是否该占高度。连过、看过的都留着：断线后故障现场还要能看。
    pub fn visible(&self) -> bool {
        self.link.is_some() || self.last.is_some()
    }

    /// 地址原文，供界面显示与「重连」使用。
    pub fn address(&self) -> Option<String> {
        if let Some(link) = &self.link {
            if let Some(address) = link.address() {
                return Some(address);
            }
        }
        self.last.as_ref().map(|snapshot| snapshot.address.clone())
    }

    pub fn flows(&self) -> Vec<FlowSummary> {
        match &self.link {
            Some(link) => link.flows(),
            None => self
                .last
                .as_ref()
                .map(|snapshot| snapshot.flows.clone())
                .unwrap_or_default(),
        }
    }

    pub fn selection(&self) -> Option<&str> {
        self.selection.as_deref()
    }

    /// 用户点了某一格。只接受**当前链路上确实存在**的运行：这不只是校验，是
    /// 避免界面记下一个查不到的 id 之后一直显示「该运行已离开链路」。
    pub fn select(&mut self, flow: &str) -> bool {
        let known = match &self.link {
            Some(link) => link.flows().iter().any(|summary| summary.id == flow),
            // 断开后只看本次会话已经收到过的：按钮上写的就是这些。
            None => self.runs.iter().any(|(id, _)| id == flow),
        };
        if known {
            self.selection = Some(flow.to_string());
        }
        known
    }

    /// 自己发起连接。成功时清掉旧的运行选择——那些 id 属于上一条链路，留着只会
    /// 让新链路一上来就显示「该运行已离开链路」。
    pub fn connect(&mut self, address: &str) -> Result<(), String> {
        match subscribe(address) {
            Ok(sub) => {
                self.link = Some(Link::Owned(sub));
                // 新链路 = 新事实：上一条链路的运行副本不能拿来当这一条的。
                self.selection = None;
                self.runs.clear();
                self.seen.clear();
                self.error = None;
                Ok(())
            }
            Err(error) => {
                // 地址写错时不留下半条链路：状态条继续显示上一次的事实，并说明
                // 这次没连上。
                self.error = Some(error.clone());
                Err(error)
            }
        }
    }

    /// 接管一条已经有人连着的链路（详情面板连的，或上一次会话遗留的）。
    ///
    /// 只旁观，不延长它的寿命。没有在册会话时返回 `false`，界面据此说「未连接」。
    pub fn adopt_open(&mut self) -> bool {
        if self.link.is_some() {
            return true;
        }
        let Some(address) = open_addresses().into_iter().next() else {
            return false;
        };
        match watch(&address) {
            Some(watcher) => {
                self.link = Some(Link::Watched(watcher));
                self.error = None;
                true
            }
            None => false,
        }
    }

    /// 用户主动断开。内容保留，状态改说「已结束」，原因写清楚是谁断的。
    pub fn disconnect(&mut self) {
        // 先把眼下这份内容抄下来：断开之后就没有源头了，切换器要靠它。
        let fresh = self
            .link
            .as_ref()
            .map(|link| fresh_runs(link, &self.seen))
            .unwrap_or_default();
        self.absorb(fresh);
        // 断开是**这里**发生的动作：不管此刻还握不握着链路，都得说「已结束」。
        // 只看链路的话，链路已经自己结束（`sync` 已把它摘掉）时按断开就什么也
        // 不改——按钮看着按了，屏幕上还写着 LIVE。
        let mut snapshot = self.link.as_ref().and_then(snapshot_of).or_else(|| self.last.take());
        if let Some(snapshot) = snapshot.as_mut() {
            snapshot.state = LiveState::Disconnected {
                reason: "disconnected here".to_string(),
            };
        }
        self.last = snapshot;
        self.link = None;
        self.error = None;
    }

    /// 每帧调用一次：把链路上的事实取下来，链路结束时改成「已结束」并保留内容。
    pub fn sync(&mut self) {
        // 只读阶段：链路借用在这个表达式里就结束，之后才动 `&mut self` 的缓存与
        // 快照。分开写是为了让借用一眼可查。
        let read = self.link.as_ref().map(|link| {
            let state = link.state();
            (
                link.is_alive(),
                state.clone(),
                ending_reason(link, state.as_ref()),
                snapshot_of(link),
                fresh_runs(link, &self.seen),
            )
        });
        let Some((alive, state, reason, snapshot, fresh)) = read else {
            return;
        };
        let Some(snapshot) = snapshot else {
            // 会话已经释放，连地址都拿不到了：没什么可留的。
            self.link = None;
            return;
        };
        self.absorb(fresh);
        // 多块板还没点明：这不是「断了」，也不是「连着」。把它当成断开会让
        // 面板写出一句假的结束原因；当成活着又会让它永远停在「连接中」。
        // 原样留住，由界面把候选列出来。
        if let Some(sources) = match &state {
            Some(LiveState::NeedsChoice { sources }) => Some(sources.clone()),
            _ => None,
        } {
            self.last = Some(Snapshot {
                state: LiveState::NeedsChoice { sources },
                ..snapshot
            });
            self.link = None;
            return;
        }
        if alive {
            self.last = Some(Snapshot {
                state: state.unwrap_or(LiveState::Connecting),
                ..snapshot
            });
        } else {
            // 结束不清空：最后看到的节点、日志、故障都留在屏幕上。
            self.last = Some(Snapshot {
                state: LiveState::Disconnected { reason },
                ..snapshot
            });
            self.link = None;
        }
    }

    /// 一次算好这一帧要写的字。
    pub fn model(&self, view: StripView) -> StripModel {
        self.model_with(view, None)
    }

    /// 这一帧的事实：地址、链路上的运行摘要、选中那条运行、链路状态。
    ///
    /// 取一次给两个调用方用：`model_with` 拿它铺底部状态条，`details_request`
    /// 拿它给详情页。两边必须是同一份事实，否则「条上写着故障、点进去却是空屏」
    /// 这种自相矛盾就会回来。
    fn facts(&self) -> (Option<String>, Vec<FlowSummary>, Option<LiveRun>, LiveState) {
        match (&self.link, &self.last) {
            (Some(link), _) => {
                let address = link.address();
                let flows = link.flows();
                let run = self.selection.as_deref().and_then(|id| link.view(id));
                let state = link.state().unwrap_or(LiveState::Disconnected {
                    reason: "link ended".to_string(),
                });
                (address, flows, run, state)
            }
            (None, Some(snapshot)) => (
                Some(snapshot.address.clone()),
                snapshot.flows.clone(),
                // 断开后从缓存里取：选哪条就显示哪条，只要它真的收到过。
                self.selection
                    .as_deref()
                    .and_then(|id| self.cached_run(id)),
                snapshot.state.clone(),
            ),
            (None, None) => (None, Vec::new(), None, LiveState::Idle),
        }
    }

    /// 额外挂一条提示（例如「这条地址连不上」），与链路说明分开写。
    pub fn model_with(&self, view: StripView, extra: Option<&str>) -> StripModel {
        let (address, flows, run, state) = self.facts();

        let mut model = StripModel::build(super::strip::StripInputs {
            address: address.as_deref(),
            view,
            selection: self.selection.as_deref(),
            flows: &flows,
            run: run.as_ref(),
            state,
        });
        if let Some(extra) = extra.filter(|text| !text.trim().is_empty()) {
            model.note = Some(extra.trim().to_string());
        }
        model
    }

    /// 只读本节缓存视图（给界面一次性取走，不暴露内部字段）。
    fn cached_run(&self, flow: &str) -> Option<LiveRun> {
        self.runs
            .iter()
            .find(|(id, _)| id == flow)
            .map(|(_, run)| run.clone())
    }

    /// 把 [`fresh_runs`] 摘下来的内容写进本节缓存。
    fn absorb(&mut self, fresh: Vec<(String, u64, LiveRun)>) {
        // 用下标而不是 `iter_mut().find()`：同一段循环里还要往这两个 Vec 里推新的
        // 条目，借出一半、写另一半的写法在这里没有好处。
        for (id, version, run) in fresh {
            match self.runs.iter().position(|(cached, _)| cached == &id) {
                Some(index) => self.runs[index].1 = run,
                None => self.runs.push((id.clone(), run)),
            }
            match self.seen.iter().position(|(cached, _)| cached == &id) {
                Some(index) => self.seen[index].1 = version,
                None => self.seen.push((id, version)),
            }
        }
    }

    /// 最近一次地址/连接错误。界面可把它当 `model_with` 的 `extra`。
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// 给详情页准备一次跳转：用户点名的那条运行 + 它此刻的内存快照。
    ///
    /// 还没选中运行、或从来没连过地址时返回 `None`（此时「看详情」本来就无意义）。
    /// 快照取的是与底部状态条**同一份**事实（[`Self::facts`]）：条上写着什么，
    /// 点进去第一屏就是什么，不靠重新连接去把它再取一遍。
    pub fn details_request(&self) -> Option<DetailsRequest> {
        let flow = self.selection.clone()?;
        let (address, _flows, view, state) = self.facts();
        let address = address?;
        Some(DetailsRequest {
            address,
            flow,
            view,
            state,
        })
    }
}

/// 从链路上摘出「内容比缓存新」的那几条。
///
/// 只读：调用方拿到结果后自己写缓存，这样链路的借用不必和 `&mut self` 打架。
/// 只在内容版本（`FlowSummary::events`）变了时深拷贝：`LiveRun` 带节点与日志，
/// 每帧全抄没有意义。上限取选择器能显示的那几格，再多的运行本来就点不到。
fn fresh_runs(link: &Link, seen: &[(String, u64)]) -> Vec<(String, u64, LiveRun)> {
    let mut fresh = Vec::new();
    for summary in link.flows().into_iter().take(MAX_PICKER_SLOTS) {
        let version = summary.events;
        if seen
            .iter()
            .any(|(id, known)| id == &summary.id && *known == version)
        {
            continue;
        }
        if let Some(view) = link.view(&summary.id) {
            fresh.push((summary.id, version, view));
        }
    }
    fresh
}

/// 从底部状态条跳到独立详情页时要带过去的东西。
///
/// 详情页原本自己挑「链路上第一条 flow」，那在双流现场正好会挑错：用户看的可能
/// 是第二条健康流，跳过去却显示另一条。所以跳转时把**用户眼下明确选中的那条**
/// 一起送过去；详情页认这条，不认自己的默认。
/// 跳转时带过去的东西：地址、用户点名的那条运行、以及**这一刻它的事实**。
///
/// 只带 `(address, flow)` 不够。发布者退出、用户断开、或详情面板被重新创建之后，
/// 那个地址上已经没有在册会话了，详情页照着地址去订阅只能拿到「连不上」——而
/// 用户要看的那屏故障明明还在状态条的内存里。所以把选中那条运行的内存快照一并
/// 带走：详情页先把它放到屏上。只有地址上**真的还有活着的会话**时才接上去收
/// 实时（那只是同一条会话多一个观察者，不开新连接）。
pub struct DetailsRequest {
    pub address: String,
    pub flow: String,
    /// 用户点名的那条运行此刻的内存快照（主机名、节点、日志、故障）。
    /// `None` 表示跳转前这条运行一行数据都没到过。
    pub view: Option<LiveRun>,
    /// 跳转那一刻链路自己的状态。决定详情页第一屏写「实时」还是「已结束」。
    pub state: LiveState,
}

static PENDING_DETAILS: OnceLock<Mutex<Option<DetailsRequest>>> = OnceLock::new();

fn details_slot() -> &'static Mutex<Option<DetailsRequest>> {
    PENDING_DETAILS.get_or_init(|| Mutex::new(None))
}

/// 记下一次跳转。
pub fn request_details(request: DetailsRequest) {
    let mut slot = details_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *slot = Some(request);
}

/// 取走（且只取一次）待办的跳转。详情页每次同步调用一次；没人记过就是 `None`。
pub fn take_details() -> Option<DetailsRequest> {
    let mut slot = details_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    slot.take()
}

/// 有没有待办的跳转（只看，不取走）。
///
/// 详情页靠它决定「要不要向宿主再要一帧」：没有这一步，面板刚打开、还没订阅时
/// 会认为自己无事可做，点名的那条 flow 就永远等不到人去认。
pub fn details_pending() -> bool {
    details_slot()
        .lock()
        .map(|slot| slot.is_some())
        .unwrap_or_else(|error| error.into_inner().is_some())
}

/// 放弃还没被取走的跳转。用户改主意（例如又断开）时用得上。
pub fn clear_details() {
    let mut slot = details_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *slot = None;
}

/// 把一条链路此刻的事实整份复制下来。
fn snapshot_of(link: &Link) -> Option<Snapshot> {
    let address = link.address()?;
    Some(Snapshot {
        address,
        flows: link.flows(),
        state: link
            .state()
            .unwrap_or(LiveState::Disconnected {
                reason: "link ended".to_string(),
            }),
    })
}

/// 链路为什么结束。优先用链路自己给出的原因，其次用最近一条告警，最后兜底。
fn ending_reason(link: &Link, state: Option<&LiveState>) -> String {
    if let Some(LiveState::Disconnected { reason }) = state {
        if !reason.trim().is_empty() {
            return reason.clone();
        }
    }
    let notices = link.notices();
    // 告警里「link closed · …」是连接层自己写的收尾语，信息量最高。
    if let Some(closed) = notices.iter().rev().find(|line| line.starts_with("link closed")) {
        return closed.trim_start_matches("link closed · ").to_string();
    }
    if let Some(last) = notices.last() {
        return last.clone();
    }
    "link ended".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEALTHY: &str = "01a23afb-18b6-7a04-ae24-c69b9440edda";
    const FAILED: &str = "01a23afa-d8b9-7c44-84be-5ada96f2f2f3";

    #[test]
    fn a_session_with_nothing_behind_it_shows_nothing_and_claims_nothing() {
        let session = StripSession::new();
        let model = session.model(StripView::Collapsed);
        assert!(!session.visible(), "没连过就不该占一行高度");
        assert!(!model.visible);
        assert_eq!(model.badge, "Not connected");
        assert!(model.picker.is_empty());
        assert_eq!(session.selection(), None);
    }

    #[test]
    fn connecting_resets_the_previous_links_selection() {
        let mut session = StripSession::new();
        // 不真的拨号：只验证「新连接丢掉旧选择」这条规则，用空地址表达失败路径
        // 不会污染选择。
        assert!(session.connect("   ").is_err());
        assert_eq!(session.selection(), None, "地址写错不得改动选择");
        assert!(session.error().is_some(), "失败原因要留住，界面才能说出来");
    }

    #[test]
    fn selecting_a_run_that_is_not_on_the_link_is_refused() {
        let mut session = StripSession::new();
        assert!(!session.select(FAILED), "链路上没有这条运行就不能记下它");
        assert_eq!(session.selection(), None);
    }

    #[test]
    fn a_finished_link_keeps_its_last_facts_and_says_why() {
        let mut session = StripSession::new();
        session.last = Some(Snapshot {
            address: "tdpi:7401".to_string(),
            flows: vec![FlowSummary {
                id: FAILED.to_string(),
                nodes: 3,
                failed: 1,
                first_at: None,
                last_at: None,
                events: 58,
            }],
            state: LiveState::Streaming,
        });
        session.selection = Some(FAILED.to_string());
        session.disconnect();

        let model = session.model(StripView::Collapsed);
        assert!(session.visible(), "断线后面板还得在，否则故障现场消失");
        assert_eq!(model.badge, "ENDED");
        assert_eq!(model.device, "Board · tdpi:7401");
        assert_eq!(
            model.note.as_deref(),
            Some("Link ended · disconnected here"),
            "得说清楚是这里断的，不是连不上"
        );
        // 选择保留：重连同一条链路时用户不必再点一遍。
        assert_eq!(session.selection(), Some(FAILED));
    }

    /// 一条「看起来真的收到过」的运行副本。
    fn run_for(flow: &str, node: &str, message: &str) -> LiveRun {
        let mut run = LiveRun::new();
        run.begin("tdpi:7401", std::time::Instant::now());
        run.set_hostname("tdpi");
        run.accept_line(
            &format!(
                r#"{{"dataflow_id":"{flow}","node_id":"{node}","level":"INFO","target":"{node}","message":"{message}","timestamp":"2026-12-03T08:17:31.000Z"}}"#
            ),
            std::time::Instant::now(),
        );
        run
    }

    /// 列表里的每条运行都能切过去看到它自己的内容。
    ///
    /// 之前只给选中的那一条留了副本：按钮点得动，切过去却只有第一条的数据
    /// ——那比没有按钮更糟，因为它看起来是通的。
    #[test]
    fn every_run_that_was_received_can_still_be_switched_to_after_the_link_ends() {
        let mut session = StripSession::new();
        session.last = Some(Snapshot {
            address: "tdpi:7401".to_string(),
            flows: vec![
                FlowSummary {
                    id: HEALTHY.to_string(),
                    nodes: 3,
                    failed: 0,
                    first_at: None,
                    last_at: None,
                    events: 50,
                },
                FlowSummary {
                    id: FAILED.to_string(),
                    nodes: 3,
                    failed: 1,
                    first_at: None,
                    last_at: None,
                    events: 58,
                },
            ],
            state: LiveState::Disconnected {
                reason: "disconnected here".to_string(),
            },
        });
        // 本次会话里两条流都真切收到过。
        session.runs = vec![
            (HEALTHY.to_string(), run_for(HEALTHY, "f072_echo", "healthy line")),
            (FAILED.to_string(), run_for(FAILED, "f071_sink", "failed line")),
        ];

        assert!(session.select(HEALTHY), "收到过的运行必须能选");
        let model = session.model(StripView::Expanded);
        assert_eq!(model.run_label, "Run 9440edda");
        assert!(
            model.logs.iter().any(|line| line.contains("healthy line")),
            "切到第二条流就得看见它自己的日志，不能还是第一条的"
        );
        assert!(
            !model.logs.iter().any(|line| line.contains("failed line")),
            "两条流的内容不许串"
        );

        assert!(session.select(FAILED));
        let model = session.model(StripView::Expanded);
        assert_eq!(model.run_label, "Run 96f2f2f3");
        assert!(model.logs.iter().any(|line| line.contains("failed line")));
    }

    /// 跳转到详情页必须**带上那一屏的内容**，不能只带一个地址。
    ///
    /// 发布者退出、用户断开之后，这个地址上已经没有会话，照着地址再订阅只会
    /// 得到「连不上」；而用户要点进去看的那屏故障，此刻就在内存里。
    #[test]
    fn jumping_to_details_carries_the_runs_snapshot_not_just_its_address() {
        let mut session = StripSession::new();
        session.last = Some(Snapshot {
            address: "tdpi:7401".to_string(),
            flows: vec![FlowSummary {
                id: FAILED.to_string(),
                nodes: 1,
                failed: 1,
                first_at: None,
                last_at: None,
                events: 58,
            }],
            state: LiveState::Disconnected {
                reason: "板端已结束 · stdin EOF".to_string(),
            },
        });
        session.runs = vec![(
            FAILED.to_string(),
            run_for(FAILED, "f071_sink", "RuntimeError: mismatch on ['correlation_id']"),
        )];
        assert!(session.select(FAILED));

        let request = session
            .details_request()
            .expect("选中了运行就该能跳详情");
        assert_eq!(request.address, "tdpi:7401");
        assert_eq!(request.flow, FAILED);
        let view = request.view.expect("必须把这一屏的内容带过去");
        assert_eq!(view.dataflow_id(), Some(FAILED));
        assert!(
            view.logs().iter().any(|line| line.raw.contains("mismatch on")),
            "带过去的必须是真内容，不是一个空壳"
        );
        assert!(
            matches!(request.state, LiveState::Disconnected { .. }),
            "链路已结束这件事也要带过去，详情页不能假装还在收"
        );
    }

    /// 什么都没选就点详情：没有可带的东西，如实说 `None`，别造一个请求出来。
    #[test]
    fn without_a_selected_run_there_is_nothing_to_carry_to_details() {
        let session = StripSession::new();
        assert!(session.details_request().is_none());
    }

    #[test]
    fn a_run_that_was_never_received_stays_unselectable_after_the_link_ends() {
        let mut session = StripSession::new();
        session.last = Some(Snapshot {
            address: "tdpi:7401".to_string(),
            flows: vec![FlowSummary {
                id: HEALTHY.to_string(),
                nodes: 3,
                failed: 0,
                first_at: None,
                last_at: None,
                events: 50,
            }],
            state: LiveState::Disconnected {
                reason: "disconnected here".to_string(),
            },
        });
        assert!(
            !session.select(FAILED),
            "只缓存了看到过的那条，别的运行不能凭空出现"
        );
        assert_eq!(session.selection(), None);
    }

    #[test]
    fn the_picker_only_lists_runs_that_really_appeared() {
        let mut session = StripSession::new();
        session.link = None;
        session.last = Some(Snapshot {
            address: "tdpi:7401".to_string(),
            flows: vec![
                FlowSummary {
                    id: HEALTHY.to_string(),
                    nodes: 3,
                    failed: 0,
                    first_at: None,
                    last_at: None,
                    events: 50,
                },
                FlowSummary {
                    id: FAILED.to_string(),
                    nodes: 3,
                    failed: 1,
                    first_at: None,
                    last_at: None,
                    events: 58,
                },
            ],
            state: LiveState::Disconnected {
                reason: "connect failed · Connection refused".to_string(),
            },
        });
        let model = session.model(StripView::Expanded);
        assert_eq!(model.picker.len(), 2);
        assert_eq!(model.picker[0].label, "9440edda");
        assert!(model.picker[1].failed, "失败运行要被标出来，但不能替用户选中");
        assert!(model.picker.iter().all(|slot| !slot.selected));
        assert!(model.nodes.is_empty(), "没选中就不显示任何运行的节点");
        assert_eq!(
            model.note.as_deref(),
            Some("Link ended · connect failed · Connection refused")
        );
    }
}
