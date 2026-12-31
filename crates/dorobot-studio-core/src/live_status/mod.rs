//! 板端实时节点状态：一条链路，多个观察者。
//!
//! # 为什么在 core 里
//!
//! D-089 定的界面是**宿主级**的一个可折叠底部面板：遥操、数采、SLAM 等页面
//! 切来切去，面板本身、连接、以及用户选的运行都必须原地保留。要做到这件事，
//! 连接不能住在某个插件的面板对象里（插件面板随页面出现/隐藏，各持一条即多
//! 条）；它必须住在一次进程运行里，被所有页面共用。因此这一层放在
//! `dorobot-studio-core`，而不是任何一个插件。
//!
//! # 三条不许含糊的规则
//!
//! 1. **同一地址只有一条会话**。注册表按规范化后的 `host:port` 建 [`Feed`]，
//!    每个观察者拿一个 [`Subscription`]，最后一个观察者离开时才关闭。
//! 2. **不串流**。板端发布的是广播：同一批消息里同时有好几条 `dataflow_id`。
//!    每个 flow 单独一个 [`LiveRun`]，事件只喂给它的 flow；界面只能渲染用户
//!    明确选中的那条，选中的 flow 消失时显示「未关联」，绝不改拿另一条 flow
//!    的数据顶上。
//! 3. **只读**。传输是 Zenoh 订阅（[`zen`]），PC 不发布、不带凭据，唯一的请求
//!    是查一次板端快照，它不改变板上任何状态。
//!
//! 数据层见 [`run`]，传输见 [`zen`]，连接与选择的持有见 [`session`]，界面文字见
//! [`strip`]。

pub mod diagnostics_history;
pub mod hub;
pub mod model;
pub mod run;
pub mod session;
pub mod strip;
pub mod zen;

pub use diagnostics_history::{
    history_key, metrics_key, query_diagnostics_history, subscribe_four_layer_metrics,
    DiagnosticsHistoryQuery, DiagnosticsHistoryReply, DriverLayerMetrics, FourLayerMetrics,
    FourLayers, HardwareLayerMetrics, MetricsSubscription, MiddlewareLayerMetrics, NpuMetrics,
    TaskLayerMetrics,
};
pub use hub::{open_addresses, subscribe, watch, Feed, FlowSummary, Subscription, Watcher};
pub use model::{LogLine, MAX_LOG_LINES};
pub use run::{
    classify, parse_authoritative_health, parse_snapshot, Address, Envelope, Incoming, LiveEvent,
    LiveHealth, LiveNode, LiveRun, LiveState, SeedNode, SeedRun, SnapshotSeed, CONNECT_TIMEOUT,
    DEFAULT_PORT, PROTOCOL, STALL_AFTER,
};
pub use session::{
    clear_details, details_pending, request_details, take_details, DetailsRequest, StripSession,
};
pub use strip::{StripInputs, StripModel, StripView, MAX_PICKER_SLOTS, MAX_STRIP_LOGS};
pub use zen::{open as open_zen, Arrival, BoardState, Link as ZenLink, Opened as ZenOpened, APP};
