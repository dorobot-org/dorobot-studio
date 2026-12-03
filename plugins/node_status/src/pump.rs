//! 实时订阅的驱动者。
//!
//! 为什么需要一个 Rust widget：宿主 `dorobot-flex` 的播放定时器只对少数
//! 插件分支调用 `sync_plugins`（`nexus_*` 与 `hardware_live_mirror`），
//! 其它面板的 `PluginPanel::sync` 只在用户操作或换屏时才被调用。也就是说
//! **面板自己不会被周期驱动**——想持续读 socket，就必须像
//! `slam_nav_console::drive::DrivePad` 那样持有一个 `Timer`，在
//! `Widget::handle_event` 里收自己的 `Event::Timer`。
//!
//! 分工：本 widget 持有 `LiveRun` + `LiveLink`（唯一所有者），面板只通过
//! `borrow_mut::<LivePump>()` 转发按钮动作；渲染写在同一个 widget 里，因为
//! 定时器回调发生在 `handle_event` 中，此时面板的 `sync` 根本不会被调用。
//! 面板的 `render` 检测到实时视图激活时直接让位，避免两边互相覆盖文字。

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
    /// 整个面板的根，用来写别的控件。由面板在 `sync` 时挂上（`create` 阶段
    /// 没有 `Cx`，只能等到第一次 `sync`）。
    #[rust]
    page: Option<WidgetRef>,
    #[rust]
    run: LiveRun,
    #[rust]
    link: Option<LiveLink>,
    #[rust]
    timer: Option<Timer>,
    /// 日志筛选：`None` 表示全部节点。
    #[rust]
    filter: Option<String>,
    /// 最近一次的记录快照，供「Next node」在离线与实时之间复用。
    #[rust]
    record: Option<ExportRecord>,
    /// 已经渲染过的内容版本；用来避免每 0.2s 无谓重排文字。
    #[rust]
    rendered: u64,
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
    /// 挂上面板根并启动定时器。可重复调用。
    pub fn attach(&mut self, cx: &mut Cx, page: WidgetRef) {
        if self.page.is_none() {
            self.page = Some(page);
        }
        if self.timer.is_none() {
            self.timer = Some(cx.start_interval(POLL_EVERY));
        }
    }

    /// 实时视图是否接管了面板。`Disconnected` 也算：断线后仍要显示断线前的
    /// 内容，只是标成不实时，不能悄悄退回离线空态。
    pub fn is_active(&self) -> bool {
        self.run.is_active()
    }

    /// 显式连接。地址必须由用户给出——没有任何自动发现或默认真板。
    pub fn connect(&mut self, cx: &mut Cx, address: &str) {
        let address = address.trim().to_string();
        if address.is_empty() {
            self.error =
                Some("Live connect · type the board address first, e.g. tdpi:7401".into());
            self.render(cx);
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
        self.render(cx);
    }

    /// 交还给离线导入：清空实时事实，本 widget 不再占用结果区。
    ///
    /// 与 [`Self::disconnect`] 的区别只在语义上：断开是「链路没了但内容还算
    /// 数」，清空是「用户改看离线记录了」，后者不应留下上一次的故障卡片。
    pub fn shutdown(&mut self, _cx: &mut Cx) {
        self.link = None;
        self.run.clear();
        self.record = None;
        self.filter = None;
        self.explicit = false;
        self.error = None;
        self.rendered = 0;
    }

    /// 用户主动断开。内容保留，状态改成断开。
    pub fn disconnect(&mut self, cx: &mut Cx) {
        self.link = None;
        if self.run.is_active() {
            self.run.disconnect("disconnected by user");
            self.render(cx);
        }
    }

    /// 「Next node」：在实时记录里轮换筛选。
    ///
    /// 这是用户的显式选择，此后不再自动跟随失败节点。
    pub fn cycle_filter(&mut self, cx: &mut Cx) {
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
        self.render(cx);
    }

    /// 「All nodes」：去掉筛选。同样是显式选择。
    pub fn all_nodes(&mut self, cx: &mut Cx) {
        self.explicit = true;
        self.filter = None;
        self.render(cx);
    }

    /// 定时器回调：读一次 socket，再按内容版本决定是否重绘。
    fn poll(&mut self, cx: &mut Cx) {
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
            self.render(cx);
        }
    }

    fn render(&mut self, cx: &mut Cx) {
        let Some(page) = self.page.clone() else {
            return;
        };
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
            crate::clear_body(cx, &page);
            return;
        }

        let record = self.run.snapshot();
        if !self.explicit {
            // 没有用户选择时一直跟随故障节点：第一次渲染可能只有 echo 的
            // 正常行，等到 daemon 报 sink 退出后，这里会自己跳到 f071_sink，
            // 日志区随即显示它的 mismatch。用户点过 Next/All nodes 之后
            // `explicit` 为真，就不再擅自改变他的选择。
            self.filter = record
                .failed_nodes()
                .next()
                .map(|row| row.node.clone())
                .or_else(|| record.nodes.first().map(|row| row.node.clone()));
        }
        self.record = Some(record);
        if let Some(record) = self.record.as_ref() {
            crate::render_record(cx, &page, record, self.filter.as_deref());
        }
    }
}

impl Widget for LivePump {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        if self
            .timer
            .as_ref()
            .is_some_and(|timer| timer.is_event(event).is_some())
        {
            self.poll(cx);
        }
        cx.extend_actions(actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        if self.timer.is_none() {
            self.timer = Some(cx.start_interval(POLL_EVERY));
        }
        self.view.draw_walk(cx, scope, walk)
    }
}
