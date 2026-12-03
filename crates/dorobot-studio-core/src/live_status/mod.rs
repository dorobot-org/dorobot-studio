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
//! 1. **同一地址只有一条 TCP**。注册表按规范化后的 `host:port` 建 [`Feed`]，
//!    每个观察者拿一个 [`Subscription`]，最后一个观察者离开时才断开。
//! 2. **不串流**。中继是广播：一条连接上传来的记录可能同时属于好几条
//!    `dataflow_id`。每个 flow 单独一个 [`LiveRun`]，事件只喂给它的 flow；
//!    界面只能渲染用户明确选中的那条，选中的 flow 消失时显示「未关联」，
//!    绝不改拿另一条 flow 的数据顶上。
//! 3. **只读**。这一层只读 socket，没有任何回写入口，也没有凭据；协议
//!    `dorobot-live-status/1` 本身只有板 → PC 一个方向。
//!
//! 数据层见 [`run`]，连接与选择的持有见 [`session`]，界面文字见 [`strip`]。

pub mod hub;
pub mod model;
pub mod run;
pub mod session;
pub mod strip;

pub use hub::{open_addresses, subscribe, watch, Feed, FlowSummary, Subscription, Watcher};
pub use model::{LogLine, MAX_LOG_LINES};
pub use run::{
    classify, Address, Envelope, Incoming, LiveEvent, LiveHealth, LiveLink, LiveNode, LiveRun,
    LiveState, CONNECT_TIMEOUT, DEFAULT_PORT, HEARTBEAT_EVERY, PROTOCOL, STALL_AFTER,
};
pub use session::{clear_details, details_pending, request_details, take_details, StripSession};
pub use strip::{StripInputs, StripModel, StripView, MAX_PICKER_SLOTS, MAX_STRIP_LOGS};
