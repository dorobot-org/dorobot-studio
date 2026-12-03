//! 节点状态与日志面板：两条数据来源，互不冒充。
//!
//! 1. **离线导入**：读用户选定的 `dorobot status --export` 目录。来源行写出
//!    目录与采集时间，徽标写 `OFFLINE`，绝不会被当成实时状态。
//! 2. **实时订阅**：用户在面板里输入板端中继地址并点 Connect，由 [`live`]
//!    解析 `dora run --log-format json` 的行流；[`pump`] 用自带定时器读 socket，
//!    再把内容交给本面板 `sync` 里的 `paint` 写进控件。
//!
//!    读与画必须分开：宿主的定时器不会周期 `sync` 本面板，而 widget 自己的
//!    事件回调正处在控件遍历中间，那时写子控件会静默失败（实测：连接已建立、
//!    数据已收到，界面却一直停在 OFFLINE）。所以 [`pump::LivePump::poll`] 只读
//!    不画，`PluginPanel::sync` 经 `render` 调 [`pump::LivePump::paint`] 才落字；
//!    面板用 `wants_frame` 在真有新内容时向宿主申请这一次 `sync`。
//!
//!    只有真正在收数据时徽标才写 `LIVE`，停滞与断开各有明确文字。
//!
//! 记录格式见 [`record`]；界面文字由 [`report`] 派生，便于在没有窗口的
//! 单元测试里核对「失败的节点和它的日志确实可见」。

pub mod live;
pub mod pump;
pub mod record;
pub mod report;

use dorobot_studio_core::api::Backend;
use dorobot_studio_core::ui::frame::{self, apply_light, Themed};
use dorobot_studio_plugin::*;
use pump::LivePump;
use record::{ExportRecord, LoadError};
use std::path::{Path, PathBuf};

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
    fn register(&self, vm: &mut ScriptVm) {
        script_mod(vm);
    }
    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        match panel {
            "node_status" => {
                let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* NodeStatusPage{} });
                Ok(Box::new(NodeStatusPanel {
                    root: WidgetRef::script_from_value(vm, value),
                    record: None,
                    error: None,
                    filter: None,
                    last_dir: None,
                    awaiting_pick: false,
                    theme: None,
                }))
            }
            _ => Err(format!("未知节点状态面板：{panel}")),
        }
    }
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    // 定时读板端中继：宿主不会周期调用插件面板的 `sync`，读 socket 与重绘
    // 必须由这个 widget 自己的 Timer 驱动（见 `pump` 模块的说明）。
    let LivePumpBase = #(LivePump::register_widget(vm))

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
            spacer_fill := View{width:Fill height:1.0}
            path_input := TextInput{width:Fill height:32 empty_text:"Export folder (the one holding meta.json)"}
            load_path := mod.widgets.ux.ToolButton{text:"Load folder"}
            browse := mod.widgets.ux.ToolButton{text:"Choose folder…"}
            reload := mod.widgets.ux.ToolButton{text:"Reload"}
        }
        // 实时订阅：地址必须由用户填，没有自动发现，也没有默认板。
        live_row := View{width:Fill height:Fit flow:Right spacing:8.0 align:Align{y:0.5}
            live_addr := TextInput{width:Fill height:32 empty_text:"Board relay host:port (e.g. tdpi:7401)"}
            live_connect := mod.widgets.ux.ToolButton{text:"Connect"}
            live_stop := mod.widgets.ux.ToolButton{text:"Disconnect"}
        }
        live_state := Caption{}
        live_pump := LivePumpBase{width:Fill height:1}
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
    /// 上一次下发给界面的明暗值；变化时才重新推送。
    theme: Option<f64>,
}

impl NodeStatusPanel {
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
    /// `light` 实例，才不会出现「深字叠黑底」。只在值变化时推送。
    fn sync_theme(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        if self.theme == Some(light) {
            return;
        }
        self.theme = Some(light);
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

    /// 实时视图是否正占着结果区。
    fn live_owns_view(&self, cx: &mut Cx) -> bool {
        self.root
            .widget(cx, ids!(live_pump))
            .borrow::<LivePump>()
            .is_some_and(|pump| pump.is_active())
    }

    /// 让出实时视图，交还给离线导入。
    ///
    /// 只在用户显式选择离线来源时调用：实时虽已断开，内容仍要留在屏幕上，
    /// 所以「断开」走 `disconnect`，而不是这个。
    fn leave_live(&mut self, cx: &mut Cx) {
        if let Some(mut pump) = self
            .root
            .widget(cx, ids!(live_pump))
            .borrow_mut::<LivePump>()
        {
            pump.shutdown();
        }
    }

    /// 确保 [`pump::LivePump`] 挂上了本面板的根并启动了定时器。
    ///
    /// 必须在有 `Cx` 的地方做：`create` 阶段只有 `ScriptVm`，拿不到 `Timer`。
    /// 重复调用是幂等的。
    fn ensure_pump(&mut self, cx: &mut Cx) {
        if let Some(mut pump) = self
            .root
            .widget(cx, ids!(live_pump))
            .borrow_mut::<LivePump>()
        {
            pump.attach(cx);
        }
    }

    fn render(&mut self, cx: &mut Cx) {
        // 配色先同步：即使实时视图接管，`live_state` 等标签也要有正确的前景色。
        self.sync_theme(cx);
        // 实时视图的绘制必须发生在这里：`render` 由 `sync`/动作处理调用，不在
        // 任何控件的事件遍历中间，子控件可以安全写入。`LivePump` 的定时器
        // 只读 socket，不画（详见 `pump` 模块顶部）。
        self.ensure_pump(cx);
        let mut live = false;
        if let Some(mut pump) = self
            .root
            .widget(cx, ids!(live_pump))
            .borrow_mut::<LivePump>()
        {
            live = pump.is_active();
            if live {
                pump.paint(cx, &self.root);
            }
        }
        if live {
            return;
        }
        self.root
            .label(cx, ids!(badge))
            .set_text(cx, report::offline_badge());
        match (&self.record, &self.error) {
            (_, Some(error)) => {
                self.root.label(cx, ids!(source)).set_text(cx, error);
                self.root
                    .label(cx, ids!(detail))
                    .set_text(cx, "Choose the folder an export wrote (meta.json, nodes.txt, logs.txt).");
                self.root.label(cx, ids!(caption_state)).set_text(cx, "");
                self.root.label(cx, ids!(notice)).set_text(cx, "");
                clear_body(cx, &self.root);
            }
            (Some(record), None) => {
                self.root
                    .label(cx, ids!(source))
                    .set_text(cx, &report::source_line(record));
                self.root
                    .label(cx, ids!(detail))
                    .set_text(cx, &report::detail_line(record));
                self.root
                    .label(cx, ids!(caption_state))
                    .set_text(cx, &report::capture_line(record));
                let notice = report::notice_text(record);
                let has_notice = !notice.is_empty();
                self.root.label(cx, ids!(notice)).set_text(cx, &notice);
                self.root.widget(cx, ids!(notice)).set_visible(cx, has_notice);
                render_record(cx, &self.root, record, self.filter.as_deref());
            }
            (None, None) => {
                self.root.label(cx, ids!(source)).set_text(
                    cx,
                    "Offline export · no folder imported yet. Nothing here is live.",
                );
                self.root.label(cx, ids!(detail)).set_text(
                    cx,
                    "Import a dorobot status --export folder to read that run's node states and logs.",
                );
                self.root.label(cx, ids!(caption_state)).set_text(cx, "");
                self.root.label(cx, ids!(notice)).set_text(cx, "");
                clear_body(cx, &self.root);
            }
        }
    }
}

/// 清空所有结果区：目录损坏、切源或尚无输入时都不留上次的内容。
///
/// 写成自由函数是为了让 [`pump::LivePump`] 复用：定时器回调发生在
/// `handle_event` 里，那时拿不到 `&mut NodeStatusPanel`。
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
pub(crate) fn render_record(
    cx: &mut Cx,
    page: &WidgetRef,
    record: &ExportRecord,
    filter: Option<&str>,
) {
    let failed = record.failed_nodes().count();
    page.widget(cx, ids!(failure_card))
    .set_visible(cx, failed > 0);
    page.label(cx, ids!(failure))
    .set_text(cx, &report::failure_text(record));

    page.widget(cx, ids!(nodes_card)).set_visible(cx, true);
    page.label(cx, ids!(nodes_title))
    .set_text(cx, &format!("Nodes · {}", record.nodes.len()));
    page.label(cx, ids!(nodes)).set_text(cx, &report::node_text(record));

    page.widget(cx, ids!(logs_card)).set_visible(cx, true);
    page.label(cx, ids!(logs_title))
    .set_text(cx, &format!("Logs · {}", record.logs.len()));
    page.label(cx, ids!(logs))
    .set_text(cx, &report::log_text(record, filter));
    // 只要记录里有节点就显示 Next node：单节点时点过 All nodes 之后，
    // 用户还得能回到那个节点的日志视图。
    page.widget(cx, ids!(next_node))
    .set_visible(cx, !record.nodes.is_empty());
    page.widget(cx, ids!(all_nodes))
    .set_visible(cx, filter.is_some());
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

    fn sync(&mut self, cx: &mut Cx, _context: &PanelContext<'_>) {
        self.render(cx);
    }

    /// 实时读取时向宿主申请周期 `sync`。
    ///
    /// 宿主的播放定时器只对少数面板调用 `sync_plugins`，本面板不在其中；没有
    /// 这个申请，`LivePump` 的定时器虽然读到了 socket，却没有任何机会把内容
    /// 写到控件上（实测表现就是连接存在、数据收到、界面一直停在 OFFLINE）。
    fn wants_frame(&self, cx: &mut Cx) -> bool {
        self.root
            .widget(cx, ids!(live_pump))
            .borrow::<LivePump>()
            .is_some_and(|pump| pump.wants_paint())
    }

    /// 面板被切走时放弃「等待本面板对话框」的标记。
    ///
    /// 文件夹对话框是异步的（Cocoa 下用户可能切走后才返回结果）。宿主只把
    /// action 发给可见面板，若不在这里清掉，这个标记会残留；之后别处发起的
    /// FolderSelected 就会被当成本面板的选择加载。
    fn on_disable(&mut self, cx: &mut Cx) {
        self.awaiting_pick = false;
        // 面板不可见时继续读 socket 没有意义：明确断开并保留已收到的内容，
        // 这样切回来看到的是「已断开 · 不是实时」而不是假装还在收。
        if let Some(mut pump) = self
            .root
            .widget(cx, ids!(live_pump))
            .borrow_mut::<LivePump>()
        {
            pump.disconnect();
        }
    }

    fn handle_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        _backend: &mut dyn Backend,
    ) -> bool {
        if self.root.button(cx, ids!(load_path)).clicked(actions) {
            self.leave_live(cx);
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
            return true;
        }
        if self.root.button(cx, ids!(browse)).clicked(actions) {
            self.leave_live(cx);
            self.awaiting_pick = true;
            cx.open_select_folder_dialog(FileDialog::new().set_id(live_id!(node_status_export)));
            return true;
        }
        if self.root.button(cx, ids!(reload)).clicked(actions) {
            self.leave_live(cx);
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
            return true;
        }
        // ---- 实时订阅 ----
        if self.root.button(cx, ids!(live_connect)).clicked(actions) {
            let address = self.root.text_input(cx, ids!(live_addr)).text();
            self.ensure_pump(cx);
            if let Some(mut pump) = self
                .root
                .widget(cx, ids!(live_pump))
                .borrow_mut::<LivePump>()
            {
                pump.connect(&address);
            }
            self.render(cx);
            return true;
        }
        if self.root.button(cx, ids!(live_stop)).clicked(actions) {
            if let Some(mut pump) = self
                .root
                .widget(cx, ids!(live_pump))
                .borrow_mut::<LivePump>()
            {
                pump.disconnect();
            }
            // 断开后仍显示断线前收到的内容，只把状态改成 DISCONNECTED：
            // 这是用户明确要求的「断开不得继续宣称实时」，而不是清屏。
            self.render(cx);
            return true;
        }
        // 实时视图激活时，日志筛选由 pump 持有（记录只在它那里）。
        if self.live_owns_view(cx) {
            if self.root.button(cx, ids!(next_node)).clicked(actions) {
                if let Some(mut pump) = self
                    .root
                    .widget(cx, ids!(live_pump))
                    .borrow_mut::<LivePump>()
                {
                    pump.cycle_filter();
                }
                return true;
            }
            if self.root.button(cx, ids!(all_nodes)).clicked(actions) {
                if let Some(mut pump) = self
                    .root
                    .widget(cx, ids!(live_pump))
                    .borrow_mut::<LivePump>()
                {
                    pump.all_nodes();
                }
                return true;
            }
        }
        if self.root.button(cx, ids!(next_node)).clicked(actions) {
            self.cycle_filter();
            return true;
        }
        if self.root.button(cx, ids!(all_nodes)).clicked(actions) {
            self.filter = None;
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
                    self.leave_live(cx);
                    let path = path.clone();
                    self.root
                        .text_input(cx, ids!(path_input))
                        .set_text(cx, &path.to_string_lossy());
                    self.load(&path);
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
    use super::filter_after_reload;
    use crate::record::{ExportRecord, NodeRow};

    fn row(node: &str, status: &str) -> NodeRow {
        NodeRow {
            node: node.into(),
            status: status.into(),
            pid: "1".into(),
            cpu: "0.0%".into(),
            memory: "1 MB".into(),
            restarts: "0".into(),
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

    /// 这次加载失败（没有记录）：不做任何覆盖，错误信息照常显示。
    #[test]
    fn failed_reload_leaves_the_filter_alone() {
        assert_eq!(filter_after_reload(true, Some("a".into()), None), None);
        assert_eq!(filter_after_reload(true, None, None), None);
    }
}
