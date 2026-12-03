//! 实时订阅的驱动者与渲染者。
//!
//! 为什么需要一个 Rust widget：宿主 `dorobot-flex` 的播放定时器只对少数面板
//! 分支调用 `sync_plugins`，其余面板的 `PluginPanel::sync` 只在用户操作或换屏时
//! 被调用，也就是**面板自己不会被周期驱动**。想持续读 socket，就必须像
//! `slam_nav_console::drive::DrivePad` 那样持有一个 `Timer`，在
//! `Widget::handle_event` 里收自己的 `Event::Timer`。
//!
//! # 为什么读和画必须分开
//!
//! 第一版把「读 socket」和「写标签」都放在定时器回调里，实测的后果是：TCP 连上、
//! 数据也收到了（`ss` 显示 Recv-Q=0），但面板一直停在上一次的 `OFFLINE`，
//! 一条字都没更新。
//!
//! 原因是 Makepad 的事件分发正走在父 `View` 的 `handle_event` 里，此时根节点
//! 仍被借用；widget 回调里再用根 `WidgetRef` 去查 `ids!(badge)` 等子控件，拿到
//! 的是空引用，`set_text` 全部落空，而且不会报错。
//!
//! 所以这里分成两半：
//!
//! * [`LivePump::poll`]（定时器回调，**只读不画**）：读 socket、推进存活判定，
//!   只在内容版本变化时置 `dirty`。
//! * [`LivePump::paint`]（由面板在 `PluginPanel::sync` 里调用）：写标签、写记录。
//!   `sync` 与离线导入走的是同一条已验证可用的路径，不在任何控件遍历中间。
//!
//! 宿主侧配合：`dorobot-flex` 的播放定时器把 `node_status` 列入周期 sync 的
//! 面板，这样 `paint` 每帧都会有机会执行（内部按版本号跳过多余重绘）。

use crate::live::{LiveLink, LiveRun};
use crate::record::ExportRecord;
use crate::report;
use dorobot_studio_plugin::*;
use std::time::Instant;

/// 读 socket 的间隔。0.2s 足够让失败现场在四分之一秒内出现，又不会在 60fps
/// 下反复做无谓的 syscall。
const POLL_EVERY: f64 = 0.2;

#[derive(Script, ScriptHook, Widget)]
pub struct LivePump {
    #[deref]
    view: View,
    #[rust]
    run: LiveRun,
    #[rust]
    link: Option<LiveLink>,
    #[rust]
    timer: Timer,
    /// 日志筛选：`None` 表示全部节点。
    #[rust]
    filter: Option<String>,
    /// 最近一次的记录快照，供「Next node」在实时与离线之间复用。
    #[rust]
    record: Option<ExportRecord>,
    /// 已经画过的内容版本；用来避免每帧无谓重排文字。
    #[rust]
    rendered: u64,
    /// 读到了新内容但还没画。`poll` 置位，`paint` 清除。
    #[rust]
    dirty: bool,
    /// 用户是否亲自选过日志筛选（Next node / All nodes）。
    ///
    /// 没选过时筛选取「当前失败节点」，而且**每次渲染都重算**：板上先到的是
    /// echo 的正常行，故障 sink 往往晚到几十毫秒，若在第一次渲染就锁死节点，
    /// 之后真正的失败就永远被过滤掉了。
    #[rust]
    explicit: bool,
    /// 连接层面的错误（地址写错、连不上）。与 `run` 的提示分开保存，
    /// 这样重连失败不会被后续心跳冲掉。
    #[rust]
    error: Option<String>,
}

impl LivePump {
    /// 启动读 socket 的定时器。可重复调用。
    pub fn attach(&mut self, cx: &mut Cx) {
        if self.timer.is_empty() {
            self.timer = cx.start_interval(POLL_EVERY);
        }
    }

    /// 实时视图是否接管了面板。`Disconnected` 也算：断线后仍要显示断线前的
    /// 内容，只是标成不实时，不能悄悄退回离线空态。
    pub fn is_active(&self) -> bool {
        self.run.is_active()
    }

    /// 是否有还没画出来的更新。
    pub fn wants_paint(&self) -> bool {
        self.dirty
    }

    /// 显式连接。地址必须由用户给出——没有任何自动发现，也没有默认真板。
    ///
    /// 只改状态，不碰控件：调用方随后调 [`Self::paint`]。
    pub fn connect(&mut self, address: &str) {
        let address = address.trim().to_string();
        if address.is_empty() {
            self.error =
                Some("Live connect · type the board address first, e.g. tdpi:7401".into());
            self.dirty = true;
            return;
        }
        // 换流前清空：上一次的故障不能冒充这一条流的内容。
        self.link = None;
        self.record = None;
        self.filter = None;
        self.rendered = 0;
        self.explicit = false;
        self.error = None;
        self.run.begin(&address, Instant::now());
        match LiveLink::connect(&address) {
            Ok(link) => self.link = Some(link),
            Err(error) => {
                let reason = format!("connect failed: {error}");
                self.error = Some(format!("Live connect failed · {error}"));
                self.run.disconnect(reason);
            }
        }
        self.dirty = true;
    }

    /// 用户主动断开。内容保留，状态改成断开。
    pub fn disconnect(&mut self) {
        self.link = None;
        if self.run.is_active() {
            self.run.disconnect("disconnected by user");
            self.dirty = true;
        }
    }

    /// 交还给离线导入：清空实时事实，本 widget 不再占用结果区。
    ///
    /// 与 [`Self::disconnect`] 的区别只在语义上：断开是「链路没了但内容还算数」，
    /// 清空是「用户改看离线记录了」，后者不应留下上一次的故障卡片。
    pub fn shutdown(&mut self) {
        self.link = None;
        self.run.clear();
        self.record = None;
        self.filter = None;
        self.explicit = false;
        self.error = None;
        self.rendered = 0;
        self.dirty = false;
    }

    /// 「Next node」：在实时记录里轮换筛选。
    ///
    /// 这是用户的显式选择，此后不再自动跟随失败节点。
    pub fn cycle_filter(&mut self) {
        self.explicit = true;
        let names = self
            .record
            .as_ref()
            .map(|record| record.node_names())
            .unwrap_or_default();
        if names.is_empty() {
            self.filter = None;
        } else {
            self.filter = match self
                .filter
                .as_ref()
                .and_then(|current| names.iter().position(|name| name == current))
            {
                Some(index) => names.get((index + 1) % names.len()).cloned(),
                None => names.first().cloned(),
            };
        }
        self.dirty = true;
    }

    /// 「All nodes」：去掉筛选。同样是显式选择。
    pub fn all_nodes(&mut self) {
        self.explicit = true;
        self.filter = None;
        self.dirty = true;
    }

    /// 定时器回调：读一次 socket 并推进存活判定。**不碰任何控件。**
    fn poll(&mut self) {
        let now = Instant::now();
        if let Some(link) = self.link.as_mut() {
            match link.read_into(&mut self.run, now) {
                Ok(_) => {}
                Err(error) => {
                    // TCP 关闭 / 读错误：保留已收到的内容，明确标成不实时。
                    self.run.disconnect(error.to_string());
                    self.link = None;
                }
            }
        }
        // 即使没有数据也要 tick：静默超过阈值必须降级，不能继续宣称实时。
        self.run.tick(now);
        if self.run.generation() != self.rendered {
            self.dirty = true;
        }
    }

    /// 把当前状态画到面板上。**必须在控件遍历之外调用**（面板 `sync` 里），
    /// 否则子控件会被父节点占用而导致写入静默失败。
    pub fn paint(&mut self, cx: &mut Cx, page: &WidgetRef) {
        self.attach(cx);
        self.dirty = false;
        self.rendered = self.run.generation();

        page.label(cx, ids!(badge))
            .set_text(cx, report::live_badge(&self.run));
        page.label(cx, ids!(source))
            .set_text(cx, &report::live_source_line(&self.run));
        page.label(cx, ids!(detail))
            .set_text(cx, &report::live_detail_line(&self.run));
        page.label(cx, ids!(caption_state))
            .set_text(cx, &report::live_state_line(&self.run));

        let mut notice = report::live_notice_text(&self.run);
        if let Some(error) = self.error.as_deref() {
            if !notice.is_empty() {
                notice.push('\n');
            }
            notice.push_str(error);
        }
        let has_notice = !notice.is_empty();
        page.label(cx, ids!(notice)).set_text(cx, &notice);
        page.widget(cx, ids!(notice)).set_visible(cx, has_notice);

        if !self.run.has_data() {
            crate::clear_body(cx, page);
            return;
        }

        let record = self.run.snapshot();
        if !self.explicit {
            // 没有用户选择时一直跟随故障节点：第一次渲染可能只有 echo 的正常
            // 行，等到 daemon 报 sink 退出后，这里会自己跳到 f071_sink，日志区
            // 随即显示它的 mismatch。用户点过 Next/All nodes 之后 `explicit`
            // 为真，就不再擅自改变他的选择。
            self.filter = record
                .failed_nodes()
                .next()
                .map(|row| row.node.clone())
                .or_else(|| record.nodes.first().map(|row| row.node.clone()));
        }
        self.record = Some(record);
        if let Some(record) = self.record.as_ref() {
            crate::render_record(cx, page, record, self.filter.as_deref());
        }
    }
}

impl Widget for LivePump {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        self.view.handle_event(cx, event, scope);
        if self.timer.is_event(event).is_some() {
            self.poll();
            // 读到了新东西就要求重绘；标签由面板 `sync` → `paint` 写，这里
            // 只触发宿主再给一帧。
            if self.dirty {
                self.view.redraw(cx);
            }
        }
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        if self.timer.is_empty() {
            self.timer = cx.start_interval(POLL_EVERY);
        }
        self.view.draw_walk(cx, scope, walk)
    }
}
