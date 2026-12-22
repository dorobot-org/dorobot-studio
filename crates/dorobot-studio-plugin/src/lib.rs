//! 编译时链接的 Rust 原生插件契约；不将 Rust trait 当作稳定动态库 ABI。
use dorobot_studio_core::api::{Backend, Screen};
pub use makepad_widgets::*;

pub const API_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug)]
pub struct PanelDescriptor {
    pub id: &'static str,
    pub title: &'static str,
    /// 迁移现有页面时使用；新面板可以通过工具箱直接选择。
    pub legacy_screen: Option<Screen>,
}

#[cfg(test)]
mod periodic_sync_tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    };
    struct Factory;
    impl StudioPlugin for Factory {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "periodic.fixture",
                title: "Periodic fixture",
                api_version: API_VERSION,
                panels: &[
                    PanelDescriptor {
                        id: "periodic_active",
                        title: "Active",
                        legacy_screen: None,
                    },
                    PanelDescriptor {
                        id: "periodic_hidden",
                        title: "Hidden",
                        legacy_screen: None,
                    },
                    PanelDescriptor {
                        id: "periodic_default",
                        title: "Default",
                        legacy_screen: None,
                    },
                    PanelDescriptor {
                        id: "periodic_unmounted",
                        title: "Unmounted",
                        legacy_screen: None,
                    },
                ],
            }
        }
        fn register(&self, _: &mut ScriptVm) {}
        fn create(&self, _: &str, _: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
            Err("Fixture panels are explicitly mounted".into())
        }
    }
    struct DefaultPanel;
    impl PluginPanel for DefaultPanel {
        fn root(&self) -> WidgetRef {
            WidgetRef::default()
        }
        fn sync(&mut self, _: &mut Cx, _: &PanelContext<'_>) {}
        fn handle_actions(&mut self, _: &mut Cx, _: &Actions, _: &mut dyn Backend) -> bool {
            false
        }
    }
    struct AsyncPanel {
        count: Arc<AtomicUsize>,
        receiver: mpsc::Receiver<&'static str>,
        status: Arc<Mutex<&'static str>>,
    }
    impl PluginPanel for AsyncPanel {
        fn root(&self) -> WidgetRef {
            WidgetRef::default()
        }
        fn wants_periodic_sync(&self) -> bool {
            true
        }
        fn sync(&mut self, _: &mut Cx, _: &PanelContext<'_>) {
            self.count.fetch_add(1, Ordering::SeqCst);
            if let Ok(status) = self.receiver.try_recv() {
                *self.status.lock().unwrap() = status;
            }
        }
        fn handle_actions(&mut self, _: &mut Cx, _: &Actions, _: &mut dyn Backend) -> bool {
            false
        }
    }
    fn mounted(id: &'static str, instance: Box<dyn PluginPanel>) -> MountedPanel {
        MountedPanel {
            owner: "periodic.fixture",
            descriptor: PanelDescriptor {
                id,
                title: id,
                legacy_screen: None,
            },
            instance,
            visible: false,
        }
    }
    fn context(backend: &dyn Backend) -> PanelContext<'_> {
        PanelContext {
            backend,
            language: dorobot_studio_core::i18n::Language::English,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        }
    }
    #[test]
    fn periodic_capability_is_default_false_and_only_enabled_mounted_active_panels_opt_in() {
        assert!(!DefaultPanel.wants_periodic_sync());
        let mut registry = PluginRegistry::default();
        registry.register(Box::new(Factory)).unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let hidden = Arc::new(AtomicUsize::new(0));
        for (id, count) in [
            ("periodic_active", active.clone()),
            ("periodic_hidden", hidden.clone()),
        ] {
            let (_, receiver) = mpsc::channel();
            registry.mounted.push(mounted(
                id,
                Box::new(AsyncPanel {
                    count,
                    receiver,
                    status: Arc::new(Mutex::new("loading")),
                }),
            ));
        }
        registry
            .mounted
            .push(mounted("periodic_default", Box::new(DefaultPanel)));
        let mut cx = Cx::new(Box::new(|_, _| {}));
        let backend = dorobot_studio_core::api::mock::MockBackend::new();
        assert!(!registry.wants_periodic_sync());
        assert!(!registry.sync_periodic(&mut cx, &context(&backend)));
        registry.select("periodic_active").unwrap();
        registry.sync(&mut cx, &context(&backend));
        assert!(registry.wants_periodic_sync());
        assert!(registry.sync_periodic(&mut cx, &context(&backend)));
        assert_eq!(active.load(Ordering::SeqCst), 2);
        assert_eq!(hidden.load(Ordering::SeqCst), 0);
        registry.select("periodic_default").unwrap();
        assert!(!registry.wants_periodic_sync());
        registry.sync(&mut cx, &context(&backend));
        assert!(!registry.sync_periodic(&mut cx, &context(&backend)));
        registry.select("periodic_unmounted").unwrap();
        assert!(!registry.wants_periodic_sync());
        registry.select("periodic_hidden").unwrap();
        registry.sync(&mut cx, &context(&backend));
        assert!(registry.wants_periodic_sync());
        registry
            .set_enabled("periodic.fixture", false, &backend)
            .unwrap();
        assert!(!registry.wants_periodic_sync());
        assert!(!registry.sync_periodic(&mut cx, &context(&backend)));
    }
    #[test]
    fn existing_timer_route_consumes_async_completion_without_input_actions() {
        let mut registry = PluginRegistry::default();
        registry.register(Box::new(Factory)).unwrap();
        let (sender, receiver) = mpsc::channel();
        let count = Arc::new(AtomicUsize::new(0));
        let status = Arc::new(Mutex::new("loading"));
        registry.mounted.push(mounted(
            "periodic_active",
            Box::new(AsyncPanel {
                count: count.clone(),
                receiver,
                status: status.clone(),
            }),
        ));
        let mut cx = Cx::new(Box::new(|_, _| {}));
        let backend = dorobot_studio_core::api::mock::MockBackend::new();
        registry.select("periodic_active").unwrap();
        registry.sync(&mut cx, &context(&backend));
        assert_eq!(*status.lock().unwrap(), "loading");
        let (release, gate) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            gate.recv().unwrap();
            sender.send("ready").unwrap();
            SignalToUI::set_ui_signal();
        });
        release.send(()).unwrap();
        worker.join().unwrap();
        // Same SDK route called by host handle_timer; no actions or direct panel.sync.
        assert!(registry.sync_periodic(&mut cx, &context(&backend)));
        assert_eq!(*status.lock().unwrap(), "ready");
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    struct Factory(PluginDescriptor);
    impl StudioPlugin for Factory {
        fn descriptor(&self) -> PluginDescriptor {
            self.0
        }
        fn register(&self, _: &mut ScriptVm) {}
        fn create(&self, _: &str, _: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
            Err("Not needed by navigation fixture".into())
        }
    }
    struct Panel {
        destination: Option<String>,
        errors: Arc<Mutex<Vec<String>>>,
    }
    impl PluginPanel for Panel {
        fn root(&self) -> WidgetRef {
            WidgetRef::default()
        }
        fn sync(&mut self, _: &mut Cx, _: &PanelContext<'_>) {}
        fn handle_actions(&mut self, _: &mut Cx, _: &Actions, _: &mut dyn Backend) -> bool {
            false
        }
        fn take_navigation(&mut self) -> Option<String> {
            self.destination.take()
        }
        fn on_navigation_error(&mut self, _: &mut Cx, message: &str) {
            self.errors.lock().unwrap().push(message.into());
        }
    }
    fn fixture() -> (PluginRegistry, Arc<Mutex<Vec<String>>>) {
        let mut registry = PluginRegistry::default();
        for (id, panel) in [
            ("navigation.source", "navigation_source"),
            ("navigation.target", "navigation_target"),
        ] {
            registry
                .register(Box::new(Factory(PluginDescriptor {
                    id,
                    title: id,
                    api_version: API_VERSION,
                    panels: if panel == "navigation_source" {
                        &[PanelDescriptor {
                            id: "navigation_source",
                            title: "Source",
                            legacy_screen: None,
                        }]
                    } else {
                        &[PanelDescriptor {
                            id: "navigation_target",
                            title: "Target",
                            legacy_screen: None,
                        }]
                    },
                })))
                .unwrap();
        }
        let errors = Arc::new(Mutex::new(Vec::new()));
        registry.mounted.push(MountedPanel {
            owner: "navigation.source",
            descriptor: PanelDescriptor {
                id: "navigation_source",
                title: "Source",
                legacy_screen: None,
            },
            instance: Box::new(Panel {
                destination: Some("navigation_target".into()),
                errors: errors.clone(),
            }),
            visible: true,
        });
        registry.select("navigation_source").unwrap();
        (registry, errors)
    }
    #[test]
    fn visible_panel_navigation_uses_the_existing_registry_selection() {
        let (mut registry, errors) = fixture();
        let mut cx = Cx::new(Box::new(|_, _| {}));
        let mut backend = dorobot_studio_core::api::mock::MockBackend::new();
        assert!(registry.handle_actions(&mut cx, &[], &mut backend));
        assert_eq!(registry.selected(), Some("navigation_target"));
        assert!(errors.lock().unwrap().is_empty());
    }
    #[test]
    fn disabled_target_is_rejected_and_the_source_receives_the_reason() {
        let (mut registry, errors) = fixture();
        registry.plugins[1].enabled = false;
        let mut cx = Cx::new(Box::new(|_, _| {}));
        let mut backend = dorobot_studio_core::api::mock::MockBackend::new();
        assert!(registry.handle_actions(&mut cx, &[], &mut backend));
        assert_eq!(registry.selected(), Some("navigation_source"));
        assert_eq!(errors.lock().unwrap().len(), 1);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PluginDescriptor {
    pub id: &'static str,
    pub title: &'static str,
    pub api_version: u32,
    pub panels: &'static [PanelDescriptor],
}

pub struct PanelContext<'a> {
    pub backend: &'a dyn Backend,
    pub language: dorobot_studio_core::i18n::Language,
    pub rig_editing: bool,
    pub show_help: bool,
    pub show_details: bool,
    pub live_controls: bool,
}

/// 描述与工厂不持有界面状态；每次 create 返回独立实例。
pub trait StudioPlugin {
    fn descriptor(&self) -> PluginDescriptor;
    fn register(&self, vm: &mut ScriptVm);
    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String>;
    /// Release plugin-owned presentation resources when Studio itself exits.
    /// Page visibility continues to use `PluginPanel::on_disable` independently.
    fn on_shutdown(&self) {}
    fn can_disable(&self, _backend: &dyn Backend) -> Result<(), String> {
        Ok(())
    }
    /// 是否在侧栏工具箱里给这个插件留一个条目。默认留。
    ///
    /// D-091：节点状态的日常入口是宿主底部状态条（D-089），侧栏不再重复一条。
    /// 这个开关只影响侧栏按钮——插件照旧注册、面板照旧可以创建，否则底部的
    /// 「详情」就点不进去了（缓存详情与离线历史导入都在那个面板里）。
    ///
    /// 放在 trait 上而不是 [`PluginDescriptor`] 里，是因为描述符是公开结构体：
    /// 给它加字段会让所有既有第三方插件的初始化代码编译失败。
    fn show_in_toolbox(&self) -> bool {
        true
    }
}

pub trait PluginPanel {
    fn root(&self) -> WidgetRef;
    /// Re-evaluate the view template under the current stylesheet, without
    /// constructing a panel or restarting its services. Existing plugins can
    /// keep the default; dynamic views with framework controls supply the same
    /// pure template used by their constructor.
    fn reapply_source(&self, _vm: &mut ScriptVm) -> Option<ScriptValue> {
        None
    }
    /// Refresh this existing view and, for composite panels, their mounted views.
    fn reapply(&mut self, vm: &mut ScriptVm) {
        reapply_panel_view(self, vm);
    }
    fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>);
    /// Opt into the host's existing timer to receive asynchronous state and locale updates.
    /// Hidden, unmounted and disabled panels are never periodically synchronized.
    fn wants_periodic_sync(&self) -> bool {
        false
    }
    fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions, backend: &mut dyn Backend)
        -> bool;
    fn on_disable(&mut self, _cx: &mut Cx) {}
    /// Clean up resources owned by this mounted panel when Studio exits.
    fn on_shutdown(&mut self) {}
    /// Optional cross-panel navigation, consumed after the current action pass.
    /// The registry still validates ownership and plugin enablement.
    fn take_navigation(&mut self) -> Option<String> {
        None
    }
    fn on_navigation_error(&mut self, _cx: &mut Cx, _message: &str) {}
    fn visible_in(&self, _context: &PanelContext<'_>) -> Option<bool> {
        None
    }
    /// 面板是否需要在宿主定时器里被额外 `sync` 一次。
    ///
    /// 宿主默认只在用户操作、换屏或少数指定面板上调 `sync`；有自带后台读取
    /// （例如实时日志订阅）的面板用它申请周期刷新。返回 `false` 时宿主完全不
    /// 额外调用，因此实现必须便宜，且只在确实有新内容时返回 `true`。
    fn wants_frame(&self) -> bool {
        false
    }
}

/// Apply a panel's fresh view template without reconstructing its Rust state.
/// ScriptReapply preserves typed text, selection, visibility and dynamic children.
/// Composite panels use this for themselves and forward reapply to their children.
pub fn reapply_panel_view<P: PluginPanel + ?Sized>(panel: &P, vm: &mut ScriptVm) {
    let mut root = panel.root();
    let value = panel.reapply_source(vm).or_else(|| {
        let source = root.script_source();
        (source != ScriptObject::ZERO).then(|| source.into())
    });
    if let Some(value) = value {
        root.script_apply(vm, &Apply::ScriptReapply, &mut Scope::empty(), value);
    }
}

struct RegisteredPlugin {
    factory: Box<dyn StudioPlugin>,
    enabled: bool,
}
struct MountedPanel {
    owner: &'static str,
    descriptor: PanelDescriptor,
    instance: Box<dyn PluginPanel>,
    visible: bool,
}

struct NavigationButton {
    widget: WidgetRef,
    id: LiveId,
    owner: &'static str,
    panel: Option<PanelDescriptor>,
}

#[derive(Default)]
pub struct PluginRegistry {
    plugins: Vec<RegisteredPlugin>,
    mounted: Vec<MountedPanel>,
    selected: Option<String>,
    toolbox_buttons: Vec<NavigationButton>,
    tab_buttons: Vec<NavigationButton>,
    recent_panels: std::collections::HashMap<&'static str, &'static str>,
}

impl PluginRegistry {
    pub fn shutdown(&mut self) {
        for panel in &mut self.mounted {
            panel.instance.on_shutdown();
        }
        for plugin in &self.plugins {
            plugin.factory.on_shutdown();
        }
    }
    pub fn register(&mut self, factory: Box<dyn StudioPlugin>) -> Result<(), String> {
        let descriptor = factory.descriptor();
        if descriptor.id.is_empty() || descriptor.api_version != API_VERSION {
            return Err(format!("插件标识或 API 版本无效：{}", descriptor.id));
        }
        if self
            .plugins
            .iter()
            .any(|p| p.factory.descriptor().id == descriptor.id)
        {
            return Err(format!("重复插件：{}", descriptor.id));
        }
        let mut seen = std::collections::HashSet::new();
        let mut screens = std::collections::HashSet::new();
        for panel in descriptor.panels {
            if panel.id.is_empty() || !seen.insert(panel.id) || self.panel_owner(panel.id).is_some()
            {
                return Err(format!("重复或无效面板：{}", panel.id));
            }
            if panel.legacy_screen.is_some_and(|screen| {
                !screens.insert(screen)
                    || self
                        .descriptors()
                        .iter()
                        .any(|d| d.panels.iter().any(|p| p.legacy_screen == Some(screen)))
            }) {
                return Err("已有插件拥有该页面".into());
            }
        }
        self.plugins.push(RegisteredPlugin {
            factory,
            enabled: true,
        });
        Ok(())
    }

    pub fn descriptors(&self) -> Vec<PluginDescriptor> {
        self.plugins
            .iter()
            .map(|p| p.factory.descriptor())
            .collect()
    }
    pub fn panel_owner(&self, panel: &str) -> Option<&'static str> {
        self.descriptors()
            .into_iter()
            .find(|d| d.panels.iter().any(|p| p.id == panel))
            .map(|d| d.id)
    }
    pub fn enabled(&self, plugin: &str) -> bool {
        self.plugins
            .iter()
            .any(|p| p.enabled && p.factory.descriptor().id == plugin)
    }
    pub fn set_enabled(
        &mut self,
        plugin: &str,
        enabled: bool,
        backend: &dyn Backend,
    ) -> Result<(), String> {
        let index = self
            .plugins
            .iter()
            .position(|p| p.factory.descriptor().id == plugin)
            .ok_or_else(|| format!("未知插件：{plugin}"))?;
        if !enabled && self.plugins[index].enabled {
            self.plugins[index].factory.can_disable(backend)?;
        }
        self.plugins[index].enabled = enabled;
        if !enabled
            && self
                .selected
                .as_deref()
                .is_some_and(|id| self.panel_owner(id) == Some(plugin))
        {
            self.selected = None;
        }
        Ok(())
    }
    pub fn select(&mut self, panel: &str) -> Result<(), String> {
        let owner = self
            .panel_owner(panel)
            .ok_or_else(|| format!("未知面板：{panel}"))?;
        if !self.enabled(owner) {
            return Err(format!("插件已禁用：{owner}"));
        }
        self.selected = Some(panel.into());
        Ok(())
    }
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// 当前面板是否在等宿主再给它一帧（见 [`PluginPanel::wants_frame`]）。
    ///
    /// 只问被选中且可见的面板：隐藏面板不刷，避免后台空转。
    pub fn wants_frame(&self) -> bool {
        self.mounted
            .iter()
            .find(|panel| panel.visible && Some(panel.descriptor.id) == self.selected.as_deref())
            .is_some_and(|panel| panel.instance.wants_frame())
    }
    pub fn follow_navigation(&mut self) {
        self.selected = None;
    }
    pub fn screen_available(&self, screen: Screen) -> bool {
        self.descriptors()
            .iter()
            .find(|d| d.panels.iter().any(|p| p.legacy_screen == Some(screen)))
            .is_none_or(|d| self.enabled(d.id))
    }
    pub fn register_widgets(&self, vm: &mut ScriptVm) {
        for plugin in &self.plugins {
            plugin.factory.register(vm);
        }
    }
    pub fn create_instance(
        &self,
        panel: &str,
        vm: &mut ScriptVm,
    ) -> Result<Box<dyn PluginPanel>, String> {
        let owner = self
            .panel_owner(panel)
            .ok_or_else(|| format!("未知面板：{panel}"))?;
        if !self.enabled(owner) {
            return Err(format!("插件已禁用：{owner}"));
        }
        self.plugins
            .iter()
            .find(|p| p.factory.descriptor().id == owner)
            .unwrap()
            .factory
            .create(panel, vm)
    }

    /// 将默认实例挂到已有容器；保留旧页面标识以兼容布局与验收工具。
    pub fn mount(&mut self, cx: &mut Cx, container: &WidgetRef) -> Result<(), String> {
        let descriptors = self.descriptors();
        for plugin in descriptors {
            for descriptor in plugin.panels {
                if let Some(mounted) = self
                    .mounted
                    .iter()
                    .find(|p| p.descriptor.id == descriptor.id)
                {
                    let id = LiveId::from_str(descriptor.id);
                    let mut parent = container
                        .borrow_mut::<View>()
                        .ok_or("插件挂载点不是 View")?;
                    if !parent.children.iter().any(|(child, _)| *child == id) {
                        parent.children.push((id, mounted.instance.root()));
                    }
                    continue;
                }
                // 禁用只控制可用性；仍创建界面以便当前进程中重新启用。
                let factory = &self
                    .plugins
                    .iter()
                    .find(|p| p.factory.descriptor().id == plugin.id)
                    .unwrap()
                    .factory;
                let instance = cx.with_vm(|vm| factory.create(descriptor.id, vm))?;
                let widget = instance.root();
                if widget.is_empty() {
                    return Err(format!("插件未创建界面：{}", descriptor.id));
                }
                let mut parent = container
                    .borrow_mut::<View>()
                    .ok_or("插件挂载点不是 View")?;
                if parent
                    .children
                    .iter()
                    .any(|(id, _)| *id == LiveId::from_str(descriptor.id))
                {
                    return Err(format!("面板挂载点已占用：{}", descriptor.id));
                }
                widget.set_visible(cx, false);
                parent
                    .children
                    .push((LiveId::from_str(descriptor.id), widget));
                self.mounted.push(MountedPanel {
                    owner: plugin.id,
                    descriptor: *descriptor,
                    instance,
                    visible: false,
                });
            }
        }
        cx.widget_tree_mark_dirty(container.widget_uid());
        container.redraw(cx);
        Ok(())
    }

    /// 侧栏仅显示插件；其面板由右侧顶部标签栏呈现。
    pub fn mount_toolbox(&mut self, cx: &mut Cx, container: &WidgetRef) -> Result<(), String> {
        // 先问一遍工厂（只读），再建按钮：`toolbox_buttons` 要可变借用。
        let wanted: Vec<PluginDescriptor> = self
            .plugins
            .iter()
            .filter(|plugin| plugin.factory.show_in_toolbox())
            .map(|plugin| plugin.factory.descriptor())
            .collect();
        for descriptor in wanted {
            if self
                .toolbox_buttons
                .iter()
                .any(|b| b.owner == descriptor.id)
            {
                continue;
            }
            let widget = cx.with_vm(|vm| {
                let value = Self::navigation_source(vm, false);
                WidgetRef::script_from_value(vm, value)
            });
            widget.set_text(cx, descriptor.title);
            self.toolbox_buttons.push(NavigationButton {
                widget,
                id: LiveId::from_str(&format!("toolbox_{}", descriptor.id)),
                owner: descriptor.id,
                panel: None,
            });
        }
        Self::mount_navigation(cx, container, &self.toolbox_buttons)
    }

    pub fn mount_tabs(&mut self, cx: &mut Cx, container: &WidgetRef) -> Result<(), String> {
        for plugin in self.descriptors() {
            for descriptor in plugin.panels {
                if self
                    .tab_buttons
                    .iter()
                    .any(|b| b.panel.is_some_and(|p| p.id == descriptor.id))
                {
                    continue;
                }
                let widget = cx.with_vm(|vm| {
                    let value = Self::navigation_source(vm, true);
                    WidgetRef::script_from_value(vm, value)
                });
                widget.set_text(cx, descriptor.title);
                widget.set_visible(cx, false);
                self.tab_buttons.push(NavigationButton {
                    widget,
                    id: LiveId::from_str(&format!("plugin_tab_{}", descriptor.id)),
                    owner: plugin.id,
                    panel: Some(*descriptor),
                });
            }
        }
        Self::mount_navigation(cx, container, &self.tab_buttons)
    }

    fn navigation_source(vm: &mut ScriptVm, tab: bool) -> ScriptValue {
        if tab {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.ux.WorkspaceTab{}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.ux.SidebarButton{}
            })
        }
    }

    fn mount_navigation(
        cx: &mut Cx,
        container: &WidgetRef,
        buttons: &[NavigationButton],
    ) -> Result<(), String> {
        let mut parent = container
            .borrow_mut::<View>()
            .ok_or("导航挂载点不是 View")?;
        for button in buttons {
            if !parent.children.iter().any(|(id, _)| *id == button.id) {
                parent.children.push((button.id, button.widget.clone()));
            }
        }
        drop(parent);
        cx.widget_tree_mark_dirty(container.widget_uid());
        container.redraw(cx);
        Ok(())
    }
    pub fn toolbox_selection(&self, _cx: &mut Cx, actions: &Actions) -> Option<PanelDescriptor> {
        let owner = self
            .toolbox_buttons
            .iter()
            .find(|b| self.enabled(b.owner) && b.widget.as_button().clicked(actions))?
            .owner;
        let plugin = self.descriptors().into_iter().find(|d| d.id == owner)?;
        plugin
            .panels
            .iter()
            .find(|p| self.recent_panels.get(owner) == Some(&p.id))
            .or_else(|| plugin.panels.first())
            .copied()
    }

    pub fn tab_selection(&self, actions: &Actions) -> Option<PanelDescriptor> {
        self.tab_buttons
            .iter()
            .find(|b| {
                self.enabled(b.owner) && b.widget.visible() && b.widget.as_button().clicked(actions)
            })
            .and_then(|b| b.panel)
    }

    pub fn active_panel(&self, screen: Screen) -> Option<PanelDescriptor> {
        self.descriptors()
            .into_iter()
            .filter(|d| self.enabled(d.id))
            .flat_map(|d| d.panels.iter().copied())
            .find(|p| match self.selected() {
                Some(id) => p.id == id,
                None => p.legacy_screen == Some(screen),
            })
    }

    pub fn active_plugin(&self, screen: Screen) -> Option<PluginDescriptor> {
        let panel = self.active_panel(screen)?;
        self.descriptors()
            .into_iter()
            .find(|d| d.panels.iter().any(|p| p.id == panel.id))
    }

    pub fn sync_navigation(&mut self, cx: &mut Cx, screen: Screen) {
        let active = self.active_panel(screen);
        let owner = active.and_then(|p| self.panel_owner(p.id));
        if let (Some(owner), Some(panel)) = (owner, active) {
            self.recent_panels.insert(owner, panel.id);
        }
        let light = dorobot_studio_core::ui::frame::light_mode();
        for button in &self.toolbox_buttons {
            button
                .widget
                .as_button()
                .set_enabled(cx, self.enabled(button.owner));
            dorobot_studio_core::ui::frame::sync_nav_button(
                cx,
                &button.widget,
                owner == Some(button.owner),
                light,
            );
        }
        for button in &self.tab_buttons {
            button.widget.set_visible(cx, owner == Some(button.owner));
            dorobot_studio_core::ui::frame::sync_nav_button(
                cx,
                &button.widget,
                active.is_some_and(|p| button.panel.is_some_and(|tab| tab.id == p.id)),
                light,
            );
        }
    }

    /// Re-bake dynamic templates in the new style while retaining panel state.
    pub fn reapply(&mut self, cx: &mut Cx) {
        cx.with_vm(|vm| {
            for panel in &mut self.mounted {
                panel.instance.reapply(vm);
            }
            for (buttons, tab) in [(&self.toolbox_buttons, false), (&self.tab_buttons, true)] {
                for button in buttons {
                    let mut widget = button.widget.clone();
                    let value = Self::navigation_source(vm, tab);
                    widget.script_apply(vm, &Apply::ScriptReapply, &mut Scope::empty(), value);
                }
            }
        });
    }

    pub fn wants_periodic_sync(&self) -> bool {
        self.mounted.iter().any(|panel| {
            panel.visible
                && self.enabled(panel.owner)
                && self
                    .selected
                    .as_ref()
                    .is_none_or(|selected| selected == panel.descriptor.id)
                && panel.instance.wants_periodic_sync()
        })
    }
    /// This is the shared timer route, not a new timer or background service.
    pub fn sync_periodic(&mut self, cx: &mut Cx, context: &PanelContext<'_>) -> bool {
        if !self.wants_periodic_sync() {
            return false;
        }
        self.sync(cx, context);
        true
    }
    pub fn sync(&mut self, cx: &mut Cx, context: &PanelContext<'_>) {
        let enabled: Vec<_> = self
            .plugins
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.factory.descriptor().id)
            .collect();
        for panel in &mut self.mounted {
            let active = enabled.contains(&panel.owner)
                && match &self.selected {
                    Some(selected) => selected == panel.descriptor.id,
                    None => panel.instance.visible_in(context).unwrap_or(
                        panel.descriptor.legacy_screen == Some(context.backend.screen()),
                    ),
                };
            if panel.visible && !active {
                panel.instance.on_disable(cx);
            }
            panel.visible = active;
            panel.instance.root().set_visible(cx, active);
            if active {
                panel.instance.sync(cx, context);
            }
        }
    }
    pub fn handle_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
    ) -> bool {
        let mut changed = false;
        let mut navigation = None;
        for (index, panel) in self.mounted.iter_mut().enumerate() {
            if panel.visible {
                changed |= panel.instance.handle_actions(cx, actions, backend);
                if let Some(destination) = panel.instance.take_navigation() {
                    navigation = Some((index, destination));
                }
            }
        }
        if let Some((source, destination)) = navigation {
            if let Err(message) = self.select(&destination) {
                self.mounted[source]
                    .instance
                    .on_navigation_error(cx, &message);
            }
            changed = true;
        }
        changed
    }
}
