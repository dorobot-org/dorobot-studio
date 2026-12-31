//! 节点状态与日志面板：两条数据来源，互不冒充。
//!
//! 1. **离线导入**：读用户选定的 `dorobot status --export` 目录。来源行写出
//!    目录与采集时间，徽标写 `OFFLINE`，绝不会被当成实时状态。
//! 2. **实时订阅**：用户在面板里输入板端地址（`[robot@]host[:port]`，默认 7447）
//!    并点 Connect，由 [`live_status`] 走 Zenoh 订阅读 `dviz/<robot>/f072/…`。
//!    连接与订阅状态直接放在本面板的字段里（它是长期存在的对象），由 `sync`
//!    先 `drive_live` 取回已到达的消息、再 `render_live` 写字。
//!
//!    这样安排是被真实故障逼出来的：宿主的播放定时器只对少数面板调用
//!    `sync`，本面板不在其中；而 widget 自己的事件回调正处在控件遍历中间，
//!    那时写子控件会静默失败——连接已建立、数据已收到，界面却一直停在
//!    OFFLINE，且没有任何报错。所以：读只发生在 `sync` 里，写走**与离线导入
//!    完全相同的那条根标签路径**，面板用 `wants_frame` 向宿主申请这次 `sync`。
//!    没有额外的子 widget，也没有第二个绘制入口。
//!
//!    只有真正在收数据时徽标才写 `LIVE`，停滞与断开各有明确文字。
//!
//! 记录格式见 [`record`]；界面文字由 [`report`] 派生，便于在没有窗口的
//! 单元测试里核对「失败的节点和它的日志确实可见」。

pub mod record;
pub mod report;

use dorobot_studio_core::api::Backend;
use dorobot_studio_core::i18n::Language;
use dorobot_studio_core::ui::frame::{self, apply_light, Themed};
use dorobot_studio_plugin::*;
use record::{ExportRecord, LoadError};
use dorobot_studio_core::live_status::{self, LiveRun, LiveState, Subscription};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// 读 socket 的最小间隔。
///
/// `sync` 由宿主每帧驱动，但 TCP 读不需要 60 Hz：5 次/秒足够让故障现场在半秒
/// 内出现，也不会把每帧都变成 syscall。
const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(200);

pub struct NodeStatusPlugin;

const PANELS: &[PanelDescriptor] = &[PanelDescriptor {
    id: "node_status",
    title: "Node status & logs",
    legacy_screen: None,
}];

impl StudioPlugin for NodeStatusPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.node_status",
            title: "Node status",
            api_version: API_VERSION,
            panels: PANELS,
        }
    }
    /// D-091：日常入口是宿主底部状态条（D-089），侧栏不再重复一条。
    /// 插件本身照旧注册——底部「详情」要能创建这个面板，缓存详情与离线
    /// 历史导入都在里面。
    fn show_in_toolbox(&self) -> bool {
        false
    }
    fn register(&self, vm: &mut ScriptVm) {
        script_mod(vm);
    }
    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        match panel {
            "node_status" => {
                let value = NodeStatusPanel::template(vm);
                Ok(Box::new(NodeStatusPanel {
                    root: WidgetRef::script_from_value(vm, value),
                    record: None,
                    error: None,
                    filter: None,
                    last_dir: None,
                    awaiting_pick: false,
                    theme: None,
                    live_run: LiveRun::new(),
                    live_sub: None,
                    live_filter: None,
                    live_explicit: false,
                    live_pinned: false,
                    live_error: None,
                    live_polled: None,
                    live_drawn: 0,
                    live_reported: String::new(),
                    live_flow: None,
                    live_failures: Vec::new(),
                    pending_live_addr: None,
                    language: Language::Chinese,
                    lang_applied: None,
                }))
            }
            _ => Err(format!("未知节点状态面板：{panel}")),
        }
    }
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    // 本面板自带一套成对的明暗配色，不依赖宿主的 `mod.theme.*`：
    // 背景与文字用同一组常量、同一个 `light` 实例取值，因此任何时候都能配对。
    // 深色：底 #x141416 / 卡 #x1E1E22 / 主文 #xF2F2F5 / 副文 #xB0B0B8
    // 浅色：底 #xF2F2F7 / 卡 #xFFFFFF / 主文 #x1C1C1E / 副文 #x5B5B63
    let Mono = Label{width:Fill max_lines:0
        draw_text +:{
            light: instance(0.0)
            text_style:mod.widgets.nx.T_MONO{}
            get_color: fn(){ return mix(#xF2F2F5, #x1C1C1E, self.light) }
        }}
    let Caption = Label{width:Fill max_lines:0
        draw_text +:{
            light: instance(0.0)
            text_style:mod.widgets.ux.TEXT_META{}
            get_color: fn(){ return mix(#xB0B0B8, #x5B5B63, self.light) }
        }}
    let Heading = Label{width:Fit text:""
        draw_text +:{
            light: instance(0.0)
            text_style:mod.widgets.ux.TEXT_TITLE{}
            get_color: fn(){ return mix(#xF2F2F5, #x1C1C1E, self.light) }
        }}
    // 卡片自带底色和描边，与上面的文字常量成对。
    let Group = View{width:Fill height:Fit padding:10.0 spacing:6.0 flow:Down show_bg:true
        draw_bg +:{
            light: instance(0.0)
            pixel: fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 6.0)
                sdf.fill_keep(mix(#x1E1E22, #xFFFFFF, self.light))
                sdf.stroke(mix(#x34343A, #xD8D8DE, self.light), 1.0)
                return sdf.result
            }
        }}

    mod.widgets.NodeStatusPage = View{width:Fill height:Fill flow:Down padding:16.0 spacing:10.0 show_bg:true
        draw_bg +:{
            light: instance(0.0)
            pixel: fn(){
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.rect(0.0, 0.0, self.rect_size.x, self.rect_size.y)
                sdf.fill(mix(#x141416, #xF2F2F7, self.light))
                return sdf.result
            }
        }
        top := View{width:Fill height:Fit flow:Right spacing:8.0 align:Align{y:0.5}
            page_title := Heading{text:"Node status & logs"}
            badge := Label{width:Fit text:""
                draw_text +:{
                    light: instance(0.0)
                    text_style:mod.widgets.ux.TEXT_CHIP{}
                    get_color: fn(){ return mix(#xB0B0B8, #x5B5B63, self.light) }
                }}
            spacer_fill := View{width:16.0 height:1.0}
            path_input := TextInput{width:Fill height:32 empty_text:"Export folder (meta.json)"}
            load_path := mod.widgets.ux.ToolButton{text:"Load folder"}
            browse := mod.widgets.ux.ToolButton{text:"Choose folder…"}
            reload := mod.widgets.ux.ToolButton{text:"Reload"}
        }
        // 实时订阅：地址必须由用户填，没有自动发现，也没有默认板。
        live_row := View{width:Fill height:Fit flow:Right spacing:8.0 align:Align{y:0.5}
            live_addr := TextInput{width:Fill height:32 empty_text:"Board address · [robot@]host[:port] (e.g. tdpi@192.168.1.100)"}
            live_connect := mod.widgets.ux.ToolButton{text:"Connect"}
            live_stop := mod.widgets.ux.ToolButton{text:"Disconnect"}
        }
        live_state := Caption{}
        source := Caption{}
        detail := Caption{}
        caption_state := Caption{}
        notice := Caption{}
        body := ScrollYView{width:Fill height:Fill flow:Down spacing:10.0
            failure_card := Group{
                failure_title := Heading{text:"Failed nodes"}
                failure := Mono{}
            }
            nodes_card := Group{
                nodes_title := Heading{text:"Nodes"}
                nodes := Mono{}
            }
            logs_card := Group{
                logs_head := View{width:Fill height:Fit flow:Right spacing:8.0 align:Align{y:0.5}
                    logs_title := Heading{text:"Logs"}
                    next_node := mod.widgets.ux.ToolButton{text:"Next node"}
                    all_nodes := mod.widgets.ux.ToolButton{text:"All nodes"}
                }
                logs := Mono{}
            }
        }
    }
}

/// 面板状态。记录本身只读，切换或刷新时整体替换，绝不留旧结果。
struct NodeStatusPanel {
    root: WidgetRef,
    record: Option<ExportRecord>,
    /// 最近一次导入失败的原因，显示在来源行下方。
    error: Option<String>,
    /// 日志筛选：`None` 表示全部节点。
    filter: Option<String>,
    /// 上一次真正尝试读取的目录。Reload 只认它，不认输入框里后来敲的字：
    /// 否则加载 A 失败后再点 Reload，会悄悄改成加载输入框里的 B。
    last_dir: Option<PathBuf>,
    /// 我们自己打开的文件夹对话框尚未返回；避免把宿主的对话框结果当成本面板的。
    awaiting_pick: bool,
    /// 上一次下发的明暗值及样式代次；切换外观或重载样式后重新推送。
    theme: Option<(f64, u64)>,

    // ---- 实时订阅 ----
    //
    // 状态直接放在面板里，不放进子 widget：面板是长期存在的对象，`sync` 由
    // 宿主定时器驱动，渲染走与离线导入完全相同的根标签路径。子 widget 方案
    // 的失败方式是静默的——路径查不到就什么都不画，而且不报错。
    /// 实时流的事实与判定。
    live_run: LiveRun,
    /// 到板端的共享订阅。同一地址若宿主底部状态条也连着，这里拿到的是
    /// **同一条 TCP** 的另一个观察者，不会多开连接。
    live_sub: Option<Subscription>,
    /// 实时视图的日志筛选（与离线导入的 `filter` 分开，切换来源不串）。
    live_filter: Option<String>,
    /// 用户是否亲自选过实时筛选；没选过就一直跟随失败节点。
    live_explicit: bool,
    /// 看哪条运行是否由**别人**（宿主底部状态条）点名；点名后不再跟随「第一条」，
    /// 也不许日志进度把它改回去。
    live_pinned: bool,
    /// 连接层面的错误（地址为空、连不上）。
    live_error: Option<String>,
    /// 上次读 socket 的时刻；用来把宿主每帧的 `sync` 限频到 5 次/秒。
    live_polled: Option<Instant>,
    /// 已经画到界面上的内容版本。
    live_drawn: u64,
    /// 上一次记录过的状态文字；状态变化时才写日志。
    live_reported: String,
    /// 已经记录过的 flow；第一次拿到时写一条日志。
    live_flow: Option<String>,
    /// 已经记录过失败的节点，避免每帧重复写日志。
    live_failures: Vec<String>,
    /// 从底部状态条跳入详情页时待回填到 `live_addr` 输入框的地址（只填一次）。
    pending_live_addr: Option<String>,
    /// 宿主当前语言，由 `sync` 注入。
    language: Language,
    /// 上次同步静态按钮/占位符文案时的语言，避免每帧重复改写。
    lang_applied: Option<Language>,
}

impl NodeStatusPanel {
    fn template(vm: &mut ScriptVm) -> ScriptValue {
        script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* NodeStatusPage{} })
    }

    fn load(&mut self, dir: &Path) {
        // 换源/损坏目录时先清空，避免旧节点的状态被误读成新目录的内容。
        self.record = None;
        self.error = None;
        self.filter = None;
        if !dir.as_os_str().is_empty() {
            self.last_dir = Some(dir.to_path_buf());
        }
        match record::load(dir) {
            Ok(record) => {
                // 默认聚焦第一个失败节点：故障样本打开即可看见原因。
                self.filter = record
                    .failed_nodes()
                    .next()
                    .map(|row| row.node.clone())
                    .or_else(|| record.nodes.first().map(|row| row.node.clone()));
                self.record = Some(record);
            }
            Err(error) => self.error = Some(describe(&error)),
        }
    }

    /// 重新读取上一次尝试过的目录。目录里同一个节点还在时保留当前筛选，
    /// 这样重导出前后对比同一个节点的日志不会被跳走。
    fn reload(&mut self) {
        let Some(dir) = self.last_dir.clone() else {
            self.record = None;
            self.filter = None;
            self.error = Some(
                "Import failed · no folder loaded yet · type a folder or use Choose folder… first."
                    .into(),
            );
            return;
        };
        // 「没有记录」与「有记录但用户选了 All nodes」都要区分：前者是首次
        // 加载或上次失败，按默认聚焦失败节点；后者是用户的显式选择，刷新后
        // 不能跳回某个节点。
        let had_record = self.record.is_some();
        let keep = self.filter.clone();
        self.load(&dir);
        if let Some(next) = filter_after_reload(had_record, keep, self.record.as_ref()) {
            self.filter = next;
        }
    }

    /// 把宿主当前的明暗值下发到本面板的每一处配色。
    ///
    /// 面板自绘底色，因此必须自己接收主题：`draw_bg` 与 `draw_text` 读同一个
    /// `light` 实例，才不会出现「深字叠黑底」。样式重载也要重新推送。
    fn sync_theme(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        let style = (light, cx.reload_generation);
        if self.theme == Some(style) {
            return;
        }
        self.theme = Some(style);
        let mut root = self.root.clone();
        script_apply_eval!(cx, root, { draw_bg +: { light: #(light) } });
        let items: &[(&[LiveId], Themed)] = &[
            (ids!(failure_card), Themed::Bg),
            (ids!(nodes_card), Themed::Bg),
            (ids!(logs_card), Themed::Bg),
            (ids!(failure_title), Themed::Text),
            (ids!(page_title), Themed::Text),
            (ids!(nodes_title), Themed::Text),
            (ids!(logs_title), Themed::Text),
            (ids!(failure), Themed::Text),
            (ids!(nodes), Themed::Text),
            (ids!(logs), Themed::Text),
            (ids!(source), Themed::Text),
            (ids!(detail), Themed::Text),
            (ids!(caption_state), Themed::Text),
            (ids!(notice), Themed::Text),
            (ids!(badge), Themed::Text),
            // 按钮沿用宿主 `NxBtn` 的 `light` 实例（draw_bg 与 draw_text 各一份）。
            (ids!(load_path), Themed::Both),
            (ids!(browse), Themed::Both),
            (ids!(reload), Themed::Both),
            (ids!(next_node), Themed::Both),
            (ids!(all_nodes), Themed::Both),
            (ids!(live_state), Themed::Text),
            (ids!(live_connect), Themed::Both),
            (ids!(live_stop), Themed::Both),
        ];
        apply_light(cx, &self.root, items, light);
    }

    fn sync_language(&mut self, cx: &mut Cx) {
        if self.lang_applied == Some(self.language) {
            return;
        }
        self.lang_applied = Some(self.language);
        let zh = self.language == Language::Chinese;
        self.root
            .label(cx, ids!(page_title))
            .set_text(cx, if zh { "节点状态与日志" } else { "Node status & logs" });
        self.root.text_input(cx, ids!(path_input)).set_empty_text(
            cx,
            if zh {
                "导出目录（含 meta.json）"
            } else {
                "Export folder (meta.json)"
            }
            .to_string(),
        );
        self.root
            .button(cx, ids!(load_path))
            .set_text(cx, if zh { "加载目录" } else { "Load folder" });
        self.root
            .button(cx, ids!(browse))
            .set_text(cx, if zh { "选择目录…" } else { "Choose folder…" });
        self.root
            .button(cx, ids!(reload))
            .set_text(cx, if zh { "刷新" } else { "Reload" });
        self.root.text_input(cx, ids!(live_addr)).set_empty_text(
            cx,
            if zh {
                "板卡地址 · [robot@]host[:port]（例如 tdpi@192.168.1.100）"
            } else {
                "Board address · [robot@]host[:port] (e.g. tdpi@192.168.1.100)"
            }
            .to_string(),
        );
        self.root
            .button(cx, ids!(live_connect))
            .set_text(cx, if zh { "连接" } else { "Connect" });
        self.root
            .button(cx, ids!(live_stop))
            .set_text(cx, if zh { "断开连接" } else { "Disconnect" });
        self.root
            .label(cx, ids!(failure_title))
            .set_text(cx, if zh { "故障节点" } else { "Failed nodes" });
        self.root
            .button(cx, ids!(next_node))
            .set_text(cx, if zh { "切换节点" } else { "Next node" });
        self.root
            .button(cx, ids!(all_nodes))
            .set_text(cx, if zh { "全部节点" } else { "All nodes" });
    }

    fn cycle_filter(&mut self) {
        let Some(record) = &self.record else { return };
        if record.nodes.is_empty() {
            self.filter = None;
            return;
        }
        let names = record.node_names();
        self.filter = match self.filter.as_ref().and_then(|current| {
            names.iter().position(|name| name == current)
        }) {
            Some(index) => names.get((index + 1) % names.len()).cloned(),
            None => names.first().cloned(),
        };
    }

    /// 实时视图是否正占着结果区。断开也算：断线前的内容仍要留在屏幕上。
    fn live_owns_view(&self) -> bool {
        self.live_run.is_active()
    }

    /// 让出实时视图，交还给离线导入。
    ///
    /// 只在用户显式选择离线来源时调用：实时虽已断开，内容仍要留在屏幕上，
    /// 所以「断开」走 [`Self::disconnect_live`]，而不是这个。
    fn leave_live(&mut self) {
        self.live_sub = None;
        self.live_run.clear();
        self.live_filter = None;
        self.live_explicit = false;
        self.live_pinned = false;
        self.live_error = None;
        self.live_drawn = 0;
        self.live_reported.clear();
        self.live_flow = None;
        self.live_failures.clear();
        self.live_polled = None;
    }

    /// 显式连接板端。地址必须由用户给出——没有自动发现，也没有默认真板。
    fn connect_live(&mut self, address: &str) {
        let address = address.trim().to_owned();
        if address.is_empty() {
            self.live_error =
                Some(
                    "Live connect · type the board address first, e.g. tdpi@192.168.1.100"
                        .into(),
                );
            return;
        }
        // 换流前清空：上一次的故障不能冒充这一条流的内容。
        self.leave_live();
        self.live_run.begin(&address, Instant::now());
        match live_status::subscribe(&address) {
            Ok(sub) => {
                self.live_sub = Some(sub);
                ::log::info!("node_status live · connecting to {address}");
            }
            Err(error) => {
                // 只用地址，不记录任何凭据：地址本身就是用户输入的主机与端口。
                ::log::warn!("node_status live · connect failed · {address} · {error}");
                self.live_error = Some(format!("Live connect failed · {error}"));
                self.live_run.disconnect(format!("connect failed: {error}"));
            }
        }
        self.live_drawn = 0;
    }

    /// 用户主动断开。内容保留，状态改成断开。
    ///
    /// 只在实际还握着连接时改写状态：对端先关闭时已经把真实原因写在屏幕上，
    /// 不能因为用户随后点了 Disconnect 就把它换成一句「用户断开」。
    fn disconnect_live(&mut self) {
        if self.live_sub.take().is_some() {
            self.live_run.disconnect("disconnected by user");
            ::log::info!("node_status live · disconnected by user");
        }
    }

    /// 从共享订阅里取一次当前内容（经 `sync` 调用），限频到 5 次/秒。
    ///
    /// **不写任何控件**：渲染在 [`Self::render_live`]，与离线导入走同一条根标签
    /// 路径。socket 的读取与 flow 分桶都在共享层里，这里只取一份副本。
    fn drive_live(&mut self) {
        // 先认宿主点名的运行：这一步可能**建立**订阅，所以必须排在「没有订阅就
        // 返回」之前，否则详情页首次打开时请求永远没人接。
        self.take_pending_details();

        // 没有订阅就没有新内容可看：断开后内容留在屏上（`live_run` 不清空）。
        let Some(sub) = self.live_sub.as_ref() else {
            return;
        };
        let now = Instant::now();
        if self
            .live_polled
            .is_some_and(|last| now.saturating_duration_since(last) < POLL_EVERY)
        {
            return;
        }
        self.live_polled = Some(now);

        // 只借用一次，随后把要用的东西取成局部值：下面要改 `self.live_run`。
        //
        // 看哪条运行：面板选过就用它，否则用链路上第一条真实出现的。一条都没有
        // 时什么都不换——不编造内容。
        let (flow, view, link_state) = {
            let target = self.live_flow.clone().or_else(|| sub.first_flow());
            let view = target.as_deref().and_then(|flow| sub.view(flow));
            (target, view, sub.state())
        };

        if let Some(view) = view {
            self.live_run = view;
            self.live_flow = flow;
        }
        // 这条 flow 已经不在这条链路上时保留最后看到的快照；链路断开的原因要写
        // 到屏幕上，否则用户只看到「不实时」却不知道发生了什么。
        if let LiveState::Disconnected { reason } = link_state {
            if !matches!(self.live_run.state(), LiveState::Disconnected { .. }) {
                self.live_run.disconnect(reason);
            }
        }
        self.log_live_progress();
    }

    /// 认下宿主点名的运行：**先看内存里已经有的那一份，再决定要不要接流**。
    ///
    /// 这条路径以前只带 `(address, flow)`，然后无条件 `subscribe`。发布者退出、
    /// 用户断开、或面板被重建之后，那个地址上已经没有在册会话，订阅只会立刻
    /// 失败——用户看到的是一句「连不上」，而他要看的那屏故障此时还在状态条的
    /// 内存里。所以顺序改成：
    ///
    /// 1. 地址上**确实还有活着的会话**（状态条自己连着的，或详情页原本就连着）：
    ///    接上去继续收。这只是同一条会话多一个观察者，不开新连接。
    /// 2. 没有活着的会话：把跳转时带过来的内存快照直接放到屏上，**不订阅**，
    ///    并写明「这份读数不是实时」。
    /// 3. 连快照都没有（跳转前一行数据都没到过）：也不去订阅，就在同一屏上
    ///    写「本次会话没有收到这条运行的数据」。冷启动订阅换来的「连不上」并不
    ///    比这句话多任何信息，反而会把用户推去找一个已经不在的设备。
    fn take_pending_details(&mut self) {
        let Some(mut request) = live_status::take_details() else {
            return;
        };
        // 从这一刻起这条选择是点名的：即使链路上还没出现它，也不能退回第一条。
        self.live_pinned = true;
        self.live_flow = Some(request.flow.clone());
        if !request.address.trim().is_empty() {
            self.pending_live_addr = Some(request.address.clone());
        }

        if self.link_is_open(&request.address) {
            let same_link = self
                .live_sub
                .as_ref()
                .is_some_and(|sub| same_address(sub.address(), &request.address));
            if !same_link {
                match live_status::subscribe(&request.address) {
                    Ok(sub) => {
                        self.live_sub = Some(sub);
                        self.live_polled = None;
                        self.live_error = None;
                    }
                    Err(error) => {
                        // 连不上就说清楚，并且**不要**留下半条链路去显示别的数据。
                        self.live_error = Some(error);
                        return;
                    }
                }
            }
            // 停在这一帧上等新数据：订阅刚建好时它比空屏有用，随后会被真实
            // 数据盖掉。已有同一条 flow 的内容时不覆盖——那份更新。
            if let Some(view) = request.view.take() {
                if self.live_run.dataflow_id() != Some(request.flow.as_str()) {
                    self.live_run = view;
                }
            }
            return;
        }

        // 到这儿说明这个地址上没有任何活着的会话了。不再去订阅：冷启动的订阅
        // 只会拿到「连不上」，而用户要看的东西本来就在内存里。
        self.live_sub = None;
        self.live_polled = None;
        self.live_error = None;
        // 先把要写进日志的两段抄下来：`memory_only_view` 取走整个请求。
        let (address, flow) = (request.address.clone(), request.flow.clone());
        self.live_run = memory_only_view(request);
        ::log::info!("node_status live · details from memory · {address} · {flow}");
    }

    /// 这个地址上现在是否还有活着的会话（状态条连着的、别处连着的都算）。
    ///
    /// 只看在册会话，不去探测板子：探测一次就等于重连，而这条路径的前提正是
    /// 「设备已经不在线，但内容还在手上」。
    fn link_is_open(&self, address: &str) -> bool {
        if self
            .live_sub
            .as_ref()
            .is_some_and(|sub| same_address(sub.address(), address))
        {
            return true;
        }
        live_status::open_addresses()
            .iter()
            .any(|open| same_address(open, address))
    }

    /// 少量可核对的诊断日志：设备与 flow、daemon 判定出的失败、状态变化。
    ///
    /// 只写地址（用户输入的主机与端口）、flow id、节点名、退出码与 mismatch 行；
    /// 不写任何凭据、不写环境变量、不写日志正文以外的内容。
    fn log_live_progress(&mut self) {
        let badge = report::live_badge(&self.live_run);
        if badge != self.live_reported.as_str() {
            ::log::info!(
                "node_status live · {} · {} → {}",
                self.live_run.target(),
                if self.live_reported.is_empty() { "start" } else { self.live_reported.as_str() },
                badge
            );
            self.live_reported = badge.to_owned();
        }
        if let Some(flow) = self.live_run.dataflow_id() {
            // 点名的运行优先：日志只是进度记录，不许把用户要看的 flow 改成别的。
            if !self.live_pinned && self.live_flow.as_deref() != Some(flow) {
                ::log::info!(
                    "node_status live · host {} · flow {flow} · first event {}",
                    self.live_run.hostname().unwrap_or("-"),
                    self.live_run.first_event_at().unwrap_or("-")
                );
                self.live_flow = Some(flow.to_owned());
            }
        }
        // 失败只认记录里的判定（daemon 的 `exited with code N`），与界面同源。
        let failed: Vec<(String, String)> = record::from_live(&self.live_run)
            .failed_nodes()
            .map(|row| (row.node.clone(), row.status.clone()))
            .collect();
        for (node, status) in failed {
            if !self.live_failures.iter().any(|seen| seen == &node) {
                ::log::info!(
                    "node_status live · node {node} {status} · {}",
                    self.live_run.mismatch().unwrap_or("no mismatch line")
                );
                self.live_failures.push(node);
            }
        }
    }

    fn cycle_live_filter(&mut self) {
        self.live_explicit = true;
        let record = record::from_live(&self.live_run);
        let names = record.node_names();
        self.live_filter = if names.is_empty() {
            None
        } else {
            match self
                .live_filter
                .as_ref()
                .and_then(|current| names.iter().position(|name| name == current))
            {
                Some(index) => names.get((index + 1) % names.len()).cloned(),
                None => names.first().cloned(),
            }
        };
    }

    /// 画实时视图。与离线导入共用 [`render_record`]，所以同一份数据在两处读起来
    /// 完全一致；区别只在徽标、来源行与状态行。
    fn render_live(&mut self, cx: &mut Cx) {
        let zh = self.language == Language::Chinese;
        self.live_drawn = self.live_run.generation();
        self.root
            .label(cx, ids!(badge))
            .set_text(cx, report::live_badge_l10n(&self.live_run, zh));
        let state_text = report::live_state_line_l10n(&self.live_run, zh);
        self.root
            .widget(cx, ids!(live_state))
            .set_visible(cx, !state_text.is_empty());
        self.root
            .label(cx, ids!(live_state))
            .set_text(cx, &state_text);
        self.root
            .label(cx, ids!(source))
            .set_text(cx, &report::live_source_line_l10n(&self.live_run, zh));
        self.root
            .label(cx, ids!(detail))
            .set_text(cx, &report::live_detail_line_l10n(&self.live_run, zh));
        // 实时流没有采集记录，隐藏「采集状态」行避免撑出多余空白。
        self.root.label(cx, ids!(caption_state)).set_text(cx, "");
        self.root.widget(cx, ids!(caption_state)).set_visible(cx, false);

        let mut notice = report::live_notice_text_for_ui(&self.live_run, zh);
        if let Some(error) = self.live_error.as_deref() {
            if !notice.is_empty() {
                notice.push('\n');
            }
            notice.push_str(error);
        }
        let has_notice = !notice.is_empty();
        self.root.label(cx, ids!(notice)).set_text(cx, &notice);
        self.root.widget(cx, ids!(notice)).set_visible(cx, has_notice);

        if !self.live_run.has_data() {
            clear_body(cx, &self.root);
            return;
        }
        let record = record::from_live(&self.live_run);
        if !self.live_explicit {
            // 没有用户选择时一直跟随故障节点：板上先到的是 echo 的正常行，
            // 故障 sink 往往晚到几十毫秒；在第一次渲染就锁死节点，真正的失败
            // 会被永远过滤掉。
            self.live_filter = record
                .failed_nodes()
                .next()
                .map(|row| row.node.clone())
                .or_else(|| record.nodes.first().map(|row| row.node.clone()));
        }
        render_record_l10n(cx, &self.root, &record, self.live_filter.as_deref(), true, zh);
    }

    fn render(&mut self, cx: &mut Cx) {
        // 配色与语言先同步：即使实时视图接管，标题、按钮与状态行也要一致。
        self.sync_theme(cx);
        self.sync_language(cx);
        if let Some(addr) = self.pending_live_addr.take() {
            self.root.text_input(cx, ids!(live_addr)).set_text(cx, &addr);
        }
        // 实时视图与离线导入走同一条根标签路径，只是数据来源不同。
        if self.live_owns_view() {
            self.render_live(cx);
            return;
        }
        let zh = self.language == Language::Chinese;
        // 交还离线视图时隐藏实时专用行，避免残留上一屏的状态文字或多余空行。
        self.root.label(cx, ids!(live_state)).set_text(cx, "");
        self.root.widget(cx, ids!(live_state)).set_visible(cx, false);
        self.root
            .label(cx, ids!(badge))
            .set_text(cx, report::offline_badge_l10n(zh));
        match (&self.record, &self.error) {
            (_, Some(error)) => {
                self.root.label(cx, ids!(source)).set_text(cx, error);
                self.root.label(cx, ids!(detail)).set_text(
                    cx,
                    if zh {
                        "请选择导出目录（内含 meta.json、nodes.txt、logs.txt）。"
                    } else {
                        "Choose the folder an export wrote (meta.json, nodes.txt, logs.txt)."
                    },
                );
                self.root.label(cx, ids!(caption_state)).set_text(cx, "");
                self.root.widget(cx, ids!(caption_state)).set_visible(cx, false);
                self.root.label(cx, ids!(notice)).set_text(cx, "");
                self.root.widget(cx, ids!(notice)).set_visible(cx, false);
                clear_body(cx, &self.root);
            }
            (Some(record), None) => {
                self.root
                    .label(cx, ids!(source))
                    .set_text(cx, &report::source_line_l10n(record, zh));
                self.root
                    .label(cx, ids!(detail))
                    .set_text(cx, &report::detail_line_l10n(record, zh));
                let cap = report::capture_line_l10n(record, zh);
                self.root.label(cx, ids!(caption_state)).set_text(cx, &cap);
                self.root
                    .widget(cx, ids!(caption_state))
                    .set_visible(cx, !cap.is_empty());
                let notice = report::notice_text(record);
                let has_notice = !notice.is_empty();
                self.root.label(cx, ids!(notice)).set_text(cx, &notice);
                self.root.widget(cx, ids!(notice)).set_visible(cx, has_notice);
                render_record_l10n(cx, &self.root, record, self.filter.as_deref(), false, zh);
            }
            (None, None) => {
                self.root.label(cx, ids!(source)).set_text(
                    cx,
                    if zh {
                        "离线导入 · 尚未选择导出目录，当前无实时数据。"
                    } else {
                        "Offline export · no folder imported yet. Nothing here is live."
                    },
                );
                self.root.label(cx, ids!(detail)).set_text(
                    cx,
                    if zh {
                        "导入 `dorobot status --export` 生成的目录即可离线查看节点状态与日志。"
                    } else {
                        "Import a dorobot status --export folder to read that run's node states and logs."
                    },
                );
                self.root.label(cx, ids!(caption_state)).set_text(cx, "");
                self.root.widget(cx, ids!(caption_state)).set_visible(cx, false);
                self.root.label(cx, ids!(notice)).set_text(cx, "");
                self.root.widget(cx, ids!(notice)).set_visible(cx, false);
                clear_body(cx, &self.root);
            }
        }
    }
}

/// 清空所有结果区：目录损坏、切源、尚无输入或实时流还没有数据时，都不留上次
/// 的内容。
///
/// 写成自由函数是因为离线导入与实时订阅两条路径都要用，而它们拿到的只是一个
/// `&WidgetRef`：同一段清屏代码，不复制第二份。
pub(crate) fn clear_body(cx: &mut Cx, page: &WidgetRef) {
    page.label(cx, ids!(failure)).set_text(cx, "");
    page.label(cx, ids!(nodes)).set_text(cx, "");
    page.label(cx, ids!(logs)).set_text(cx, "");
    page.label(cx, ids!(logs_title)).set_text(cx, "Logs");
    page
        .widget(cx, ids!(failure_card))
        .set_visible(cx, false);
    page
        .widget(cx, ids!(nodes_card))
        .set_visible(cx, false);
    page
        .widget(cx, ids!(logs_card))
        .set_visible(cx, false);
    page.widget(cx, ids!(next_node)).set_visible(cx, false);
    page.widget(cx, ids!(all_nodes)).set_visible(cx, false);
}

/// 把一个记录画进结果区。离线导入与实时订阅共用，保证同一份数据在两处
/// 读起来完全一致（同样的失败卡片、节点表、日志筛选规则）。
pub(crate) fn render_record_l10n(
    cx: &mut Cx,
    page: &WidgetRef,
    record: &ExportRecord,
    filter: Option<&str>,
    is_live: bool,
    zh: bool,
) {
    let failed = record.failed_nodes().count();
    page.widget(cx, ids!(failure_card))
        .set_visible(cx, failed > 0);
    page.label(cx, ids!(failure))
        .set_text(cx, &report::failure_text_l10n(record, zh));

    page.widget(cx, ids!(nodes_card)).set_visible(cx, true);
    page.label(cx, ids!(nodes_title)).set_text(
        cx,
        &if zh {
            format!("节点 · {}", record.nodes.len())
        } else {
            format!("Nodes · {}", record.nodes.len())
        },
    );
    page.label(cx, ids!(nodes))
        .set_text(cx, &report::node_text_for_ui(record, is_live, zh));

    page.widget(cx, ids!(logs_card)).set_visible(cx, true);
    page.label(cx, ids!(logs_title)).set_text(
        cx,
        &if zh {
            format!("日志 · {}", record.logs.len())
        } else {
            format!("Logs · {}", record.logs.len())
        },
    );
    page.label(cx, ids!(logs))
        .set_text(cx, &report::log_text_l10n(record, filter, zh));
    // 只要记录里有节点就显示 Next node：单节点时点过 All nodes 之后，
    // 用户还得能回到那个节点的日志视图。
    page.widget(cx, ids!(next_node))
        .set_visible(cx, !record.nodes.is_empty());
    page.widget(cx, ids!(all_nodes))
        .set_visible(cx, filter.is_some());
}

/// 只凭内存里的快照摆出这一屏：**不订阅、不探测、不重连**。
///
/// 跳转到详情页时地址上可能已经没有任何会话（发布者退出、用户断开、面板被
/// 重建），此时唯一还真实存在的就是跳转那一刻抄下来的那条运行。把它的状态
/// 明确改成「不实时」并写清原因，屏幕就不会在「连不上」与「假装 LIVE」之间
/// 二选一。
fn memory_only_view(request: live_status::DetailsRequest) -> live_status::LiveRun {
    let mut view = match request.view {
        Some(view) => view,
        // 连快照都没有：给一条空记录，好让状态行能写明「这一屏没有数据」，
        // 而不是退回去显示离线导入的徽标、让人以为加载了别的东西。
        None => {
            let mut fresh = live_status::LiveRun::new();
            fresh.begin(&request.address, Instant::now());
            fresh
        }
    };
    // 没有订阅就不是实时。板端自己宣告过的收尾原因优先照抄，其余情况写清
    // 「这是本次会话的内存快照」——不假装还在收。
    let reason = match &request.state {
        live_status::LiveState::Disconnected { reason } if !reason.trim().is_empty() => {
            reason.clone()
        }
        _ if request_view_empty(&view) => "本次会话没有收到这条运行的数据".to_string(),
        _ => "板端已结束 · 这一屏是本次会话收到的最后一份内容".to_string(),
    };
    view.disconnect(reason);
    view
}

/// 两个地址是否指同一块板。规范化之后再比：`tdpi@host` 与 `tdpi@host:7447`
/// 是同一条会话，直接比字符串会把它们当成两条。
fn same_address(left: &str, right: &str) -> bool {
    let canon = |address: &str| {
        live_status::Address::parse(address)
            .map(|parsed| parsed.canonical())
            .unwrap_or_else(|| address.trim().to_string())
    };
    canon(left) == canon(right)
}

/// 这份快照里有没有真东西。用来区分「有内容只是不实时」与「根本没有数据」。
fn request_view_empty(run: &live_status::LiveRun) -> bool {
    run.dataflow_id().is_none() && !run.has_data()
}

fn describe(error: &LoadError) -> String {
    format!("Import failed · {error}")
}

/// 刷新之后应当落到哪个筛选。
///
/// 返回值是「要不要覆盖 `load` 刚设好的默认筛选」，以及覆盖成什么。
/// 关键区分：`had_record == false` 是首次加载或上次失败，没有用户选择可
/// 谈，保持默认（聚焦第一个失败节点）；`had_record == true` 且 `previous`
/// 为 `None` 说明用户显式点了 **All nodes**，刷新后必须还是全部节点。
fn filter_after_reload(
    had_record: bool,
    previous: Option<String>,
    loaded: Option<&ExportRecord>,
) -> Option<Option<String>> {
    let record = loaded?;
    if !had_record {
        // 之前没有可看的记录：这次是首次成功加载，用默认聚焦。
        return None;
    }
    match previous {
        // 用户选的节点还在新记录里：保持。
        Some(node) if record.nodes.iter().any(|row| row.node == node) => Some(Some(node)),
        // 选中的节点没了（换了目录或重导出改了节点名）：退回默认聚焦。
        Some(_) => None,
        // All nodes：显式选择，恢复成不筛选。
        None => Some(None),
    }
}

impl PluginPanel for NodeStatusPanel {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }

    fn reapply_source(&self, vm: &mut ScriptVm) -> Option<ScriptValue> {
        Some(Self::template(vm))
    }

    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        // 读 socket 就放在这里：`sync` 由宿主既有的播放定时器驱动，不在任何
        // 控件的事件遍历中间，随后 `render` 走的是与离线导入相同的那条根标签
        // 路径。没有额外的子 widget，也没有第二个绘制入口。
        self.language = context.language;
        self.drive_live();
        self.render(cx);
    }

    /// 需要宿主再给一次 `sync` 吗。
    ///
    /// 宿主的播放定时器只对少数面板调用 `sync_plugins`，本面板不在其中；没有
    /// 这个申请，socket 读到的内容没有任何写出去的时机（实测表现就是连接
    /// 存在、数据收到、界面一直停在 OFFLINE）。
    ///
    /// 只在真有事要做时申请：已经画过的版本落后于当前版本，或者距上次读
    /// socket 已超过 [`POLL_EVERY`]。断开并画完之后立刻停止申请，屏幕不再空转，
    /// 也不会因为每帧重写标签而反复触发布局。
    fn wants_frame(&self) -> bool {
        // 宿主刚点名要某条 flow：哪怕还没订阅，也要立刻要一帧把它认下来。
        if live_status::details_pending() {
            return true;
        }
        if self.live_run.generation() != self.live_drawn {
            return true;
        }
        self.live_sub.as_ref().is_some_and(|_| {
            self.live_polled
                .is_none_or(|last| last.elapsed() >= POLL_EVERY)
        })
    }

    /// 面板被切走时放弃「等待本面板对话框」的标记。
    ///
    /// 文件夹对话框是异步的（Cocoa 下用户可能切走后才返回结果）。宿主只把
    /// action 发给可见面板，若不在这里清掉，这个标记会残留；之后别处发起的
    /// FolderSelected 就会被当成本面板的选择加载。
    fn on_disable(&mut self, _cx: &mut Cx) {
        self.awaiting_pick = false;
        // 面板不可见时继续读 socket 没有意义：明确断开并保留已收到的内容，
        // 这样切回来看到的是「已断开 · 不是实时」而不是假装还在收。
        self.disconnect_live();
    }

    fn handle_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        _backend: &mut dyn Backend,
    ) -> bool {
        if self.root.button(cx, ids!(load_path)).clicked(actions) {
            self.leave_live();
            let typed = self.root.text_input(cx, ids!(path_input)).text();
            let typed = typed.trim().to_owned();
            if typed.is_empty() {
                self.record = None;
                self.filter = None;
                self.error =
                    Some("Import failed · type a folder or use Choose folder… first.".into());
            } else {
                self.load(Path::new(&typed));
            }
            self.render(cx);
            return true;
        }
        if self.root.button(cx, ids!(browse)).clicked(actions) {
            self.leave_live();
            self.awaiting_pick = true;
            cx.open_select_folder_dialog(FileDialog::new().set_id(live_id!(node_status_export)));
            return true;
        }
        if self.root.button(cx, ids!(reload)).clicked(actions) {
            self.leave_live();
            if self.last_dir.is_some() {
                self.reload();
            } else {
                // 还没有加载过任何目录：允许直接用输入框里的路径重试，
                // 但空输入要给出带说明的错误，而不是空路径的「找不到」。
                let typed = self.root.text_input(cx, ids!(path_input)).text();
                let typed = typed.trim().to_owned();
                if typed.is_empty() {
                    self.record = None;
                    self.filter = None;
                    self.error = Some(
                        "Import failed · type a folder or use Choose folder… first.".into(),
                    );
                } else {
                    self.load(Path::new(&typed));
                }
            }
            self.render(cx);
            return true;
        }
        // ---- 实时订阅 ----
        if self.root.button(cx, ids!(live_connect)).clicked(actions) {
            let address = self.root.text_input(cx, ids!(live_addr)).text();
            self.connect_live(&address);
            self.render(cx);
            return true;
        }
        if self.root.button(cx, ids!(live_stop)).clicked(actions) {
            // 断开后仍显示断线前收到的内容，只把状态改成 DISCONNECTED：
            // 这是用户明确要求的「断开不得继续宣称实时」，而不是清屏。
            self.disconnect_live();
            self.render(cx);
            return true;
        }
        // 实时视图激活时，日志筛选走实时自己的状态（与离线导入的 `filter` 分开）。
        if self.live_owns_view() {
            if self.root.button(cx, ids!(next_node)).clicked(actions) {
                self.cycle_live_filter();
                self.render(cx);
                return true;
            }
            if self.root.button(cx, ids!(all_nodes)).clicked(actions) {
                self.live_explicit = true;
                self.live_filter = None;
                self.render(cx);
                return true;
            }
        }
        if self.root.button(cx, ids!(next_node)).clicked(actions) {
            self.cycle_filter();
            self.render(cx);
            return true;
        }
        if self.root.button(cx, ids!(all_nodes)).clicked(actions) {
            self.filter = None;
            self.render(cx);
            return true;
        }
        // 宿主的文件夹对话框也在同一个事件流里；只有我们自己发起的这次才接管。
        for action in actions {
            let Some(dialog) = action.downcast_ref::<FileDialogAction>() else {
                continue;
            };
            match dialog {
                FileDialogAction::FolderSelected(path) if self.awaiting_pick => {
                    self.awaiting_pick = false;
                    self.leave_live();
                    let path = path.clone();
                    self.root
                        .text_input(cx, ids!(path_input))
                        .set_text(cx, &path.to_string_lossy());
                    self.load(&path);
                    self.render(cx);
                    return true;
                }
                FileDialogAction::FolderCancelled if self.awaiting_pick => {
                    self.awaiting_pick = false;
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{filter_after_reload, memory_only_view};
    use crate::record::{ExportRecord, NodeRow};
    use dorobot_studio_core::live_status;
    use std::time::Instant;

    const FAILED_FLOW: &str = "01a23afa-d8b9-7c44-84be-5ada96f2f2f3";

    fn row(node: &str, status: &str) -> NodeRow {
        NodeRow {
            node: node.into(),
            status: status.into(),
            pid: "1".into(),
            cpu: "0.0%".into(),
            memory: "1 MB".into(),
            restarts: "0".into(),
            input_rate_tenth_hz: None,
            pending_messages: None,
        }
    }

    fn record() -> ExportRecord {
        let mut record = ExportRecord::default();
        record.nodes = vec![row("a", "Running"), row("b", "Failed")];
        record
    }

    /// 点过 All nodes 之后刷新，不能跳回某个节点：`None` 是用户的选择，不是「没选」。
    #[test]
    fn all_nodes_survives_a_reload() {
        let record = record();
        assert_eq!(
            filter_after_reload(true, None, Some(&record)),
            Some(None),
            "已有记录且用户选了 All nodes，刷新后仍是全部节点"
        );
    }

    /// 首次成功加载没有用户选择可保留：沿用默认聚焦（第一个失败节点）。
    #[test]
    fn first_successful_load_keeps_the_default_focus() {
        let record = record();
        assert_eq!(filter_after_reload(false, None, Some(&record)), None);
        // 上次加载失败后重试：同样没有选择可保留。
        assert_eq!(filter_after_reload(false, Some("a".into()), Some(&record)), None);
    }

    /// 选中的节点仍在：保持，方便重导出前后对比同一节点。
    #[test]
    fn selected_node_survives_when_it_is_still_present() {
        let record = record();
        assert_eq!(
            filter_after_reload(true, Some("a".into()), Some(&record)),
            Some(Some("a".into()))
        );
    }

    /// 选中的节点不见了：退回默认聚焦，而不是停在空白筛选上。
    #[test]
    fn selected_node_falls_back_when_it_disappears() {
        let record = record();
        assert_eq!(filter_after_reload(true, Some("gone".into()), Some(&record)), None);
    }

    /// 发布者已经退出、地址上没有任何会话时，详情页仍要摆出那一屏。
    ///
    /// 这一屏的全部来源就是跳转那一刻抄下来的内存快照：节点、日志、故障都在，
    /// 状态必须明确写成「不实时」，而不是退回离线导入，也不是假装还在收。
    #[test]
    fn a_details_jump_after_the_publisher_left_still_shows_the_memory_snapshot() {
        let mut run = live_status::LiveRun::new();
        run.begin("tdpi@192.168.1.100", Instant::now());
        run.set_hostname("tdpi");
        assert!(run.accept_line(
            &format!(
                r#"{{"dataflow_id":"{FAILED_FLOW}","node_id":"f071_sink","level":"ERROR","target":"daemon","message":"exited with code 1 with stderr output:\nRuntimeError: mismatch on ['correlation_id']","timestamp":"2026-12-03T08:17:31.000Z"}}"#
            ),
            Instant::now(),
        ));
        let view = memory_only_view(live_status::DetailsRequest {
            address: "tdpi@192.168.1.100".into(),
            flow: FAILED_FLOW.into(),
            view: Some(run),
            state: live_status::LiveState::Disconnected {
                reason: "板端已结束 · stdin EOF".into(),
            },
        });
        assert_eq!(view.dataflow_id(), Some(FAILED_FLOW), "带过去的必须还是那一次运行");
        assert!(view.has_data(), "节点与日志都得在，不能只剩一个空壳");
        // 失败判定与底部状态条同源：daemon 的退出记录，不靠猜。
        assert!(view.nodes().iter().any(|node| node.health() == live_status::LiveHealth::Failed));
        match view.state() {
            live_status::LiveState::Disconnected { reason } => {
                assert!(reason.contains("stdin EOF"), "板端自己说过的收尾原因要照抄：{reason}");
            }
            other => panic!("没有订阅就必须写明不实时，实际是 {other:?}"),
        }
        // 徽标同理：这一屏绝不能写回 LIVE。
        assert!(
            !crate::report::live_badge(&view).contains("LIVE"),
            "内存快照不是实时"
        );
    }

    /// 连快照都没有（跳转前一行数据都没到过）：也要明确说「没有数据」，
    /// 而不是退回离线导入的徽标让人以为加载了别的东西。
    #[test]
    fn a_details_jump_with_nothing_received_says_so_instead_of_pretending() {
        let view = memory_only_view(live_status::DetailsRequest {
            address: "tdpi@192.168.1.100".into(),
            flow: FAILED_FLOW.into(),
            view: None,
            state: live_status::LiveState::Connecting,
        });
        assert!(view.is_active(), "这一屏仍属于实时视图，不能交还给离线导入");
        assert!(!view.has_data());
        match view.state() {
            live_status::LiveState::Disconnected { reason } => {
                assert!(reason.contains("没有收到"), "得说清楚是没收到数据：{reason}");
            }
            other => panic!("必须写明不实时，实际是 {other:?}"),
        }
    }

    /// 这次加载失败（没有记录）：不做任何覆盖，错误信息照常显示。
    #[test]
    fn failed_reload_leaves_the_filter_alone() {
        assert_eq!(filter_after_reload(true, Some("a".into()), None), None);
        assert_eq!(filter_after_reload(true, None, None), None);
    }
}
