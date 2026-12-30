//! Page-local desktop controls. The host's theme and application chrome stay untouched.
use makepad_widgets::*;

// Canonical palette constants driven into production theme/tone helpers and verified by Gate B S4.
pub const COLOR_PRIMARY_BG: u32 = 0x2563EB;
pub const COLOR_DARK_PRIMARY_BG: u32 = 0x2563EB;
pub const COLOR_PRIMARY_FG: u32 = 0xFFFFFF;
pub const COLOR_SOFT_DANGER_LIGHT_FG: u32 = 0x9D1C13;
pub const COLOR_SOFT_DANGER_DARK_FG: u32 = 0xFFC3BF;
pub const COLOR_LIGHT_CARD_BG: u32 = 0xFFFFFF;
pub const COLOR_LIGHT_CANVAS_BG: u32 = 0xF6F7F9;
pub const COLOR_DARK_CANVAS_BG: u32 = 0x0D1117;
pub const COLOR_LIGHT_CARD_BORDER: u32 = 0xE2E6ED;
pub const COLOR_DARK_CARD_BORDER: u32 = 0x2A313C;
pub const COLOR_LIGHT_SELECTED_CARD_BG: u32 = 0xEFF6FF;
pub const COLOR_LIGHT_SELECTED_CARD_BORDER: u32 = 0x2563EB;
pub const COLOR_DARK_SELECTED_CARD_BG: u32 = 0x1A2A44;
pub const COLOR_DARK_SELECTED_CARD_BORDER: u32 = 0x3B82F6;
pub const COLOR_LIGHT_SUBSURFACE_BG: u32 = 0xF1F3F6;
pub const COLOR_DARK_SUBSURFACE_BG: u32 = 0x1C222B;
pub const COLOR_LIGHT_VIEWPORT_BG: u32 = 0xE8ECF2;
pub const COLOR_DARK_VIEWPORT_BG: u32 = 0x181C22;
pub const COLOR_LIGHT_CHECKBOX_BG: u32 = 0xFFFFFF;
pub const COLOR_LIGHT_CHECKBOX_BORDER: u32 = 0x5B6575;
pub const COLOR_DARK_CHECKBOX_BG: u32 = 0x161B22;
pub const COLOR_DARK_CHECKBOX_BORDER: u32 = 0x8692A6;
pub const COLOR_LIGHT_BTN_BG: u32 = 0xF7F9FC;
pub const COLOR_LIGHT_BTN_BORDER: u32 = 0x768295;
pub const COLOR_LIGHT_BTN_DISABLED_BG: u32 = 0xD5DAE2;
pub const COLOR_LIGHT_BTN_DISABLED_BORDER: u32 = 0x97A1AF;
pub const COLOR_LIGHT_BTN_DISABLED_FG: u32 = 0x525C6A;
pub const COLOR_LIGHT_TEXT: u32 = 0x111827;
#[allow(dead_code)]
pub const COLOR_LIGHT_SECONDARY_TEXT: u32 = 0x434D5B;
pub const COLOR_LIGHT_MUTED_TEXT: u32 = 0x5D6878;
pub const COLOR_DARK_CARD_BG: u32 = 0x161B22;
pub const COLOR_DARK_BTN_BG: u32 = 0x242B36;
pub const COLOR_DARK_BTN_BORDER: u32 = 0x7B8798;
pub const COLOR_DARK_TEXT: u32 = 0xE6EDF3;
#[allow(dead_code)]
pub const COLOR_DARK_SECONDARY_TEXT: u32 = 0xB0BAC7;
pub const COLOR_DARK_MUTED_TEXT: u32 = 0x8B949E;

// DropDown / PopupMenuFlat palette (G55, WCAG 2.2 AA >= 4.5:1 text & >= 3.0:1 border).
#[cfg(test)]
pub const COLOR_POPUP_LIGHT_BG: u32 = 0xFFFFFF;
#[cfg(test)]
pub const COLOR_POPUP_LIGHT_BORDER: u32 = 0x7A8494;
#[cfg(test)]
pub const COLOR_POPUP_LIGHT_HOVER_BG: u32 = 0xEBF2FC;
#[cfg(test)]
pub const COLOR_POPUP_LIGHT_HOVER_FG: u32 = 0x163E7A;
#[cfg(test)]
pub const COLOR_POPUP_DARK_BG: u32 = 0x232831;
#[cfg(test)]
pub const COLOR_POPUP_DARK_BORDER: u32 = 0x5A6577;
#[cfg(test)]
pub const COLOR_POPUP_DARK_HOVER_BG: u32 = 0x323B49;
#[cfg(test)]
pub const COLOR_POPUP_DARK_HOVER_FG: u32 = 0xFFFFFF;

// PICO 4 zero-scan short-URL & 6-digit PIN highlight card palette (WCAG 2.2 AA >= 4.5:1).
#[cfg(test)]
pub const COLOR_PAIR_LIGHT_BG: u32 = 0xEDF4FF;
#[cfg(test)]
pub const COLOR_PAIR_LIGHT_BORDER: u32 = 0x2557A7;
#[cfg(test)]
pub const COLOR_PAIR_LIGHT_FG: u32 = 0x102A54;
#[cfg(test)]
pub const COLOR_PAIR_DARK_BG: u32 = 0x16243A;
#[cfg(test)]
pub const COLOR_PAIR_DARK_BORDER: u32 = 0x4A8AF4;
#[cfg(test)]
pub const COLOR_PAIR_DARK_FG: u32 = 0xEAF2FF;

// StatusChip / StatusBanner 4-tone semantic palettes (wired into set_chip_tone / set_banner_tone).
pub const STATUS_LIGHT_BG: [u32; 4] = [0xE6E8EB, 0xE3F5EC, 0xFFF3D6, 0xFDE7EA];
pub const STATUS_LIGHT_BORDER: [u32; 4] = [0x7B8491, 0x1E6F43, 0x9A6100, 0xB42318];
pub const STATUS_LIGHT_FG: [u32; 4] = [0x20242A, 0x115230, 0x7A4B00, 0x8F1821];
pub const STATUS_DARK_BG: [u32; 4] = [0x323842, 0x183828, 0x3D2E14, 0x4A1D22];
pub const STATUS_DARK_BORDER: [u32; 4] = [0x7B8798, 0x2E8B57, 0xD99026, 0xE04E5A];
pub const STATUS_DARK_FG: [u32; 4] = [0xECEFF4, 0x7FE0AA, 0xFFD080, 0xFFA3AB];

fn hex_vec4(rgb: u32) -> Vec4 {
    vec4(
        ((rgb >> 16) & 0xFF) as f32 / 255.0,
        ((rgb >> 8) & 0xFF) as f32 / 255.0,
        (rgb & 0xFF) as f32 / 255.0,
        1.0,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScenePointerKind {
    Down,
    Move,
    Up,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneEditorKey {
    Grab,
    Rotate,
    Scale,
    AxisX,
    AxisY,
    AxisZ,
    NudgePos { fine: bool },
    NudgeNeg { fine: bool },
    Confirm,
    Cancel,
    Undo,
    Redo,
    Duplicate,
    FocusSelected,
    ViewFront,
    ViewRight,
    ViewTop,
    ViewIso,
}

#[derive(Clone, Debug, Default)]
pub enum RoboticsPageAction {
    #[default]
    None,
    GlobalEstop,
    ToggleHelp,
    CapturePrimarySpace,
    CaptureMarkStep,
    CaptureAcceptNext,
    DataStepBack,
    DataStepForward,
    DataSetTrimIn,
    DataSetTrimOut,
    DataToggleEnable,
    DrainTaskIntents,
    ConfirmRecoverPrompt(String),
    SceneEditorKey(SceneEditorKey),
    SceneEditorPointer { kind: ScenePointerKind, abs: DVec2, secondary: bool, shift: bool },
}

fn any_text_input_focused(cx: &Cx, root: &View) -> bool {
    let focused = cx.key_focus();
    if focused.is_empty() {
        return false;
    }
    let mut found = Vec::new();
    for (_, child) in &root.children {
        found.push(child.clone());
    }
    let mut idx = 0;
    while idx < found.len() {
        let node = found[idx].clone();
        if node.borrow::<TextInput>().is_some() && node.area() == focused {
            return true;
        }
        node.try_children(&mut |_, child| found.push(child));
        idx += 1;
    }
    false
}

// The host installs a new sheet before its asynchronous ScriptReapply. Track
// that later pass independently of the sheet name so it cannot erase local
// colors, dynamic picker labels or selected tabs without a subsequent refresh.
#[derive(Script, Widget)]
pub struct RoboticsPage {
    #[deref]
    view: View,
    #[rust]
    generation: u64,
    #[rust]
    appearance: Option<bool>,
    #[rust]
    estop_tracker: crate::real_teleop_ui::estop_surface::EstopPreemptTracker,
}
impl RoboticsPage {
    pub(crate) fn push_child(&mut self, id: LiveId, child: WidgetRef) {
        self.view.children.push((id, child));
    }
    pub(crate) fn clear_children(&mut self) {
        self.view.children.clear();
    }
}
impl ScriptHook for RoboticsPage {
    fn on_after_apply(
        &mut self,
        _vm: &mut ScriptVm,
        _apply: &Apply,
        _scope: &mut Scope,
        _value: ScriptValue,
    ) {
        self.generation = self.generation.wrapping_add(1);
    }
}
impl Widget for RoboticsPage {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        match event {
            Event::Shutdown => crate::shutdown(),
            Event::WindowClosed(ev) if ev.window_id == CxWindowPool::id_zero() => {
                crate::shutdown();
            }
            _ => {}
        }
        // Global safety stop hotkey MUST work even over open modals, menus, or focused inputs.
        // Raw pointer preemption on E-STOP fires on MouseDown / TouchStart BEFORE modal/menu handling.
        // Never bind bare Escape (reserved for viewport drag/zoom cancellation).
        let mut estop_rects = Vec::with_capacity(2);
        if self.view.widget(cx, ids!(robotics_real_estop_bar)).visible() {
            let btn = self.view.button(cx, ids!(real_estop_btn));
            let area = btn.area();
            if btn.visible() && area.is_valid(cx) {
                estop_rects.push(area.clipped_rect(cx));
            }
        }
        {
            let btn = self.view.button(cx, ids!(robotics_global_estop));
            let area = btn.area();
            if btn.visible() && area.is_valid(cx) {
                estop_rects.push(area.clipped_rect(cx));
            }
        }
        let drawn_prompt = self
            .view
            .widget(cx, ids!(real_recover_hint))
            .borrow::<crate::real_teleop_ui::recover_hint::RecoverHint>()
            .and_then(|h| h.drawn_prompt());
        self.estop_tracker.drop_lifted_unseen(event);
        let (estop_pressed, confirmed_prompt) =
            self.estop_tracker
                .follow(cx, event, &estop_rects, drawn_prompt);
        if estop_pressed {
            let modal = self.view.widget(cx, ids!(robotics_confirm));
            if modal.as_modal().is_open() {
                modal.as_modal().close(cx);
            }
            let menu = self.view.widget(cx, ids!(robotics_actions_menu));
            if menu.as_menu_layer().is_open() {
                menu.as_menu_layer().close(cx);
            }
            cx.widget_action(self.widget_uid(), RoboticsPageAction::GlobalEstop);
            return;
        }
        if let Some(prompt) = confirmed_prompt {
            cx.widget_action(
                self.widget_uid(),
                RoboticsPageAction::ConfirmRecoverPrompt(prompt),
            );
            return;
        }
        if let Event::KeyDown(key) = event {
            let is_estop = (key.key_code == KeyCode::Escape && key.modifiers.shift)
                || key.key_code == KeyCode::F12;
            if is_estop {
                cx.widget_action(self.widget_uid(), RoboticsPageAction::GlobalEstop);
                return;
            }
        }
        let modal = self.view.widget(cx, ids!(robotics_confirm));
        if modal.as_modal().is_open() {
            modal.handle_event(cx, event, scope);
            return;
        }
        let menu = self.view.widget(cx, ids!(robotics_actions_menu));
        if menu.as_menu_layer().is_open() {
            menu.handle_event(cx, event, scope);
            return;
        }
        let host_modal_open = dorobot_studio_core::whole_body::is_host_modal_open();
        if !host_modal_open {
            if let Event::KeyDown(key) = event {
            let se_vp = self.view.widget(cx, ids!(scene_editor_viewport));
            let scene_editor_active = !se_vp.is_empty() && se_vp.visible();
            if key.modifiers.control && key.key_code == KeyCode::KeyZ && scene_editor_active {
                let sk = if key.modifiers.shift {
                    SceneEditorKey::Redo
                } else {
                    SceneEditorKey::Undo
                };
                cx.widget_action(
                    self.widget_uid(),
                    RoboticsPageAction::SceneEditorKey(sk),
                );
                return;
            }
            if key.modifiers.control
                && !key.modifiers.shift
                && key.key_code == KeyCode::KeyY
                && scene_editor_active
            {
                cx.widget_action(
                    self.widget_uid(),
                    RoboticsPageAction::SceneEditorKey(SceneEditorKey::Redo),
                );
                return;
            }
            if key.modifiers.shift
                && !key.modifiers.control
                && !key.modifiers.alt
                && !key.modifiers.logo
                && key.key_code == KeyCode::KeyD
                && scene_editor_active
                && !any_text_input_focused(cx, &self.view)
            {
                cx.widget_action(
                    self.widget_uid(),
                    RoboticsPageAction::SceneEditorKey(SceneEditorKey::Duplicate),
                );
                return;
            }
            let no_mods = !key.modifiers.shift
                && !key.modifiers.control
                && !key.modifiers.alt
                && !key.modifiers.logo;
            if scene_editor_active && !any_text_input_focused(cx, &self.view) {
                let fine = key.modifiers.shift;
                let se_key = match key.key_code {
                    KeyCode::KeyG if no_mods => Some(SceneEditorKey::Grab),
                    KeyCode::KeyR if no_mods => Some(SceneEditorKey::Rotate),
                    KeyCode::KeyS if no_mods => Some(SceneEditorKey::Scale),
                    KeyCode::KeyX if no_mods => Some(SceneEditorKey::AxisX),
                    KeyCode::KeyY if no_mods => Some(SceneEditorKey::AxisY),
                    KeyCode::KeyZ if no_mods => Some(SceneEditorKey::AxisZ),
                    KeyCode::KeyF if no_mods => Some(SceneEditorKey::FocusSelected),
                    KeyCode::ArrowRight | KeyCode::ArrowUp => Some(SceneEditorKey::NudgePos { fine }),
                    KeyCode::ArrowLeft | KeyCode::ArrowDown => Some(SceneEditorKey::NudgeNeg { fine }),
                    KeyCode::ReturnKey if no_mods => Some(SceneEditorKey::Confirm),
                    KeyCode::Escape if no_mods => Some(SceneEditorKey::Cancel),
                    KeyCode::Key1 if no_mods => Some(SceneEditorKey::ViewFront),
                    KeyCode::Key3 if no_mods => Some(SceneEditorKey::ViewRight),
                    KeyCode::Key7 if no_mods => Some(SceneEditorKey::ViewTop),
                    KeyCode::Key0 if no_mods => Some(SceneEditorKey::ViewIso),
                    _ => None,
                };
                if let Some(sk) = se_key {
                    cx.widget_action(self.widget_uid(), RoboticsPageAction::SceneEditorKey(sk));
                    return;
                }
            }
            if no_mods && !any_text_input_focused(cx, &self.view) {
                match key.key_code {
                    KeyCode::F1 => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::ToggleHelp);
                        return;
                    }
                    KeyCode::Space => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::CapturePrimarySpace);
                        return;
                    }
                    KeyCode::KeyM => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::CaptureMarkStep);
                        return;
                    }
                    KeyCode::ReturnKey => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::CaptureAcceptNext);
                        return;
                    }
                    KeyCode::ArrowLeft => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::DataStepBack);
                        return;
                    }
                    KeyCode::ArrowRight => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::DataStepForward);
                        return;
                    }
                    KeyCode::KeyI => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::DataSetTrimIn);
                        return;
                    }
                    KeyCode::KeyO => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::DataSetTrimOut);
                        return;
                    }
                    KeyCode::KeyE => {
                        cx.widget_action(self.widget_uid(), RoboticsPageAction::DataToggleEnable);
                        return;
                    }
                    _ => {}
                }
            }
        }
        }
        if !host_modal_open {
            if let Event::MouseDown(md) = event {
            let se_vp = self.view.widget(cx, ids!(scene_editor_viewport));
            if se_vp.visible()
                && !md.modifiers.alt
                && !md.modifiers.control
                && se_vp.area().clipped_rect(cx).contains(md.abs)
            {
                cx.widget_action(
                    self.widget_uid(),
                    RoboticsPageAction::SceneEditorPointer {
                        kind: ScenePointerKind::Down,
                        abs: md.abs,
                        secondary: md.button.is_secondary(),
                        shift: md.modifiers.shift,
                    },
                );
            }
        } else if let Event::MouseMove(mm) = event {
            let se_vp = self.view.widget(cx, ids!(scene_editor_viewport));
            if se_vp.visible() && se_vp.area().clipped_rect(cx).contains(mm.abs) {
                cx.widget_action(
                    self.widget_uid(),
                    RoboticsPageAction::SceneEditorPointer {
                        kind: ScenePointerKind::Move,
                        abs: mm.abs,
                        secondary: false,
                        shift: mm.modifiers.shift,
                    },
                );
            }
        } else if let Event::MouseUp(mu) = event {
            let se_vp = self.view.widget(cx, ids!(scene_editor_viewport));
            if se_vp.visible() {
                cx.widget_action(
                    self.widget_uid(),
                    RoboticsPageAction::SceneEditorPointer {
                        kind: ScenePointerKind::Up,
                        abs: mu.abs,
                        secondary: mu.button.is_secondary(),
                        shift: mu.modifiers.shift,
                    },
                );
            }
        }
        }
        let position = match event {
            Event::MouseDown(pointer) => Some(pointer.abs),
            Event::Scroll(pointer) => Some(pointer.abs),
            Event::Pinch(pointer) => Some(pointer.abs),
            _ => None,
        };
        if let Some(position) = position {
            let mut visible = Vec::new();
            fn visit(node: &WidgetRef, visible: &mut Vec<WidgetRef>) {
                if !node.visible() { return; }
                visible.push(node.clone());
                node.try_children(&mut |_, child| visit(&child, visible));
            }
            for (_, child) in &self.view.children { visit(child, &mut visible); }
            for surface in visible.into_iter().rev() {
                if surface.borrow::<RoboticsFloatSurface>().is_some()
                    && surface.area().clipped_rect(cx).contains(position)
                {
                    surface.handle_event(cx, event, scope);
                    if let Event::Scroll(scroll) = event {
                        scroll.handled_x.set(true);
                        scroll.handled_y.set(true);
                    }
                    return;
                }
            }
        }
        self.view.handle_event(cx, event, scope);
    }
    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.view.draw_walk(cx, scope, walk)
    }
}

/// A bounded editor overlay. Empty space in a floating control surface must
/// not rotate or zoom the scene underneath it.
#[derive(Script, ScriptHook, Widget)]
pub struct RoboticsFloatSurface {
    #[deref]
    view: View,
}
impl Widget for RoboticsFloatSurface {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        self.view.handle_event(cx, event, scope);
        if let Event::Scroll(scroll) = event {
            if self.view.area().clipped_rect(cx).contains(scroll.abs) {
                scroll.handled_x.set(true);
                scroll.handled_y.set(true);
            }
        }
    }
    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.view.draw_walk(cx, scope, walk)
    }
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    use mod.text.*
    mod.widgets.robotics = {}
    mod.widgets.robotics.Page = #(RoboticsPage::register_widget(vm)) {
        width:Fill height:Fill flow:Down show_bg:true
        draw_bg +:{light:instance(1.0) pixel:fn(){return mix(#x0D1117,#xF6F7F9,self.light)}}
    }
    // Keep Inter first: CJK system faces contain Latin glyphs too and would
    // otherwise silently replace English text after asynchronous font lookup.
    // These local fallbacks retain the platform's native CJK UI face.
    mod.widgets.robotics.Text=mod.theme.font_regular{
        line_spacing:1.35
        font_family:FontFamily{
            latin := mod.theme.font_regular.font_family.latin
            pingfang := FontMember{system:"PingFang SC" weight:400.0}
            yahei_ui := FontMember{system:"Microsoft YaHei UI" weight:400.0}
            yahei := FontMember{system:"Microsoft YaHei" weight:400.0}
            noto := FontMember{system:"Noto Sans CJK SC" weight:400.0}
        }
    }
    mod.widgets.robotics.Heading=mod.theme.font_bold{
        line_spacing:1.2
        font_family:FontFamily{
            latin := mod.theme.font_bold.font_family.latin
            pingfang := FontMember{system:"PingFang SC" weight:600.0}
            yahei_ui := FontMember{system:"Microsoft YaHei UI" weight:600.0}
            yahei := FontMember{system:"Microsoft YaHei" weight:600.0}
            noto := FontMember{system:"Noto Sans CJK SC" weight:600.0}
        }
    }
    mod.widgets.robotics.Card=mod.widgets.robotics.Page{width:Fill height:Fit flow:Down padding:Inset{left:16.0 right:16.0 top:14.0 bottom:14.0} spacing:8.0 show_bg:true draw_bg +:{
        selected:instance(0.0)
        pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,6.0)
            let base_bg=mix(#x161B22,#xFFFFFF,self.light)
            let sel_bg=mix(#x1A2A44,#xEFF6FF,self.light)
            let base_bd=mix(#x2A313C,#xE2E6ED,self.light)
            let sel_bd=mix(#x3B82F6,#x2563EB,self.light)
            sdf.fill_keep(mix(base_bg,sel_bg,self.selected))
            sdf.stroke(mix(base_bd,sel_bd,self.selected),1.0+self.selected*0.5)
            return sdf.result
        }
    }}
    mod.widgets.robotics.SubCard=mod.widgets.robotics.Page{width:Fill height:Fit flow:Down padding:Inset{left:12.0 right:12.0 top:10.0 bottom:10.0} spacing:6.0 show_bg:true draw_bg +:{pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
        sdf.fill_keep(mix(#x1C222B,#xF1F3F6,self.light))
        sdf.stroke(mix(#x2A313C,#xE2E6ED,self.light),1.0)
        return sdf.result
    }}}
    mod.widgets.robotics.InspectorDrawer=mod.widgets.robotics.Page{width:388 height:Fill flow:Down padding:Inset{left:16.0 right:16.0 top:14.0 bottom:14.0} spacing:10.0 show_bg:true draw_bg +:{pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,6.0)
        sdf.fill_keep(mix(#x161B22,#xFFFFFF,self.light))
        sdf.stroke(mix(#x2A313C,#xE2E6ED,self.light),1.0)
        return sdf.result
    }}}
    mod.widgets.robotics.ContextBreadcrumbBar=mod.widgets.robotics.Page{width:Fill height:Fit min_height:42 flow:Right padding:Inset{left:12.0 right:12.0 top:6.0 bottom:6.0} spacing:8.0 align:Align{y:0.5} show_bg:true draw_bg +:{pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,6.0)
        sdf.fill_keep(mix(#x161B22,#xFFFFFF,self.light))
        sdf.stroke(mix(#x2A313C,#xE2E6ED,self.light),1.0)
        return sdf.result
    }}}
    mod.widgets.robotics.PairHighlightCard=mod.widgets.robotics.Page{width:Fill height:Fit flow:Down padding:Inset{left:10.0 right:10.0 top:8.0 bottom:8.0} spacing:4.0 show_bg:true draw_bg +:{pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
        sdf.fill_keep(mix(#x16243A,#xEDF4FF,self.light))
        sdf.stroke(mix(#x4A8AF4,#x2557A7,self.light),1.5)
        return sdf.result
    }}}
    mod.widgets.robotics.PillRail=mod.widgets.robotics.Page{width:Fill height:Fit flow:Right{wrap:true} padding:3.0 spacing:3.0 show_bg:true draw_bg +:{pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
        sdf.fill_keep(mix(#x1C2128,#xE2E7EE,self.light))
        sdf.stroke(mix(#x2F3744,#xD2DAE4,self.light),1.0)
        return sdf.result
    }}}
    mod.widgets.robotics.FloatSurface=#(RoboticsFloatSurface::register_widget(vm)){
        width:Fit height:Fit flow:Right padding:6 spacing:6 cursor:MouseCursor.Default show_bg:true
        draw_bg +:{light:instance(1.0) pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,6.0)
            sdf.fill_keep(mix(#x181C23EB,#xFFFFFFEB,self.light))
            sdf.stroke(mix(#x334155,#xCBD5E1,self.light),1.0)
            return sdf.result
        }}
    }
    mod.widgets.robotics.Action=mod.widgets.nx.NxBtn{height:32 min_height:32 min_width:32 margin:0.0 align:Align{x:0.5 y:0.5} padding:Inset{left:12 right:12 top:0 bottom:0}
        draw_text +:{temp_y_shift:0.0 ink_centered:true text_style:mod.widgets.robotics.Text{font_size:10.5} get_color:fn(){return mix(mix(mix(#xEEF2F7,#x1A202C,self.light),#xFFFFFF,self.on),mix(#x7A8390,#x525C6A,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            let base=mix(#x2B323D,#xF7F9FC,self.light)
            let hovered=mix(#x242B36,#xE9EDF2,self.light)
            let pressed=mix(#x202630,#xDCE6F2,self.light)
            let fill=mix(mix(base,hovered,self.hover),pressed,self.down)
            sdf.fill_keep(mix(mix(fill,#x2557A7,self.on),mix(#x232830,#xD5DAE2,self.light),self.disabled))
            let selected_edge=mix(#x6093D0,#x1D4687,self.light)
            let base_edge=mix(#x7B8798,#x7A8494,self.light)
            let dis_edge=mix(#x454C56,#x97A1AF,self.light)
            let edge=mix(mix(base_edge,selected_edge,self.on),dis_edge,self.disabled)
            let focus_color=mix(#x60A5FA,#x2557A7,self.light)
            sdf.stroke(mix(edge,focus_color,self.focus),1.0+0.75*self.focus)
            return sdf.result
        }}
        animator +:{hover +:{
            off +:{from:{all:Forward{duration:0.12}}}
            on +:{from:{all:Forward{duration:0.12}} apply:{draw_bg:{down:0.0 hover:1.0} draw_text:{down:0.0 hover:1.0}}}
            down +:{from:{all:Forward{duration:0.08}}}
        }}
    }
    mod.widgets.robotics.Ghost=mod.widgets.robotics.Action{height:30 min_height:30 padding:Inset{left:10 right:10 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Text{font_size:10.5} get_color:fn(){return mix(mix(mix(#xE6EDF3,#x111827,self.light),#xFFFFFF,self.on),mix(#x7A8390,#x525C6A,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            let base=#x00000000
            let hovered=mix(#x242B36,#xE9EDF2,self.light)
            let pressed=mix(#x1C222B,#xDCE2EC,self.light)
            let fill=mix(mix(base,hovered,self.hover),pressed,self.down)
            sdf.fill_keep(mix(mix(fill,#x2557A7,self.on),#x00000000,self.disabled))
            let focus_color=mix(#x60A5FA,#x2557A7,self.light)
            sdf.stroke(mix(#x00000000,focus_color,self.focus),1.5*self.focus)
            return sdf.result
        }}
    }
    mod.widgets.robotics.Danger=mod.widgets.robotics.Action{height:32 min_height:32 padding:Inset{left:12 right:12 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:10.5} get_color:fn(){return mix(#xFFFFFF,mix(#x9AA3AF,#x525C6A,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            let base=mix(#xC82333,#xB92230,self.hover)
            let fill=mix(base,#x9A1B27,self.down)
            sdf.fill_keep(mix(fill,mix(#x3D2528,#xD5DAE2,self.light),self.disabled))
            sdf.stroke(mix(mix(#xA61E2A,#x8A1822,self.light),#x2557A7,self.focus),1.0+0.5*self.focus)
            return sdf.result
        }}
        animator +:{hover +:{
            off +:{from:{all:Forward{duration:0.0}}}
            on +:{from:{all:Forward{duration:0.0}} apply:{draw_bg:{down:0.0 hover:1.0} draw_text:{down:0.0 hover:1.0}}}
            down +:{from:{all:Forward{duration:0.0}}}
        }}
    }
    mod.widgets.robotics.SoftDanger=mod.widgets.robotics.Action{height:32 min_height:32 padding:Inset{left:10 right:10 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Text{font_size:10.5} get_color:fn(){return mix(mix(#xFFC3BF,#x9D1C13,self.light),mix(#x7A8390,#x525C6A,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            let base=mix(#x3B2025,#xFCECEF,self.light)
            let hovered=mix(#x4E2830,#xF7D7DD,self.light)
            sdf.fill_keep(mix(mix(base,hovered,max(self.hover,self.down)),mix(#x232830,#xD5DAE2,self.light),self.disabled))
            sdf.stroke(mix(mix(#xF87171,#xC82333,self.light),#x2557A7,self.focus),1.0+0.5*self.focus)
            return sdf.result
        }}
    }
    mod.widgets.robotics.SecondaryAccent=mod.widgets.robotics.Action{height:32 min_height:32 padding:Inset{left:12 right:12 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:10.5} get_color:fn(){return mix(mix(mix(#xCFE4FF,#x1D4687,self.light),#xFFFFFF,self.on),mix(#x7A8390,#x525C6A,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            let base=mix(#x1A2B42,#xF0F6FE,self.light)
            let hovered=mix(#x243A59,#xE1EEFC,self.light)
            let on_fill=mix(#x2557A7,#x1D4687,max(self.down,self.hover*0.5))
            let fill=mix(mix(base,hovered,max(self.hover,self.down)),on_fill,self.on)
            sdf.fill_keep(mix(fill,mix(#x232830,#xD5DAE2,self.light),self.disabled))
            let edge=mix(mix(#x6093D0,#x2557A7,self.light),#x1D4687,self.on)
            sdf.stroke(mix(mix(edge,mix(#x454C56,#x97A1AF,self.light),self.disabled),mix(#x60A5FA,#x2557A7,self.light),self.focus),1.0+0.5*self.focus)
            return sdf.result
        }}
    }
    mod.widgets.robotics.StatusChip=View{
        width:Fit height:22 align:Align{x:0.5 y:0.5} padding:Inset{left:7 right:7 top:0 bottom:0}
        show_bg:true
        draw_bg +:{
            light:instance(1.0)
            tone:instance(0.0)
            bg_color:instance(#xE6E8EB)
            border_color:instance(#x7B8491)
            pixel:fn(){
                let sdf=Sdf2d.viewport(self.pos*self.rect_size)
                sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,10.0)
                sdf.fill_keep(self.bg_color)
                sdf.stroke(self.border_color,1.0)
                return sdf.result
            }
        }
        chip_text := Label{
            width:Fit padding:0 max_lines:1 text_overflow:Ellipsis text:"--"
            draw_text +:{
                light:instance(1.0)
                tone:instance(0.0)
                fg_color:instance(#x20242A)
                text_style:mod.widgets.robotics.Heading{font_size:8.5}
                get_color:fn(){
                    return self.fg_color
                }
            }
        }
    }
    mod.widgets.robotics.StatusBanner=View{
        width:Fill height:Fit align:Align{x:0.0 y:0.5} padding:Inset{left:8 right:8 top:5 bottom:5}
        show_bg:true
        draw_bg +:{
            light:instance(1.0)
            tone:instance(0.0)
            bg_color:instance(#xE6E8EB)
            border_color:instance(#x7B8491)
            pixel:fn(){
                let sdf=Sdf2d.viewport(self.pos*self.rect_size)
                sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
                sdf.fill_keep(self.bg_color)
                sdf.stroke(self.border_color,1.0)
                return sdf.result
            }
        }
        banner_text := Label{
            width:Fill padding:0 max_lines:2 text_overflow:Ellipsis text:"--"
            draw_text +:{
                light:instance(1.0)
                tone:instance(0.0)
                fg_color:instance(#x20242A)
                text_style:mod.widgets.robotics.Heading{font_size:9.5}
                get_color:fn(){
                    return self.fg_color
                }
            }
        }
    }
    mod.widgets.robotics.RecoverHint = #(crate::real_teleop_ui::recover_hint::RecoverHint::register_widget(vm)) {
        width:Fill height:Fit visible:false flow:Down padding:Inset{left:8 right:8 top:4 bottom:4}
    }
    mod.widgets.robotics.Primary=mod.widgets.robotics.Action{height:32 min_height:32 padding:Inset{left:12 right:12 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:10.5} get_color:fn(){return mix(#xFFFFFF,mix(#x8993A1,#x525C6A,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            let fill=mix(mix(#x2563EB,#x1D4ED8,self.hover*0.8),#x1E40AF,self.down)
            sdf.fill_keep(mix(fill,mix(#x2C3037,#xD5DAE2,self.light),self.disabled))
            sdf.stroke(mix(#x00000000,#x60A5FA,self.focus),1.5)
            return sdf.result
        }}
    }
    mod.widgets.robotics.CheckBox=CheckBox{width:Fill height:30
        draw_text +:{text_style:mod.widgets.robotics.Text{font_size:10.5} color:#x1A202C color_hover:#x1A202C color_down:#x1A202C color_focus:#x1A202C color_active:#x1A202C color_disabled:#x525C6A}
        draw_bg +:{
            color:#xFFFFFF color_hover:#xF0F5FB color_down:#xE5EEF8 color_active:#x2557A7 color_focus:#xFFFFFF color_disabled:#xD5DAE2
            border_color:#x5B6575 border_color_hover:#x2557A7 border_color_down:#x2557A7 border_color_active:#x2557A7 border_color_focus:#x2557A7 border_color_disabled:#x97A1AF
            mark_color_active:#xFFFFFF mark_color_active_hover:#xFFFFFF mark_color_focus:#xFFFFFF
        }
    }
    mod.widgets.robotics.FilterChip=mod.widgets.robotics.Action{width:Fit height:28 min_height:28 min_width:28 padding:Inset{left:10 right:10 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Text{font_size:9.5} get_color:fn(){return mix(mix(mix(#xCBD5E1,#x334155,self.light),#xFFFFFF,self.on),mix(#x7A8390,#x525C6A,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,10.0)
            let base=mix(#x2B323D,#xF1F5F9,self.light)
            let hovered=mix(#x384252,#xE2E8F0,self.light)
            let on_fill=mix(#x2563EB,#x2557A7,self.light)
            sdf.fill_keep(mix(mix(mix(base,hovered,max(self.hover,self.down)),on_fill,self.on),mix(#x232830,#xD5DAE2,self.light),self.disabled))
            let edge=mix(mix(#x6B7585,#x7A8494,self.light),on_fill,self.on)
            sdf.stroke(mix(edge,mix(#x60A5FA,#x2557A7,self.light),self.focus),1.0+0.5*self.focus)
            return sdf.result
        }}
    }
    mod.widgets.robotics.Quiet=mod.widgets.robotics.Action{height:30 min_height:30}
    mod.widgets.robotics.HelpBtn=mod.widgets.robotics.Action{width:Fit min_width:24 height:24 min_height:24 padding:Inset{left:7 right:7 top:0 bottom:0} text:"?"}
    mod.widgets.robotics.Tab=mod.widgets.robotics.Action{width:Fill height:30 min_height:30}
    // Tier 2 Segmented Pill Tabs on PillRail (#E2E7EE light / #1C2128 dark).
    mod.widgets.robotics.PluginPrimaryTab=mod.widgets.robotics.Action{width:Fit height:36 min_height:36 padding:Inset{left:12 right:12 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:10.5} get_color:fn(){return mix(mix(mix(#xA8B3C2,#x4E5865,self.light),mix(#xCFE4FF,#x163E7A,self.light),self.on),mix(#x6B7280,#x7A8494,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            let off_fill=#x00000000
            let hover_fill=mix(#x252C36,#xEEF3F9,self.light)
            let on_fill=mix(#x1A2F4C,#xEBF3FF,self.light)
            sdf.rect(0.0,0.0,self.rect_size.x,self.rect_size.y)
            sdf.fill(mix(mix(off_fill,hover_fill,max(self.hover*0.8,self.down)),on_fill,self.on))
            sdf.rect(4.0,self.rect_size.y-2.5,self.rect_size.x-8.0,2.5)
            sdf.fill(mix(#x00000000,mix(#x60A5FA,#x2557A7,self.light),self.on))
            return sdf.result
        }}
    }
    mod.widgets.robotics.GroupDivider=mod.widgets.robotics.Page{width:1 height:18 margin:Inset{left:4 right:4} show_bg:true draw_bg +:{pixel:fn(){return mix(#x7B8798,#x7A8494,self.light)}}}
    mod.widgets.robotics.SubFeatureBar=mod.widgets.robotics.Page{width:Fill height:Fit flow:Right{wrap:true} spacing:6 padding:Inset{left:10 right:10 top:5 bottom:5} align:Align{y:0.5} show_bg:true draw_bg +:{pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,6.0)
        sdf.fill_keep(mix(#x161B22,#xFFFFFF,self.light))
        sdf.stroke(mix(#x2A313C,#xE2E6ED,self.light),1.0)
        return sdf.result
    }}}
    mod.widgets.robotics.WorkspaceTab=mod.widgets.robotics.Action{height:28 min_height:28 padding:Inset{left:12 right:12 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:10.5} get_color:fn(){return mix(mix(mix(#xA8B3C2,#x4E5865,self.light),mix(#x93C5FD,#x1D4687,self.light),self.on),mix(#x6B7280,#x7A8494,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            let off_fill=mix(#x1C212800,#xE2E7EE00,self.light)
            let hover_fill=mix(#x252C36,#xECF0F6,self.light)
            let on_fill=mix(#x2B323D,#xFFFFFF,self.light)
            sdf.fill_keep(mix(mix(off_fill,hover_fill,max(self.hover*0.8,self.down)),on_fill,self.on))
            let on_edge=mix(#x475569,#xCBD5E1,self.light)
            let edge=mix(#x00000000,on_edge,self.on)
            sdf.stroke(mix(edge,mix(#x60A5FA,#x2557A7,self.light),self.focus),1.0+0.5*self.focus)
            return sdf.result
        }}
    }
    mod.widgets.robotics.Disclosure=mod.widgets.robotics.Action{width:Fill height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0} align:Align{x:0.0 y:0.5}
        draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:10.5} get_color:fn(){return mix(mix(mix(#xCBD5E1,#x334155,self.light),mix(#x93C5FD,#x1D4687,self.light),self.on),mix(#x7A8390,#x525C6A,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            let base=mix(#x1C2128,#xE5EAF0,self.light)
            let hover=mix(#x252C36,#xDCE3EC,self.light)
            sdf.fill_keep(mix(mix(base,hover,max(self.hover*0.7,self.down)),mix(#x24344A,#xDCE8FA,self.light),self.on*0.6))
            sdf.stroke(mix(#x00000000,mix(#x60A5FA,#x2557A7,self.light),self.focus),1.5)
            return sdf.result
        }}
    }
    mod.widgets.robotics.ResourceRow=mod.widgets.robotics.Action{width:Fill align:Align{x:0.0 y:0.5}
        label_walk:Walk{width:Fill height:Fit}
        draw_text +:{max_lines:1 text_overflow:Ellipsis}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.0,0.0,self.rect_size.x,self.rect_size.y,0.0)
            let panel=mix(#x2B2F36,#xF0F1F3,self.light)
            let hovered=mix(#x4B5665,#xCDD7E5,self.light)
            sdf.fill(mix(mix(panel,hovered,max(self.hover*0.6,self.down)),#x315F98,self.on))
            sdf.rect(0.0,self.rect_size.y-1.0,self.rect_size.x,1.0)
            sdf.fill(mix(#x454C56,#xAAB0B8,self.light))
            sdf.box(1.0,1.0,self.rect_size.x-2.0,self.rect_size.y-2.0,1.0)
            sdf.stroke(mix(#xF29D5200,mix(mix(#xF29D52,#xA6531C,self.light),#xF29D52,self.on),self.focus),1.5)
            return sdf.result
        }}
    }
    mod.widgets.robotics.CameraFocus=mod.widgets.robotics.Action{width:Fill height:Fill min_height:0 padding:0
        draw_text +:{get_color:fn(){return #x00000000}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(2.0,2.0,self.rect_size.x-4.0,self.rect_size.y-4.0,3.0)
            sdf.stroke_keep(mix(#x10131800,#x101318,self.focus),3.5)
            let focused=mix(#xF29D52,#xA6531C,self.light)
            let edge=mix(#x4779B8,focused,self.focus)
            sdf.stroke(mix(#x4779B800,edge,max(self.hover,self.focus)),1.5)
            return sdf.result
        }}
    }
    mod.widgets.robotics.Input=TextInput{text:"" empty_text:"" width:Fill height:34 margin:0 padding:Inset{left:12 right:12 top:6 bottom:6} draw_bg +:{border_radius:4.0 border_size:1.0 border_color:#x7A8494 border_color_hover:#x5B6676 border_color_down:#x2557A7 border_color_empty:#x7A8494 border_color_focus:#x2557A7} draw_text +:{text_style:mod.widgets.robotics.Text{font_size:10.5}}}
    mod.widgets.robotics.Pick=DropDown{popup_menu:PopupMenuFlat{width:320.0 height:Fit padding:Inset{left:5.0 right:5.0 top:5.0 bottom:5.0} draw_bg +:{light:instance(1.0) pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
        sdf.fill_keep(mix(#x232831,#xFFFFFF,self.light))
        sdf.stroke(mix(#x5A6577,#x7A8494,self.light),1.0)
        return sdf.result
    }} menu_item:PopupMenuItem{width:Fill height:32.0 min_height:32.0 align:Align{x:0.0 y:0.5} padding:Inset{left:26.0 right:12.0 top:0.0 bottom:0.0} draw_text +:{light:instance(1.0) text_style:mod.widgets.robotics.Text{font_size:10.5} get_color:fn(){
        let idle=mix(#xF0F4F8,#x1A202C,self.light)
        let hov=mix(#xFFFFFF,#x163E7A,self.light)
        let act=#xFFFFFF
        return mix(mix(idle,hov,self.hover),act,self.active)
    }} draw_bg +:{light:instance(1.0) pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(1.0,1.0,self.rect_size.x-2.0,self.rect_size.y-2.0,3.0)
        let hov=mix(#x00000000,mix(#x323B49,#xEBF2FC,self.light),self.hover)
        let fill=mix(hov,#x2557A7,self.active)
        sdf.fill(fill)
        let c=vec2(12.0,0.5*self.rect_size.y)
        sdf.move_to(c.x-3.5,c.y+0.0)
        sdf.line_to(c.x-1.0,c.y+2.8)
        sdf.line_to(c.x+3.8,c.y-2.8)
        sdf.stroke(mix(#x00000000,#xFFFFFF,self.active),1.5)
        return sdf.result
    }}}} popup_max_height:320 width:Fill height:34 margin:0 align:Align{x:0.0 y:0.5} padding:Inset{left:12 right:34 top:0 bottom:0} draw_bg +:{border_radius:4.0 border_size:1.0 border_color:#x7A8494 border_color_hover:#x5B6676 border_color_down:#x2557A7 border_color_focus:#x2557A7 arrow_color:#x4E5865 arrow_color_hover:#x1A202C arrow_color_focus:#x1D4687 arrow_color_down:#x1D4687 arrow_color_disabled:#x97A1AF pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        let fill=self.color.mix(self.color_focus,self.focus).mix(self.color_hover,self.hover).mix(self.color_down,self.down*self.hover).mix(self.color_disabled,self.disabled)
        let stroke=self.border_color.mix(self.border_color_focus,self.focus).mix(self.border_color_hover,self.hover).mix(self.border_color_down,self.down*self.hover).mix(self.border_color_disabled,self.disabled)
        let arrow=self.arrow_color.mix(self.arrow_color_focus,self.focus).mix(self.arrow_color_hover,self.hover).mix(self.arrow_color_down,self.down*self.hover).mix(self.arrow_color_disabled,self.disabled)
        sdf.box(self.border_size,self.border_size,self.rect_size.x-self.border_size*2.0,self.rect_size.y-self.border_size*2.0,self.border_radius)
        sdf.fill_keep(fill)
        sdf.stroke(stroke,self.border_size)
        let cx=self.rect_size.x-12.0
        let cy=self.rect_size.y*0.5
        sdf.move_to(cx-4.0,cy-2.0)
        sdf.line_to(cx+4.0,cy-2.0)
        sdf.line_to(cx,cy+2.5)
        sdf.close_path()
        sdf.fill(arrow)
        return sdf.result
    }} draw_text +:{text_style:mod.widgets.robotics.Text{font_size:10.5}}}
    mod.widgets.robotics.TextLabel=Label{padding:0.0 draw_text +:{light:instance(1.0) muted:instance(0.0) get_color:fn(){return mix(mix(#xE6EDF3,#x111827,self.light),mix(#x8B949E,#x5D6878,self.light),self.muted)}}}
    mod.widgets.robotics.Title=mod.widgets.robotics.TextLabel{width:Fill max_lines:1 text_overflow:Ellipsis draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:11.0}}}
    mod.widgets.robotics.Section=mod.widgets.robotics.TextLabel{width:Fill max_lines:1 text_overflow:Ellipsis draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:11.0}}}
    mod.widgets.robotics.Body=mod.widgets.robotics.TextLabel{width:Fill max_lines:4 draw_text +:{text_style:mod.widgets.robotics.Text{font_size:10.5}}}
    mod.widgets.robotics.PinValue=Label{width:Fit padding:0.0 max_lines:1 draw_text +:{light:instance(1.0) text_style:mod.widgets.robotics.Heading{font_size:15.0} get_color:fn(){return mix(#xEAF2FF,#x102A54,self.light)}}}
    mod.widgets.robotics.ShortUrlText=Label{width:Fill padding:0.0 max_lines:2 text_overflow:Ellipsis draw_text +:{light:instance(1.0) text_style:mod.widgets.robotics.Heading{font_size:10.5} get_color:fn(){return mix(#xEAF2FF,#x102A54,self.light)}}}
    mod.widgets.robotics.FieldLabel=mod.widgets.robotics.TextLabel{width:Fill max_lines:2 draw_text +:{text_style:mod.widgets.robotics.Text{font_size:9.5} get_color:fn(){return mix(#xB0BAC7,#x434D5B,self.light)}}}
    mod.widgets.robotics.Caption=mod.widgets.robotics.TextLabel{width:Fill max_lines:3 draw_text +:{muted:1.0 text_style:mod.widgets.robotics.Text{font_size:9.0}}}
    mod.widgets.robotics.Notice=Label{width:Fill padding:0.0 max_lines:4 draw_text +:{
        light:instance(1.0) error:instance(0.0)
        text_style:mod.widgets.robotics.Text{font_size:10.5}
        get_color:fn(){return mix(mix(#xECEFF4,#x20242A,self.light),mix(#xFF6961,#xB42318,self.light),self.error)}
    }}
    mod.widgets.robotics.Menu=MenuLayer{width:0 height:0 draw_bg+:{radius:3.0}
        draw_label+:{text_style:mod.widgets.robotics.Text{font_size:10.5} ink_centered:true}
        draw_section+:{text_style:mod.widgets.robotics.Text{font_size:9.0} ink_centered:true}
        draw_shortcut+:{text_style:mod.widgets.robotics.Text{font_size:9.0} ink_centered:true}
    }
}

pub fn light(_cx: &mut Cx) -> bool {
    dorobot_studio_core::ui::frame::light_mode() > 0.5
}

pub fn truncate_display_units(text: &str, max_units: usize) -> String {
    let char_units = |ch: char| if ch.is_ascii() { 1usize } else { 2usize };
    let total: usize = text.chars().map(char_units).sum();
    if total <= max_units {
        return text.to_string();
    }
    let budget = max_units.saturating_sub(1);
    let mut used = 0usize;
    let mut out = String::new();
    for ch in text.chars() {
        let u = char_units(ch);
        if used + u > budget {
            break;
        }
        out.push(ch);
        used += u;
    }
    out.push('…');
    out
}

pub fn theme_key(cx: &mut Cx, root: &WidgetRef) -> (bool, u64) {
    let page = root.borrow::<RoboticsPage>();
    let appearance = page.as_ref().and_then(|page| page.appearance);
    let generation = page.as_ref().map(|page| page.generation).unwrap_or(0);
    drop(page);
    (appearance.unwrap_or_else(|| light(cx)), generation)
}

/// Apply the same local palette to every mounted editor and preserve drafts.
/// Pass the G1 content root, excluding native window decorations.
pub fn apply_theme(cx: &mut Cx, root: &WidgetRef, current: bool) {
    for node in descendants(root) {
        if let Some(mut page) = node.borrow_mut::<RoboticsPage>() {
            page.appearance = Some(current);
        }
    }
    paint_theme(cx, root, current);
    root.redraw(cx);
}

pub fn theme(
    cx: &mut Cx,
    root: &WidgetRef,
    last: &mut Option<(bool, u64)>,
    _buttons: &[(Vec<LiveId>, &str)],
    _cards: &[&[LiveId]],
) {
    let key = theme_key(cx, root);
    if *last == Some(key) {
        return;
    }
    paint_theme(cx, root, key.0);
    // Painting the marked surface itself increments its reapply generation.
    // Remember the resulting generation so idle polls do not repaint forever.
    *last = Some(theme_key(cx, root));
}

fn drop_down_is_open(cx: &Cx, widget: &WidgetRef) -> bool {
    let mut node = makepad_widgets::makepad_draw::a11y_tree::Node::default();
    if let Some(dd) = widget.borrow::<DropDown>() {
        dd.semantics(cx, &mut node);
    }
    node.states
        .contains(makepad_widgets::makepad_draw::a11y_tree::States::EXPANDED)
}

fn paint_theme(cx: &mut Cx, root: &WidgetRef, current: bool) {
    let value = if current { 1.0 } else { 0.0 };
    let fields = FormSnapshot::capture(cx, root);
    for mut widget in descendants(root) {
        if widget.borrow::<RoboticsPage>().is_some()
            || widget.borrow::<RoboticsFloatSurface>().is_some()
            || widget.borrow::<crate::viewport::RoboticsViewport>().is_some()
        {
            script_apply_eval!(cx, widget, {draw_bg +:{light:#(value)}});
        }
        if widget.borrow::<Button>().is_some() {
            script_apply_eval!(cx, widget, {draw_bg +:{light:#(value)} draw_text +:{light:#(value)}});
        }
        if widget.borrow::<Label>().is_some() {
            script_apply_eval!(cx, widget, {draw_text +:{light:#(value)}});
        }
        if widget.borrow::<Slider>().is_some() {
            script_apply_eval!(cx, widget, {draw_bg +:{light:#(value)}});
            continue;
        }
        if widget.borrow::<CheckBox>().is_some() {
            if current {
                let bg = hex_vec4(COLOR_LIGHT_CHECKBOX_BG);
                let bd = hex_vec4(COLOR_LIGHT_CHECKBOX_BORDER);
                let pri = hex_vec4(COLOR_PRIMARY_BG);
                let fg = hex_vec4(COLOR_LIGHT_TEXT);
                let dis_bg = hex_vec4(COLOR_LIGHT_BTN_DISABLED_BG);
                let dis_fg = hex_vec4(COLOR_LIGHT_BTN_DISABLED_FG);
                script_apply_eval!(cx, widget, {
                    draw_bg +:{color:#(bg) color_hover:#xF0F5FB color_down:#xE5EEF8 color_active:#(pri) color_focus:#(bg) color_disabled:#(dis_bg) border_color:#(bd) border_color_hover:#(pri) border_color_down:#(pri) border_color_active:#(pri) border_color_focus:#(pri) border_color_disabled:#x97A1AF mark_color_active:#xFFFFFF mark_color_active_hover:#xFFFFFF mark_color_focus:#xFFFFFF}
                    draw_text +:{color:#(fg) color_hover:#(fg) color_down:#(fg) color_focus:#(fg) color_active:#(fg) color_disabled:#(dis_fg)}
                });
            } else {
                let bg = hex_vec4(COLOR_DARK_CHECKBOX_BG);
                let bd = hex_vec4(COLOR_DARK_CHECKBOX_BORDER);
                let pri = hex_vec4(COLOR_DARK_PRIMARY_BG);
                let fg = hex_vec4(COLOR_DARK_TEXT);
                script_apply_eval!(cx, widget, {
                    draw_bg +:{color:#(bg) color_hover:#x2B323D color_down:#x202630 color_active:#(pri) color_focus:#(bg) color_disabled:#x232830 border_color:#(bd) border_color_hover:#x60A5FA border_color_down:#x60A5FA border_color_active:#(pri) border_color_focus:#x60A5FA border_color_disabled:#x454C56 mark_color_active:#xFFFFFF mark_color_active_hover:#xFFFFFF mark_color_focus:#xFFFFFF}
                    draw_text +:{color:#(fg) color_hover:#(fg) color_down:#(fg) color_focus:#(fg) color_active:#(fg) color_disabled:#x7A8390}
                });
            }
            continue;
        }
        let input = widget.borrow::<TextInput>().is_some();
        let picker = widget.borrow::<DropDown>().is_some();
        if !(input || picker) {
            continue;
        }
        // The host's mobile stylesheet can reapply a 44px walk after startup.
        // Restore desktop density without collapsing explicitly multiline fields.
        if picker {
            script_apply_eval!(cx,widget,{height:34 min_height:34 padding:mod.turtle.Inset{left:12 right:34 top:0 bottom:0}});
        } else if widget
            .borrow::<TextInput>()
            .is_some_and(|input| !input.is_multiline())
        {
            script_apply_eval!(cx,widget,{height:34 min_height:34 padding:mod.turtle.Inset{left:10 right:10 top:6 bottom:6}});
        }
        if current {
            let card_bg = hex_vec4(COLOR_LIGHT_CARD_BG);
            let dis_bg = hex_vec4(COLOR_LIGHT_BTN_DISABLED_BG);
            let bd = hex_vec4(COLOR_LIGHT_BTN_BORDER);
            let pri_bg = hex_vec4(COLOR_PRIMARY_BG);
            let fg = hex_vec4(COLOR_LIGHT_TEXT);
            let dis_fg = hex_vec4(COLOR_LIGHT_BTN_DISABLED_FG);
            script_apply_eval!(cx,widget,{
                draw_bg +:{color:#(card_bg) color_hover:#xF0F5FB color_focus:#(card_bg) color_down:#xE5EEF8 color_disabled:#(dis_bg) border_color:#(bd) border_color_hover:#x5B6676 border_color_focus:#(pri_bg) border_color_down:#(pri_bg)}
                draw_text +:{color:#(fg) color_hover:#(fg) color_focus:#(fg) color_down:#(fg) color_disabled:#(dis_fg)}
            });
        } else {
            let btn_bg = hex_vec4(COLOR_DARK_BTN_BG);
            let bd = hex_vec4(COLOR_DARK_BTN_BORDER);
            let fg = hex_vec4(COLOR_DARK_TEXT);
            script_apply_eval!(cx,widget,{
                draw_bg +:{color:#(btn_bg) color_hover:#x384252 color_focus:#(btn_bg) color_down:#x202630 color_disabled:#x232830 border_color:#(bd) border_color_hover:#xA8B3C2 border_color_focus:#x60A5FA border_color_down:#x60A5FA}
                draw_text +:{color:#(fg) color_hover:#(fg) color_focus:#(fg) color_down:#(fg) color_disabled:#x7A8390}
            });
        }
        if input {
            if current {
                let card_bg = hex_vec4(COLOR_LIGHT_CARD_BG);
                let bd = hex_vec4(COLOR_LIGHT_BTN_BORDER);
                let muted = hex_vec4(COLOR_LIGHT_MUTED_TEXT);
                let fg = hex_vec4(COLOR_LIGHT_TEXT);
                script_apply_eval!(cx,widget,{draw_bg +:{color_empty:#(card_bg) border_color_empty:#(bd)} draw_text +:{color_empty:#(muted) color_empty_hover:#(muted) color_empty_focus:#(fg)} draw_cursor +:{color:#(fg)}});
            } else {
                let btn_bg = hex_vec4(COLOR_DARK_BTN_BG);
                let bd = hex_vec4(COLOR_DARK_BTN_BORDER);
                let muted = hex_vec4(COLOR_DARK_MUTED_TEXT);
                let fg = hex_vec4(COLOR_DARK_TEXT);
                script_apply_eval!(cx,widget,{draw_bg +:{color_empty:#(btn_bg) border_color_empty:#(bd)} draw_text +:{color_empty:#(muted) color_empty_hover:#(fg) color_empty_focus:#(fg)} draw_cursor +:{color:#(fg)}});
            }
        }
        if picker {
            let l = if current { 1.0f32 } else { 0.0f32 };
            let open = drop_down_is_open(cx, &widget);
            if current {
                let btn_bg = hex_vec4(COLOR_LIGHT_BTN_BG);
                let dis_bd = hex_vec4(COLOR_LIGHT_BTN_DISABLED_BORDER);
                let muted = hex_vec4(COLOR_LIGHT_MUTED_TEXT);
                let fg = hex_vec4(COLOR_LIGHT_TEXT);
                if open {
                    script_apply_eval!(cx,widget,{draw_bg +:{color:#(btn_bg) color_hover:#xEBF1F8 border_color_disabled:#(dis_bd) arrow_color:#(muted) arrow_color_hover:#(fg) arrow_color_focus:#x1D4687 arrow_color_down:#x1D4687 arrow_color_disabled:#(dis_bd)}});
                } else {
                    script_apply_eval!(cx,widget,{draw_bg +:{color:#(btn_bg) color_hover:#xEBF1F8 border_color_disabled:#(dis_bd) arrow_color:#(muted) arrow_color_hover:#(fg) arrow_color_focus:#x1D4687 arrow_color_down:#x1D4687 arrow_color_disabled:#(dis_bd)} popup_menu +:{draw_bg +:{light:#(l)} menu_item +:{draw_text +:{light:#(l)} draw_bg +:{light:#(l)}}}});
                }
            } else {
                let muted = hex_vec4(COLOR_DARK_MUTED_TEXT);
                let fg = hex_vec4(COLOR_DARK_TEXT);
                if open {
                    script_apply_eval!(cx,widget,{draw_bg +:{arrow_color:#(muted) arrow_color_hover:#(fg) arrow_color_focus:#x93C5FD arrow_color_down:#x93C5FD arrow_color_disabled:#x6B7280}});
                } else {
                    script_apply_eval!(cx,widget,{draw_bg +:{arrow_color:#(muted) arrow_color_hover:#(fg) arrow_color_focus:#x93C5FD arrow_color_down:#x93C5FD arrow_color_disabled:#x6B7280} popup_menu +:{draw_bg +:{light:#(l)} menu_item +:{draw_text +:{light:#(l)} draw_bg +:{light:#(l)}}}});
                }
            }
        }
    }
    let mut strip = root.widget(cx, ids!(curation_curves_strip));
    if !strip.is_empty() {
        if current {
            script_apply_eval!(cx, strip, {draw_bg+:{color:#xF6F8FB}});
        } else {
            script_apply_eval!(cx, strip, {draw_bg+:{color:#x14181E}});
        }
    }
    for vp_path in [ids!(scene_editor_viewport), ids!(curation_robot_viewport)] {
        let mut vp = root.widget(cx, vp_path);
        if !vp.is_empty() {
            if current {
                script_apply_eval!(cx, vp, {sky_horizon:#xE1E3E6 sky_zenith:#xE7E9EC ground_color:#xD0D3D8 ground2_color:#xC4C8CE grid_color:#x8A919B});
            } else {
                script_apply_eval!(cx, vp, {sky_horizon:#x252A32 sky_zenith:#x1D2229 ground_color:#x343B45 ground2_color:#x2D333D grid_color:#x596574});
            }
        }
    }
    let mut content = root.widget(cx, ids!(robotics_confirm.content));
    let mut cloud_sub_content = root.widget(cx, ids!(cloud_subform_modal.content));
    let mut local_task_content = root.widget(cx, ids!(local_task_editor_modal.content));
    let mut scene_pick_content = root.widget(cx, ids!(scene_picker_modal.content));
    let mut gs_content = root.widget(cx, ids!(global_settings_modal.content));
    let mut menu = root.widget(cx, ids!(robotics_actions_menu));
    if current {
        let danger_fg = hex_vec4(COLOR_SOFT_DANGER_LIGHT_FG);
        if !content.is_empty() { script_apply_eval!(cx,content,{draw_bg+:{color:#xFFFFFF border_color:#xCBD5E1}}); }
        if !cloud_sub_content.is_empty() { script_apply_eval!(cx,cloud_sub_content,{draw_bg+:{color:#xFFFFFF border_color:#xCBD5E1}}); }
        if !local_task_content.is_empty() { script_apply_eval!(cx,local_task_content,{draw_bg+:{color:#xFFFFFF border_color:#xCBD5E1}}); }
        if !scene_pick_content.is_empty() { script_apply_eval!(cx,scene_pick_content,{draw_bg+:{color:#xFFFFFF border_color:#xCBD5E1}}); }
        if !gs_content.is_empty() { script_apply_eval!(cx,gs_content,{draw_bg+:{color:#xFFFFFF border_color:#xCBD5E1}}); }
        if !menu.is_empty() { script_apply_eval!(cx,menu,{draw_bg+:{color:#xFFFFFF border_color:#x7B8491} draw_row+:{color_hover:#xCDD7E5 color_down:#xBECBDD color_mark:#x20242A color_arrow:#x555E69} draw_label+:{color:#x20242A} draw_section+:{color:#x555E69} draw_shortcut+:{color:#x555E69} draw_sep+:{color:#xD3DBE6} color_danger:#(danger_fg) color_disabled:#x667180}); }
    } else {
        let danger_fg = hex_vec4(COLOR_SOFT_DANGER_DARK_FG);
        if !content.is_empty() { script_apply_eval!(cx,content,{draw_bg+:{color:#x1E232B border_color:#x3B4454}}); }
        if !cloud_sub_content.is_empty() { script_apply_eval!(cx,cloud_sub_content,{draw_bg+:{color:#x1E232B border_color:#x3B4454}}); }
        if !local_task_content.is_empty() { script_apply_eval!(cx,local_task_content,{draw_bg+:{color:#x1E232B border_color:#x3B4454}}); }
        if !scene_pick_content.is_empty() { script_apply_eval!(cx,scene_pick_content,{draw_bg+:{color:#x1E232B border_color:#x3B4454}}); }
        if !gs_content.is_empty() { script_apply_eval!(cx,gs_content,{draw_bg+:{color:#x1E232B border_color:#x3B4454}}); }
        if !menu.is_empty() { script_apply_eval!(cx,menu,{draw_bg+:{color:#x232831 border_color:#x8390A0} draw_row+:{color_hover:#x323B49 color_down:#x252B34 color_mark:#xECEFF4 color_arrow:#xABB3BF} draw_label+:{color:#xECEFF4} draw_section+:{color:#xABB3BF} draw_shortcut+:{color:#xABB3BF} draw_sep+:{color:#x3B4454} color_danger:#(danger_fg) color_disabled:#x8993A1}); }
    }
    fields.restore(cx);
}

fn descendants(root: &WidgetRef) -> Vec<WidgetRef> {
    let mut found = vec![root.clone()];
    let mut index = 0;
    while index < found.len() {
        let node = found[index].clone();
        node.try_children(&mut |_, child| found.push(child));
        index += 1;
    }
    found
}
// Theme patches can reapply a widget template. Preserve in-progress edits and
// static choices; each page restores its dynamic picker labels from its cache.
pub struct FormSnapshot {
    inputs: Vec<(WidgetRef, String, String)>,
    picks: Vec<(WidgetRef, usize)>,
    buttons: Vec<(WidgetRef,String)>,
    checkboxes: Vec<(WidgetRef, bool)>,
}
impl FormSnapshot {
    pub fn capture(cx: &Cx, root: &WidgetRef) -> Self {
        let mut snapshot = Self {
            inputs: Vec::new(),
            picks: Vec::new(),
            buttons: Vec::new(),
            checkboxes: Vec::new(),
        };
        for node in descendants(root) {
            if node.borrow::<Button>().is_some() {snapshot.buttons.push((node.clone(),node.text()));}
            if node.borrow::<CheckBox>().is_some() {
                snapshot.checkboxes.push((node.clone(), node.as_check_box().active(cx)));
            }
            if node.borrow::<TextInput>().is_some() {
                let placeholder=node.as_text_input().empty_text();
                snapshot.inputs.push((node.clone(), node.text(),if placeholder=="Your text here" {String::new()}else{placeholder}));
            }
            if let Some(pick) = node.borrow::<DropDown>() {
                snapshot
                    .picks
                    .push((node.clone(), pick.selected_item_index()));
            }
        }
        snapshot
    }
    pub fn restore(self, cx: &mut Cx) {
        for (node,text) in self.buttons {if node.text()!=text {node.set_text(cx,&text);}}
        for (node, active) in self.checkboxes {
            node.as_check_box().set_active(cx, active, Animate::No);
        }
        for (node, text, placeholder) in self.inputs {
            if node.text() != text {
                node.set_text(cx, &text);
            }
            if node.as_text_input().empty_text()!=placeholder {node.as_text_input().set_empty_text(cx,placeholder);}
        }
        for (node, index) in self.picks {
            node.as_drop_down().set_selected_item(cx, index);
        }
    }
}
pub fn notice(cx: &mut Cx, root: &WidgetRef, path: &[LiveId], error: bool) {
    let mut widget = root.widget(cx, path);
    let light = if theme_key(cx, root).0 { 1. } else { 0. };
    let error = if error { 1. } else { 0. };
    script_apply_eval!(cx,widget,{draw_text +:{light:#(light) error:#(error)}});
}

pub fn set_chip_tone(cx: &mut Cx, chip: &WidgetRef, text: &str, light: bool, tone: u8) {
    let l = if light { 1.0 } else { 0.0 };
    let idx = tone.min(3) as usize;
    let t = idx as f64;
    let (bg_hex, ed_hex, fg_hex) = if light {
        (STATUS_LIGHT_BG[idx], STATUS_LIGHT_BORDER[idx], STATUS_LIGHT_FG[idx])
    } else {
        (STATUS_DARK_BG[idx], STATUS_DARK_BORDER[idx], STATUS_DARK_FG[idx])
    };
    let (bg_c, ed_c, fg_c) = if text.trim().is_empty() {
        (Vec4::default(), Vec4::default(), hex_vec4(fg_hex))
    } else {
        (hex_vec4(bg_hex), hex_vec4(ed_hex), hex_vec4(fg_hex))
    };
    let mut bg = chip.clone();
    if !bg.is_empty() {
        script_apply_eval!(cx, bg, {draw_bg +:{light:#(l) tone:#(t) bg_color:#(bg_c) border_color:#(ed_c)}});
    }
    let mut lbl = chip.widget(cx, ids!(chip_text));
    if !lbl.is_empty() {
        lbl.set_text(cx, text);
        script_apply_eval!(cx, lbl, {draw_text +:{light:#(l) tone:#(t) fg_color:#(fg_c)}});
    }
}

pub fn set_banner_tone(cx: &mut Cx, banner: &WidgetRef, text: &str, light: bool, tone: u8) {
    let l = if light { 1.0 } else { 0.0 };
    let idx = tone.min(3) as usize;
    let t = idx as f64;
    let (bg_hex, ed_hex, fg_hex) = if light {
        (STATUS_LIGHT_BG[idx], STATUS_LIGHT_BORDER[idx], STATUS_LIGHT_FG[idx])
    } else {
        (STATUS_DARK_BG[idx], STATUS_DARK_BORDER[idx], STATUS_DARK_FG[idx])
    };
    let (bg_c, ed_c, fg_c) = if text.trim().is_empty() {
        (Vec4::default(), Vec4::default(), hex_vec4(fg_hex))
    } else {
        (hex_vec4(bg_hex), hex_vec4(ed_hex), hex_vec4(fg_hex))
    };
    let mut bg = banner.clone();
    if !bg.is_empty() {
        script_apply_eval!(cx, bg, {draw_bg +:{light:#(l) tone:#(t) bg_color:#(bg_c) border_color:#(ed_c)}});
    }
    let mut lbl = banner.widget(cx, ids!(banner_text));
    if !lbl.is_empty() {
        lbl.set_text(cx, text);
        script_apply_eval!(cx, lbl, {draw_text +:{light:#(l) tone:#(t) fg_color:#(fg_c)}});
    }
}

pub fn set_toggle_active(cx: &mut Cx, btn: &WidgetRef, active: bool) {
    let on = if active { 1.0_f64 } else { 0.0_f64 };
    let mut styled = btn.clone();
    script_apply_eval!(cx, styled, {
        draw_bg +:{on:#(on)}
        draw_text +:{on:#(on)}
    });
}

/// Toggle both click handling and shader disabled visuals immediately (Makepad's
/// `Button::set_enabled` alone leaves `draw_bg.disabled == 0.0`).
pub fn set_button_enabled(cx: &mut Cx, btn: &WidgetRef, enabled: bool) {
    btn.as_button().set_enabled(cx, enabled);
    btn.set_disabled(cx, !enabled);
    let dis = if enabled { 0.0_f64 } else { 1.0_f64 };
    let mut styled = btn.clone();
    script_apply_eval!(cx, styled, {
        draw_bg +:{disabled:#(dis)}
        draw_text +:{disabled:#(dis)}
    });
}

/// Keep disclosure arrow prefix (`▸`/`▾`) and active highlight synchronized.
pub fn set_disclosure_open(cx: &mut Cx, btn: &WidgetRef, open: bool, title: &str) {
    let arrow = if open { "▾" } else { "▸" };
    btn.set_text(cx, &format!("{arrow} {title}"));
    set_toggle_active(cx, btn, open);
}

/// Append a child widget into either a plain `View` or a `RoboticsPage`-backed
/// Web surface (`Card`, `SubCard`, `InspectorDrawer`, `ContextBreadcrumbBar`).
pub fn append_web_child(cx: &mut Cx, parent: &WidgetRef, id: LiveId, child: WidgetRef) {
    if let Some(mut view) = parent.borrow_mut::<View>() {
        view.children.push((id, child));
    } else if let Some(mut page) = parent.borrow_mut::<RoboticsPage>() {
        page.push_child(id, child);
    } else {
        debug_assert!(
            false,
            "append_web_child called on unsupported container for child {id}"
        );
    }
    cx.widget_tree_mark_dirty(parent.widget_uid());
    parent.redraw(cx);
}

/// Remove all children from either a plain `View` or a `RoboticsPage`-backed Web surface.
pub fn clear_web_children(cx: &mut Cx, parent: &WidgetRef) {
    if let Some(mut view) = parent.borrow_mut::<View>() {
        view.children.clear();
    } else if let Some(mut page) = parent.borrow_mut::<RoboticsPage>() {
        page.clear_children();
    }
    cx.widget_tree_mark_dirty(parent.widget_uid());
    parent.redraw(cx);
}

/// Toggle selected visual treatment (brand-blue 2px border + soft tint fill) on a Web SurfaceCard.
fn apply_selectable_card_style(cx: &mut Cx, card: &WidgetRef, selected: bool, light: bool) {
    let l = if light { 1.0_f64 } else { 0.0_f64 };
    let sel = if selected { 1.0_f64 } else { 0.0_f64 };
    let mut c = card.clone();
    script_apply_eval!(cx, c, { draw_bg +:{ light:#(l) selected:#(sel) } });
}

/// Build an elevated Web-SaaS card (`#FFFFFF` light / `#1B2028` dark, 8px radius, crisp border).
pub fn make_web_surface_card(cx: &mut Cx, selected: bool, light: bool) -> WidgetRef {
    let card = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Card{width:Fill height:Fit flow:Down}
        });
        WidgetRef::script_from_value(vm, v)
    });
    apply_selectable_card_style(cx, &card, selected, light);
    card
}

/// Build a nested Web-SaaS subsurface group card (`#F8FAFC` light / `#212733` dark) for Key-Value rows.
pub fn make_web_subcard(cx: &mut Cx, light: bool) -> WidgetRef {
    let card = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.SubCard{width:Fill height:Fit flow:Down}
        });
        WidgetRef::script_from_value(vm, v)
    });
    let l = if light { 1.0_f64 } else { 0.0_f64 };
    let mut c = card.clone();
    script_apply_eval!(cx, c, { draw_bg +:{ light:#(l) } });
    card
}

/// Build a crisp Web-SaaS Key-Value metadata row (muted 104px label + primary wrapping value).
pub fn make_web_kv_row(cx: &mut Cx, key: &str, value: &str) -> WidgetRef {
    let row = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{
                width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.0}
                kv_k := mod.widgets.robotics.Caption{width:104 max_lines:2 text:""}
                kv_v := mod.widgets.robotics.Body{width:Fill max_lines:4 text:""}
            }
        });
        WidgetRef::script_from_value(vm, v)
    });
    row.label(cx, ids!(kv_k)).set_text(cx, key);
    row.label(cx, ids!(kv_v)).set_text(cx, value);
    row
}

/// Build a contextual Inspector drawer header (`[StatusChip]` + title + `✕` close button).
pub fn make_web_inspector_header(
    cx: &mut Cx,
    badge_text: &str,
    badge_tone: u8,
    title: &str,
    light: bool,
) -> (WidgetRef, WidgetRef) {
    let row = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{
                width:Fill height:Fit flow:Down spacing:6
                View{
                    width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}
                    insp_badge := mod.widgets.robotics.StatusChip{}
                    View{width:Fill height:1}
                    insp_close := mod.widgets.robotics.HelpBtn{text:"✕"}
                }
                insp_title := mod.widgets.robotics.Title{width:Fill max_lines:2 text:""}
            }
        });
        WidgetRef::script_from_value(vm, v)
    });
    let chip = row.widget(cx, ids!(insp_badge));
    set_chip_tone(cx, &chip, badge_text, light, badge_tone);
    row.label(cx, ids!(insp_title)).set_text(cx, title);
    let close_btn = row.widget(cx, ids!(insp_close));
    (row, close_btn)
}

/// Fold absolute local paths to `<数据目录>/...` or `…/<parent>/<leaf>` for narrow UI cards.
pub fn compact_display_path(
    path: &std::path::Path,
    data_root: &std::path::Path,
    en: bool,
) -> String {
    if !data_root.as_os_str().is_empty() {
        if let Ok(rel) = path.strip_prefix(data_root) {
            let root_tag = if en { "data" } else { "数据目录" };
            return format!("<{root_tag}>/{}", rel.display());
        }
    }
    let comps: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .filter(|s| !s.is_empty() && s != "/" && s != "\\")
        .collect();
    if comps.len() > 2 {
        format!("…/{}/{}", comps[comps.len() - 2], comps[comps.len() - 1])
    } else {
        path.display().to_string()
    }
}

pub fn fmt_opt_u64(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "—".into())
}

pub fn fmt_opt_f64(v: Option<f64>) -> String {
    v.map(|f| format!("{f:.4}")).unwrap_or_else(|| "—".into())
}

pub fn localize_quality_tag<'a>(tag: &'a str, en: bool) -> std::borrow::Cow<'a, str> {
    let mapped = match tag {
        "slow_start" => Some(("起步迟滞", "Slow start")),
        "high_jitter" => Some(("轨迹抖动", "High jitter")),
        "frame_drop" => Some(("存在丢帧", "Frame drop")),
        "static_tail" => Some(("末尾静止", "Static tail")),
        "incomplete" => Some(("未完成", "Incomplete")),
        "collision_suspect" | "collision" => Some(("疑似碰撞", "Collision")),
        "clean" => Some(("完整流畅", "Clean")),
        "smooth" => Some(("平稳", "Smooth")),
        "edge_case" => Some(("边界样本", "Edge case")),
        "re_grasp" => Some(("二次抓取", "Re-grasp")),
        "slow_end" => Some(("收尾偏慢", "Slow end")),
        "grasp_slip" => Some(("抓取打滑", "Grasp slip")),
        "occluded_cam" => Some(("相机遮挡", "Occluded cam")),
        _ => None,
    };
    match mapped {
        Some((zh, e)) => std::borrow::Cow::Borrowed(if en { e } else { zh }),
        None => std::borrow::Cow::Borrowed(tag),
    }
}

pub fn format_quality_tags(tags: &[String], en: bool) -> String {
    if tags.is_empty() {
        return if en {
            "none".into()
        } else {
            "无异常标签".into()
        };
    }
    let sep = if en { ", " } else { "、" };
    tags.iter()
        .map(|t| localize_quality_tag(t, en).into_owned())
        .collect::<Vec<_>>()
        .join(sep)
}

pub fn localize_cloud_error(raw: &str, en: bool) -> String {
    if en {
        return raw.to_string();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("cannot reach cloud")
        || lower.contains("connection refused")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("e_cloud_unreachable")
    {
        return format!(
            "无法连接云端服务：请检查全局设置中的云端地址或开启本机测试服务（{}）",
            truncate_display_units(raw, 48)
        );
    }
    raw.to_string()
}

pub fn localize_cloud_status_label(status: &str, en: bool) -> &'static str {
    match status {
        "PENDING" => if en { "Pending" } else { "待领取" },
        "CLAIMED" => if en { "Claimed" } else { "已领取" },
        "IN_PROGRESS" => if en { "In Progress" } else { "采集中" },
        "UPDATED" => if en { "Updated" } else { "已更新" },
        "COMPLETED" => if en { "Completed" } else { "已完成" },
        "CANCELLED" => if en { "Taken Down" } else { "已下架" },
        "ARCHIVED" => if en { "Archived" } else { "已归档" },
        _ => if en { "Unknown" } else { "未知状态" },
    }
}

/// WCAG 2.2 relative luminance for a packed `0xRRGGBB` sRGB color.
#[cfg(test)]
pub(crate) fn srgb_luminance(hex: u32) -> f64 {
    let chan = |shift: u32| -> f64 {
        let s = ((hex >> shift) & 0xFF) as f64 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * chan(16) + 0.7152 * chan(8) + 0.0722 * chan(0)
}

/// WCAG 2.2 contrast ratio between two `0xRRGGBB` sRGB colors.
#[cfg(test)]
pub(crate) fn wcag_contrast(fg: u32, bg: u32) -> f64 {
    let (l1, l2) = (srgb_luminance(fg), srgb_luminance(bg));
    (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
}

#[cfg(test)]
pub(crate) fn hue_degrees(hex: u32) -> f64 {
    let r = ((hex >> 16) & 0xFF) as f64 / 255.0;
    let g = ((hex >> 8) & 0xFF) as f64 / 255.0;
    let b = (hex & 0xFF) as f64 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    if d <= 1e-9 {
        return 0.0;
    }
    let h = if (max - r).abs() <= 1e-9 {
        ((g - b) / d).rem_euclid(6.0)
    } else if (max - g).abs() <= 1e-9 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h * 60.0
}

#[cfg(test)]
mod wcag_tests {
    use super::*;

    const COLOR_DANGER_BG: u32 = 0xC82333;
    const COLOR_DANGER_HOVER: u32 = 0xB92230;
    const COLOR_DANGER_DOWN: u32 = 0x9A1B27;
    const COLOR_DANGER_FG: u32 = 0xFFFFFF;
    const COLOR_SOFT_DANGER_LIGHT_BG: u32 = 0xFCECEF;
    const COLOR_SOFT_DANGER_DARK_BG: u32 = 0x3B2025;
    const COLOR_LIGHT_PAGE_BG: u32 = COLOR_LIGHT_CANVAS_BG;
    const COLOR_DARK_PAGE_BG: u32 = COLOR_DARK_CANVAS_BG;

    #[test]
    fn gate_b_s4_wcag_22_contrast_hue_and_shader_parity() {
        // Verify shader-only palette literals stay in sync with live script_mod! definitions.
        let src = include_str!("style.rs");
        let start = src.find("script_mod! {").expect("script_mod! block");
        let end = src.find("pub fn light(").expect("end of script_mod! block");
        let shader_src = &src[start..end];
        for (name, hex) in [
            ("COLOR_DANGER_BG", COLOR_DANGER_BG),
            ("COLOR_DANGER_HOVER", COLOR_DANGER_HOVER),
            ("COLOR_DANGER_DOWN", COLOR_DANGER_DOWN),
            ("COLOR_DANGER_FG", COLOR_DANGER_FG),
            ("COLOR_SOFT_DANGER_LIGHT_BG", COLOR_SOFT_DANGER_LIGHT_BG),
            ("COLOR_SOFT_DANGER_DARK_BG", COLOR_SOFT_DANGER_DARK_BG),
            ("COLOR_LIGHT_PAGE_BG", COLOR_LIGHT_PAGE_BG),
            ("COLOR_LIGHT_CARD_BORDER", COLOR_LIGHT_CARD_BORDER),
            ("COLOR_DARK_PAGE_BG", COLOR_DARK_PAGE_BG),
            ("COLOR_DARK_CARD_BORDER", COLOR_DARK_CARD_BORDER),
        ] {
            let needle = format!("#x{hex:06X}");
            assert!(
                shader_src.contains(&needle),
                "Shader drift detected: {name} ({needle}) missing from style.rs script_mod!"
            );
        }

        // Danger E-STOP button: white text on safety red >= 4.5:1 and red hue near 0/360.
        let danger_cr = wcag_contrast(COLOR_DANGER_FG, COLOR_DANGER_BG);
        assert!(danger_cr >= 4.5, "Danger contrast {danger_cr:.2} < 4.5");
        let h = hue_degrees(COLOR_DANGER_BG);
        assert!(h <= 15.0 || h >= 345.0, "Danger hue {h:.1} not in red interval");

        // REAL amber status tone (STATUS_*[2]) stays strictly in amber hue interval [30, 50].
        for (name, hex) in [
            ("STATUS_LIGHT_BORDER[2]", STATUS_LIGHT_BORDER[2]),
            ("STATUS_LIGHT_FG[2]", STATUS_LIGHT_FG[2]),
            ("STATUS_DARK_BORDER[2]", STATUS_DARK_BORDER[2]),
            ("STATUS_DARK_FG[2]", STATUS_DARK_FG[2]),
        ] {
            let ah = hue_degrees(hex);
            assert!((30.0..=50.0).contains(&ah), "{name} hue {ah:.1} out of amber range [30,50]");
        }

        // Primary engineering blue CTA: white text >= 4.5:1.
        let pri_cr = wcag_contrast(COLOR_PRIMARY_FG, COLOR_PRIMARY_BG);
        assert!(pri_cr >= 4.5, "Primary contrast {pri_cr:.2} < 4.5");

        // v1.8 Tier-1 PluginPrimaryTab & Tier-2 SubFeatureBar tokens (WCAG 2.2 AA & 1.4.11).
        assert!(wcag_contrast(0x163E7A, 0xEBF3FF) >= 4.5);
        assert!(wcag_contrast(0xCFE4FF, 0x1A2F4C) >= 4.5);
        assert!(wcag_contrast(0x4E5865, 0xF8FAFC) >= 4.5);
        assert!(wcag_contrast(0xA8B3C2, 0x1E232B) >= 4.5);
        assert!(wcag_contrast(0x2557A7, 0xF8FAFC) >= 3.0);
        assert!(wcag_contrast(0x60A5FA, 0x1E232B) >= 3.0);
        assert!(wcag_contrast(0x737E8E, 0xECEFF3) >= 3.0);
        assert!(wcag_contrast(0x6D7888, 0x16191E) >= 3.0);

        // SoftDanger Discard button text >= 4.5:1 in both themes.
        assert!(wcag_contrast(COLOR_SOFT_DANGER_LIGHT_FG, COLOR_SOFT_DANGER_LIGHT_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_SOFT_DANGER_DARK_FG, COLOR_SOFT_DANGER_DARK_BG) >= 4.5);

        // Interactive button & input borders >= 3.0:1 vs card/btn surfaces (WCAG 1.4.11).
        let border_vs_card = wcag_contrast(COLOR_LIGHT_BTN_BORDER, COLOR_LIGHT_CARD_BG);
        let border_vs_btn = wcag_contrast(COLOR_LIGHT_BTN_BORDER, COLOR_LIGHT_BTN_BG);
        assert!(border_vs_card >= 3.0, "Light border vs card {border_vs_card:.2} < 3.0");
        assert!(border_vs_btn >= 3.0, "Light border vs btn {border_vs_btn:.2} < 3.0");

        // Enabled body & muted text >= 4.5:1 in both light and dark themes.
        assert!(wcag_contrast(COLOR_LIGHT_TEXT, COLOR_LIGHT_BTN_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_LIGHT_TEXT, COLOR_LIGHT_CARD_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_LIGHT_MUTED_TEXT, COLOR_LIGHT_CARD_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_LIGHT_MUTED_TEXT, COLOR_LIGHT_PAGE_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_DARK_TEXT, COLOR_DARK_BTN_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_DARK_MUTED_TEXT, COLOR_DARK_CARD_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_DARK_MUTED_TEXT, COLOR_DARK_PAGE_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_DARK_BTN_BORDER, COLOR_DARK_CARD_BG) >= 3.0);

        // Distinct enabled vs disabled separation in light mode.
        let en_lum = srgb_luminance(COLOR_LIGHT_BTN_BG);
        let dis_lum = srgb_luminance(COLOR_LIGHT_BTN_DISABLED_BG);
        assert!(en_lum - dis_lum >= 0.12, "enabled/disabled delta too small: {}", en_lum - dis_lum);
        assert!(wcag_contrast(COLOR_LIGHT_TEXT, COLOR_LIGHT_BTN_BG) > wcag_contrast(COLOR_LIGHT_BTN_DISABLED_FG, COLOR_LIGHT_BTN_DISABLED_BG));

        // StatusChip & StatusBanner 4 tones: text >= 4.5:1 vs own bg, border >= 3.0:1 vs card bg.
        for tone in 0..4 {
            let l_fg = wcag_contrast(STATUS_LIGHT_FG[tone], STATUS_LIGHT_BG[tone]);
            let l_bd = wcag_contrast(STATUS_LIGHT_BORDER[tone], COLOR_LIGHT_CARD_BG);
            assert!(l_fg >= 4.5, "Light status tone {tone} fg/bg {l_fg:.2} < 4.5");
            assert!(l_bd >= 3.0, "Light status tone {tone} border/card {l_bd:.2} < 3.0");

            let d_fg = wcag_contrast(STATUS_DARK_FG[tone], STATUS_DARK_BG[tone]);
            let d_bd = wcag_contrast(STATUS_DARK_BORDER[tone], COLOR_DARK_CARD_BG);
            assert!(d_fg >= 4.5, "Dark status tone {tone} fg/bg {d_fg:.2} < 4.5");
            assert!(d_bd >= 3.0, "Dark status tone {tone} border/card {d_bd:.2} < 3.0");
        }

        // P0-1 PICO 4 short-URL & 6-digit PIN card: WCAG 2.2 AA >= 4.5:1 text + >= 3.0:1 border + blue hue.
        for (name, hex) in [
            ("COLOR_PAIR_LIGHT_BG", COLOR_PAIR_LIGHT_BG),
            ("COLOR_PAIR_LIGHT_BORDER", COLOR_PAIR_LIGHT_BORDER),
            ("COLOR_PAIR_LIGHT_FG", COLOR_PAIR_LIGHT_FG),
            ("COLOR_PAIR_DARK_BG", COLOR_PAIR_DARK_BG),
            ("COLOR_PAIR_DARK_BORDER", COLOR_PAIR_DARK_BORDER),
            ("COLOR_PAIR_DARK_FG", COLOR_PAIR_DARK_FG),
        ] {
            let needle = format!("#x{hex:06X}");
            assert!(
                shader_src.contains(&needle),
                "Shader drift detected: {name} ({needle}) missing from style.rs script_mod!"
            );
        }
        let pair_l_cr = wcag_contrast(COLOR_PAIR_LIGHT_FG, COLOR_PAIR_LIGHT_BG);
        let pair_d_cr = wcag_contrast(COLOR_PAIR_DARK_FG, COLOR_PAIR_DARK_BG);
        let pair_l_bd = wcag_contrast(COLOR_PAIR_LIGHT_BORDER, COLOR_LIGHT_CARD_BG);
        let pair_d_bd = wcag_contrast(COLOR_PAIR_DARK_BORDER, COLOR_DARK_CARD_BG);
        assert!(pair_l_cr >= 4.5, "Light pair card fg/bg {pair_l_cr:.2} < 4.5");
        assert!(pair_d_cr >= 4.5, "Dark pair card fg/bg {pair_d_cr:.2} < 4.5");
        assert!(pair_l_bd >= 3.0, "Light pair border/card {pair_l_bd:.2} < 3.0");
        assert!(pair_d_bd >= 3.0, "Dark pair border/card {pair_d_bd:.2} < 3.0");
        let l_hue = hue_degrees(COLOR_PAIR_LIGHT_BORDER);
        let d_hue = hue_degrees(COLOR_PAIR_DARK_BORDER);
        assert!((200.0..=240.0).contains(&l_hue), "Light pair border hue {l_hue:.1} out of blue range");
        assert!((200.0..=240.0).contains(&d_hue), "Dark pair border hue {d_hue:.1} out of blue range");

        // G55 DropDown PopupMenuFlat & PopupMenuItem padding + WCAG 2.2 AA contrast.
        for (name, hex) in [
            ("COLOR_POPUP_LIGHT_BG", COLOR_POPUP_LIGHT_BG),
            ("COLOR_POPUP_LIGHT_BORDER", COLOR_POPUP_LIGHT_BORDER),
            ("COLOR_POPUP_LIGHT_HOVER_BG", COLOR_POPUP_LIGHT_HOVER_BG),
            ("COLOR_POPUP_LIGHT_HOVER_FG", COLOR_POPUP_LIGHT_HOVER_FG),
            ("COLOR_POPUP_DARK_BG", COLOR_POPUP_DARK_BG),
            ("COLOR_POPUP_DARK_BORDER", COLOR_POPUP_DARK_BORDER),
            ("COLOR_POPUP_DARK_HOVER_BG", COLOR_POPUP_DARK_HOVER_BG),
            ("COLOR_POPUP_DARK_HOVER_FG", COLOR_POPUP_DARK_HOVER_FG),
        ] {
            let needle = format!("#x{hex:06X}");
            assert!(
                shader_src.contains(&needle),
                "Shader drift detected: {name} ({needle}) missing from style.rs script_mod!"
            );
        }
        assert!(shader_src.contains("padding:Inset{left:5.0 right:5.0 top:5.0 bottom:5.0}"));
        assert!(shader_src.contains("padding:Inset{left:26.0 right:12.0 top:0.0 bottom:0.0}"));
        assert!(wcag_contrast(COLOR_LIGHT_TEXT, COLOR_POPUP_LIGHT_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_POPUP_LIGHT_HOVER_FG, COLOR_POPUP_LIGHT_HOVER_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_POPUP_LIGHT_BORDER, COLOR_POPUP_LIGHT_BG) >= 3.0);
        assert!(wcag_contrast(0xF0F4F8, COLOR_POPUP_DARK_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_POPUP_DARK_HOVER_FG, COLOR_POPUP_DARK_HOVER_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_PRIMARY_FG, COLOR_PRIMARY_BG) >= 4.5);

        // v2.0.2 Carbon P1-4: Web-SaaS KPI icon tiles, Slider track border, MonoChip/OutlineTag,
        // and host chrome subnav/safety pill contrast checks (WCAG 2.2 AA).
        for tone in 0..=5u8 {
            let (l_bg, l_fg) = crate::web_kit::kpi_tone_colors(tone, true);
            let (d_bg, d_fg) = crate::web_kit::kpi_tone_colors(tone, false);
            assert!(
                wcag_contrast(l_fg, l_bg) >= 3.0,
                "Light KPI tone {tone} contrast {:.2} < 3.0",
                wcag_contrast(l_fg, l_bg)
            );
            assert!(
                wcag_contrast(d_fg, d_bg) >= 3.0,
                "Dark KPI tone {tone} contrast {:.2} < 3.0",
                wcag_contrast(d_fg, d_bg)
            );
        }
        assert!(
            wcag_contrast(0x64748B, COLOR_LIGHT_SUBSURFACE_BG) >= 3.0,
            "Light Slider track border vs subsurface < 3.0"
        );
        assert!(
            wcag_contrast(0x7B8798, COLOR_DARK_SUBSURFACE_BG) >= 3.0,
            "Dark Slider track border vs subsurface < 3.0"
        );
        assert!(wcag_contrast(COLOR_LIGHT_SECONDARY_TEXT, COLOR_LIGHT_CARD_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_LIGHT_SECONDARY_TEXT, COLOR_LIGHT_PAGE_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_DARK_SECONDARY_TEXT, COLOR_DARK_CARD_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_DARK_SECONDARY_TEXT, COLOR_DARK_PAGE_BG) >= 4.5);
        assert!(shader_src.contains(&format!("#x{COLOR_LIGHT_SECONDARY_TEXT:06X}")));
        assert!(shader_src.contains(&format!("#x{COLOR_DARK_SECONDARY_TEXT:06X}")));
        assert!(shader_src.contains("mod.widgets.robotics.Ghost="));
        assert!(shader_src.contains("border_radius:4.0"));
        assert!(shader_src.contains("font_size:10.5"));
        assert!(shader_src.contains("font_size:9.5"));
        assert!(wcag_contrast(0x5D6878, 0xF1F3F6) >= 4.5, "MonoChip light fg/bg < 4.5");
        assert!(wcag_contrast(0x8B949E, 0x1C222B) >= 4.5, "MonoChip dark fg/bg < 4.5");
        assert!(wcag_contrast(0x5D6878, 0xF8FAFC) >= 4.5, "OutlineTag light fg/bg < 4.5");
        assert!(wcag_contrast(0x8B949E, 0x161B22) >= 4.5, "OutlineTag dark fg/bg < 4.5");
        assert!(wcag_contrast(0x1D4ED8, 0xFFFFFF) >= 4.5, "subnav_active_item light < 4.5");
        assert!(wcag_contrast(0x60A5FA, 0x161B22) >= 4.5, "subnav_active_item dark < 4.5");
        assert!(wcag_contrast(0x1E6F43, 0xFFFFFF) >= 3.0, "header_safety_pill ok border light < 3.0");
        assert!(wcag_contrast(0x9A6100, 0xFFFFFF) >= 3.0, "header_safety_pill warn border light < 3.0");

        // M2 R-08: RoboticsViewport empty canvas matches viewport.rs and meets >= 4.5:1 text contrast.
        let viewport_src = include_str!("viewport.rs");
        assert!(
            viewport_src.contains(&format!("#x{COLOR_DARK_VIEWPORT_BG:06X}")),
            "viewport.rs missing COLOR_DARK_VIEWPORT_BG"
        );
        assert!(
            viewport_src.contains(&format!("#x{COLOR_LIGHT_VIEWPORT_BG:06X}")),
            "viewport.rs missing COLOR_LIGHT_VIEWPORT_BG"
        );
        assert!(wcag_contrast(COLOR_DARK_TEXT, COLOR_DARK_VIEWPORT_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_DARK_MUTED_TEXT, COLOR_DARK_VIEWPORT_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_LIGHT_TEXT, COLOR_LIGHT_VIEWPORT_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_LIGHT_MUTED_TEXT, COLOR_LIGHT_VIEWPORT_BG) >= 4.5);

        // M2 R-11: CheckBox border >= 3.0:1 vs card bg in both themes, checked mark >= 4.5:1.
        assert!(wcag_contrast(COLOR_LIGHT_CHECKBOX_BORDER, COLOR_LIGHT_CARD_BG) >= 3.0);
        assert!(wcag_contrast(COLOR_DARK_CHECKBOX_BORDER, COLOR_DARK_CARD_BG) >= 3.0);
        assert!(wcag_contrast(COLOR_PRIMARY_FG, COLOR_PRIMARY_BG) >= 4.5);
        assert!(wcag_contrast(COLOR_PRIMARY_FG, COLOR_DARK_PRIMARY_BG) >= 4.5);

        // M2 R-16: DropDown paint_theme preserves 34px right padding clear of the chevron.
        let paint_start = src.find("fn paint_theme(").expect("paint_theme block");
        let paint_end = src.find("fn descendants(").expect("end of paint_theme");
        let paint_src = &src[paint_start..paint_end];
        assert!(paint_src.contains("right:34"), "paint_theme must set DropDown right:34");
        assert!(!paint_src.contains("right:24"), "paint_theme must not overwrite DropDown with right:24");

        // v1.9 Web-SaaS canvas / elevated card / selected card / subcard WCAG 2.2 AA & 1.4.11 checks.
        for (name, hex) in [
            ("COLOR_LIGHT_CANVAS_BG", COLOR_LIGHT_CANVAS_BG),
            ("COLOR_DARK_CANVAS_BG", COLOR_DARK_CANVAS_BG),
            ("COLOR_LIGHT_SELECTED_CARD_BG", COLOR_LIGHT_SELECTED_CARD_BG),
            ("COLOR_LIGHT_SELECTED_CARD_BORDER", COLOR_LIGHT_SELECTED_CARD_BORDER),
            ("COLOR_DARK_SELECTED_CARD_BG", COLOR_DARK_SELECTED_CARD_BG),
            ("COLOR_DARK_SELECTED_CARD_BORDER", COLOR_DARK_SELECTED_CARD_BORDER),
            ("COLOR_LIGHT_SUBSURFACE_BG", COLOR_LIGHT_SUBSURFACE_BG),
            ("COLOR_DARK_SUBSURFACE_BG", COLOR_DARK_SUBSURFACE_BG),
        ] {
            let needle = format!("#x{hex:06X}");
            assert!(
                shader_src.contains(&needle),
                "v1.9 shader drift: {name} ({needle}) missing from style.rs script_mod!"
            );
        }
        for bg in [
            COLOR_LIGHT_CANVAS_BG,
            COLOR_LIGHT_CARD_BG,
            COLOR_LIGHT_SELECTED_CARD_BG,
            COLOR_LIGHT_SUBSURFACE_BG,
        ] {
            assert!(
                wcag_contrast(COLOR_LIGHT_TEXT, bg) >= 4.5,
                "v1.9 light text contrast < 4.5 on #{bg:06X}"
            );
            assert!(
                wcag_contrast(COLOR_LIGHT_MUTED_TEXT, bg) >= 4.5,
                "v1.9 light muted text contrast < 4.5 on #{bg:06X}"
            );
        }
        for bg in [
            COLOR_DARK_CANVAS_BG,
            COLOR_DARK_CARD_BG,
            COLOR_DARK_SELECTED_CARD_BG,
            COLOR_DARK_SUBSURFACE_BG,
        ] {
            assert!(
                wcag_contrast(COLOR_DARK_TEXT, bg) >= 4.5,
                "v1.9 dark text contrast < 4.5 on #{bg:06X}"
            );
            assert!(
                wcag_contrast(COLOR_DARK_MUTED_TEXT, bg) >= 4.5,
                "v1.9 dark muted text contrast < 4.5 on #{bg:06X}"
            );
        }
        assert!(wcag_contrast(COLOR_LIGHT_SELECTED_CARD_BORDER, COLOR_LIGHT_CARD_BG) >= 3.0);
        assert!(wcag_contrast(COLOR_LIGHT_SELECTED_CARD_BORDER, COLOR_LIGHT_SELECTED_CARD_BG) >= 3.0);
        assert!(wcag_contrast(COLOR_DARK_SELECTED_CARD_BORDER, COLOR_DARK_CARD_BG) >= 3.0);
        assert!(wcag_contrast(COLOR_DARK_SELECTED_CARD_BORDER, COLOR_DARK_SELECTED_CARD_BG) >= 3.0);
        assert!(wcag_contrast(STATUS_LIGHT_BORDER[2], COLOR_LIGHT_CARD_BG) >= 3.0);
        assert!(wcag_contrast(STATUS_DARK_BORDER[2], COLOR_DARK_CARD_BG) >= 3.0);
    }

    #[test]
    fn truncate_display_units_respects_ascii_and_cjk_bounds() {
        let units = |s: &str| s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>();
        assert_eq!(truncate_display_units("G1 Demo Project", 16), "G1 Demo Project");
        let ascii = truncate_display_units("G1 Demo Project (g1-demo-proj)", 16);
        assert!(ascii.ends_with('…'), "expected ellipsis: {ascii}");
        assert!(units(&ascii) <= 17, "ascii units out of bound: {ascii}");
        let cjk = truncate_display_units("G1 仓储全身协作项目超长名称示例", 16);
        assert!(cjk.ends_with('…'), "expected ellipsis: {cjk}");
        assert!(units(&cjk) <= 17, "cjk units out of bound: {cjk}");
        let fit = truncate_display_units("中文短名", 16);
        assert_eq!(fit, "中文短名");
    }

    #[test]
    fn red_green_u9d_d09_paint_theme_preserves_open_dropdown_menu_ownership() {
        use makepad_widgets::makepad_draw::cx_draw::CxDraw;
        struct Target {
            pass: DrawPass,
            draw_list: DrawList2d,
            overlay: Overlay,
        }
        impl Target {
            fn new(cx: &mut Cx) -> Self {
                Self {
                    pass: DrawPass::new(cx),
                    draw_list: DrawList2d::new(cx),
                    overlay: cx.with_vm(Overlay::script_new),
                }
            }
            fn draw(&mut self, cx: &mut Cx, root: &WidgetRef) {
                let size = DVec2 { x: 800.0, y: 600.0 };
                self.pass.set_size(cx, size);
                let event = DrawEvent::default();
                let mut draw = CxDraw::new(cx, &event);
                let mut cx2d = Cx2d::new(&mut draw);
                cx2d.begin_pass(&self.pass, None);
                self.draw_list.begin_always(&mut cx2d);
                self.overlay.begin(&mut cx2d);
                cx2d.begin_root_turtle(size, Layout::flow_down());
                root.draw_all(&mut cx2d, &mut Scope::empty());
                cx2d.end_pass_sized_turtle();
                self.overlay.end(&mut cx2d);
                self.draw_list.end(&mut cx2d);
                cx2d.end_pass(&self.pass);
            }
        }

        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let root = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            let value = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{
                    width: Fill height: Fill
                    pick := mod.widgets.robotics.Pick{ width: 200 labels: ["A", "B", "C"] }
                }
            });
            WidgetRef::script_from_value(vm, value)
        });
        let mut target = Target::new(&mut cx);
        target.draw(&mut cx, &root);

        let pick = root.widget(&cx, ids!(pick));
        pick.borrow_mut::<DropDown>().unwrap().set_active(&mut cx);
        target.draw(&mut cx, &root);
        assert!(
            pick.borrow::<DropDown>().unwrap().owns_the_menu(&mut cx),
            "pick must own its PopupMenu after open+draw"
        );

        paint_theme(&mut cx, &root, true);
        paint_theme(&mut cx, &root, false);
        assert!(
            pick.borrow::<DropDown>().unwrap().owns_the_menu(&mut cx),
            "D09: paint_theme must NOT replace popup_menu while DropDown is open"
        );

        pick.borrow_mut::<DropDown>().unwrap().set_closed(&mut cx);
        paint_theme(&mut cx, &root, false);
        paint_theme(&mut cx, &root, true);
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }
}
