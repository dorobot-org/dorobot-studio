use dorobot_studio_plugin::*;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SplitDrag {
    #[default]
    None,
    Left,
    Right,
}

#[derive(Script, Widget)]
pub struct RobotManagerPage {
    #[deref]
    view: View,
    #[rust]
    generation: u64,
    #[rust]
    split_drag: SplitDrag,
    #[rust]
    split_hover: SplitDrag,
    #[rust(284.0)]
    left_width: f64,
    #[rust(328.0)]
    right_width: f64,
    #[rust]
    help_tip_open: bool,
}
impl ScriptHook for RobotManagerPage {
    fn on_after_apply(&mut self, _: &mut ScriptVm, _: &Apply, _: &mut Scope, _: ScriptValue) {
        self.generation = self.generation.wrapping_add(1);
    }
}
// Asymmetric grab zone keeps each 1px divider easy to grab (6px wide) while
// biasing into the central 3D viewport so `rm_split_left` never overlaps
// `rm_left_col`'s flush-right scrollbar and `rm_split_right` never steals
// clicks from `rm_right_col`'s left edge.
fn hit_splitter(rect: Rect, pos: DVec2, pad_left: f64, pad_right: f64) -> bool {
    if rect.size.x < 0.5 || rect.size.y < 1.0 {
        return false;
    }
    pos.x >= rect.pos.x - pad_left
        && pos.x <= rect.pos.x + rect.size.x + pad_right
        && pos.y >= rect.pos.y
        && pos.y <= rect.pos.y + rect.size.y
}

impl RobotManagerPage {
    fn set_splitter_highlight(&mut self, cx: &mut Cx, active: SplitDrag) {
        if self.split_hover == active {
            return;
        }
        let was_active = self.split_hover != SplitDrag::None;
        self.split_hover = active;
        if was_active && active == SplitDrag::None {
            cx.set_cursor(MouseCursor::Default);
        }
        let l = if active == SplitDrag::Left { 1.0_f64 } else { 0.0_f64 };
        let r = if active == SplitDrag::Right { 1.0_f64 } else { 0.0_f64 };
        let mut left = self.view.widget(cx, ids!(rm_split_left));
        if !left.is_empty() {
            script_apply_eval!(cx, left, { draw_bg+:{ active:#(l) } });
        }
        let mut right = self.view.widget(cx, ids!(rm_split_right));
        if !right.is_empty() {
            script_apply_eval!(cx, right, { draw_bg+:{ active:#(r) } });
        }
        self.view.redraw(cx);
    }
}

impl Widget for RobotManagerPage {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let confirm = self.view.widget(cx, ids!(rm_confirm));
        if confirm.as_modal().is_open() {
            self.split_drag = SplitDrag::None;
            self.set_splitter_highlight(cx, SplitDrag::None);
            confirm.handle_event(cx, event, scope);
            return;
        }
        let wizard = self.view.widget(cx, ids!(rm_wizard_modal));
        if !wizard.is_empty() && wizard.as_modal().is_open() {
            self.split_drag = SplitDrag::None;
            self.set_splitter_highlight(cx, SplitDrag::None);
            wizard.handle_event(cx, event, scope);
            return;
        }
        let models_visible = self.view.widget(cx, ids!(rm_models_page)).visible();
        if !models_visible && (self.split_drag != SplitDrag::None || self.split_hover != SplitDrag::None) {
            self.split_drag = SplitDrag::None;
            self.set_splitter_highlight(cx, SplitDrag::None);
        }
        let (left_rect, right_rect) = if models_visible {
            (
                self.view.widget(cx, ids!(rm_split_left)).area().rect(cx),
                self.view.widget(cx, ids!(rm_split_right)).area().rect(cx),
            )
        } else {
            (Rect::default(), Rect::default())
        };
        match event {
            Event::MouseDown(e) => {
                if hit_splitter(left_rect, e.abs, 0.0, 5.0) {
                    self.split_drag = SplitDrag::Left;
                    self.set_splitter_highlight(cx, SplitDrag::Left);
                    cx.set_cursor(MouseCursor::ColResize);
                    return;
                }
                if hit_splitter(right_rect, e.abs, 5.0, 0.0) {
                    self.split_drag = SplitDrag::Right;
                    self.set_splitter_highlight(cx, SplitDrag::Right);
                    cx.set_cursor(MouseCursor::ColResize);
                    return;
                }
            }
            Event::MouseMove(e) if self.split_drag != SplitDrag::None => {
                cx.set_cursor(MouseCursor::ColResize);
                let mut cols = self.view.widget(cx, ids!(rm_columns)).area().rect(cx);
                if cols.size.x < 1.0 {
                    cols = self.view.area().rect(cx);
                }
                if cols.size.x > 360.0 {
                    match self.split_drag {
                        SplitDrag::Left => {
                            let max_w = (cols.size.x - self.right_width - 220.0).max(200.0);
                            self.left_width = (e.abs.x - cols.pos.x).clamp(200.0, max_w.min(520.0));
                            if let Some(mut left) = self
                                .view
                                .widget(cx, ids!(rm_left_col))
                                .borrow_mut::<View>()
                            {
                                left.walk.width = Size::Fixed(self.left_width);
                            }
                            self.view.redraw(cx);
                        }
                        SplitDrag::Right => {
                            let max_w = (cols.size.x - self.left_width - 220.0).max(240.0);
                            self.right_width = (cols.pos.x + cols.size.x - e.abs.x)
                                .clamp(240.0, max_w.min(560.0));
                            if let Some(mut right) = self
                                .view
                                .widget(cx, ids!(rm_right_col))
                                .borrow_mut::<View>()
                            {
                                right.walk.width = Size::Fixed(self.right_width);
                            }
                            self.view.redraw(cx);
                        }
                        SplitDrag::None => {}
                    }
                }
                return;
            }
            Event::MouseMove(e) => {
                if hit_splitter(left_rect, e.abs, 0.0, 5.0) {
                    self.set_splitter_highlight(cx, SplitDrag::Left);
                    cx.set_cursor(MouseCursor::ColResize);
                } else if hit_splitter(right_rect, e.abs, 5.0, 0.0) {
                    self.set_splitter_highlight(cx, SplitDrag::Right);
                    cx.set_cursor(MouseCursor::ColResize);
                } else {
                    self.set_splitter_highlight(cx, SplitDrag::None);
                }
                let help = self.view.widget(cx, ids!(rm_cfg_help));
                let anchor = if help.visible() {
                    help.area().rect(cx)
                } else {
                    Rect::default()
                };
                let hovering_help =
                    anchor.size.x > 1.0 && anchor.size.y > 1.0 && anchor.contains(e.abs);
                if hovering_help != self.help_tip_open {
                    self.help_tip_open = hovering_help;
                    let tip = self.view.tooltip(cx, ids!(rm_help_tip));
                    if hovering_help {
                        tip.show_anchored(
                            cx,
                            tooltip::TooltipAnchor {
                                rect: anchor,
                                side: tooltip::TooltipPosition::Bottom,
                                gap: 6.0,
                                natural_width: None,
                            },
                        );
                    } else {
                        tip.hide(cx);
                    }
                }
            }
            Event::MouseUp(_) | Event::MouseLeave(_) | Event::WindowLostFocus(_)
                if self.split_drag != SplitDrag::None || self.split_hover != SplitDrag::None =>
            {
                let was_dragging = self.split_drag != SplitDrag::None;
                self.split_drag = SplitDrag::None;
                self.set_splitter_highlight(cx, SplitDrag::None);
                if was_dragging {
                    return;
                }
            }
            _ => {}
        }
        self.view.handle_event(cx, event, scope);
    }
    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.view.draw_walk(cx, scope, walk)
    }
}
mod components {
    use super::*;
    script_mod! {
        use mod.prelude.widgets.* use mod.widgets.*
        mod.widgets.robotmanager={}
        mod.widgets.robotmanager.Page=#(RobotManagerPage::register_widget(vm)) {width:Fill height:Fill flow:Down show_bg:true draw_bg+:{light:instance(1.) pixel:fn(){return mix(#x0D1117,#xF6F7F9,self.light)}}}
        mod.widgets.robotmanager.SurfaceCard=mod.widgets.robotics.Card{}
        mod.widgets.robotmanager.SubCard=mod.widgets.robotics.SubCard{}
        mod.widgets.robotmanager.InspectorDrawer=mod.widgets.robotics.InspectorDrawer{}
        mod.widgets.robotmanager.Text=mod.widgets.robotics.Text
        mod.widgets.robotmanager.Body=mod.widgets.robotics.Body{text:"" max_lines:8}
        mod.widgets.robotmanager.Title=mod.widgets.robotics.Title{text:""}
        mod.widgets.robotmanager.Caption=mod.widgets.robotics.Caption{text:""}
        mod.widgets.robotmanager.Action=mod.widgets.robotics.Action{text:""}
        mod.widgets.robotmanager.Ghost=mod.widgets.robotics.Ghost{text:""}
        mod.widgets.robotmanager.Primary=mod.widgets.robotics.Primary{text:""}
        mod.widgets.robotmanager.Danger=mod.widgets.robotics.Danger{text:""}
        mod.widgets.robotmanager.SoftDanger=mod.widgets.robotics.SoftDanger{text:""}
        mod.widgets.robotmanager.PillRail=mod.widgets.robotics.PillRail{}
        mod.widgets.robotmanager.PluginPrimaryTab=mod.widgets.robotics.PluginPrimaryTab{text:""}
        mod.widgets.robotmanager.GroupDivider=mod.widgets.robotics.GroupDivider{}
        mod.widgets.robotmanager.SubFeatureBar=mod.widgets.robotics.SubFeatureBar{}
        mod.widgets.robotmanager.WorkspaceTab=mod.widgets.robotics.WorkspaceTab{text:""}
        mod.widgets.robotmanager.StatusChip=mod.widgets.robotics.StatusChip{}
        mod.widgets.robotmanager.Disclosure=mod.widgets.robotics.Disclosure{text:""}
        mod.widgets.robotmanager.FilterChip=mod.widgets.robotics.FilterChip{text:""}
        mod.widgets.robotmanager.CheckBox=mod.widgets.robotics.CheckBox{}
        mod.widgets.robotmanager.FieldLabel=mod.widgets.robotics.FieldLabel{text:""}
        mod.widgets.robotmanager.ResourceRow=mod.widgets.robotics.ResourceRow{
            text:"" height:36 min_height:36 min_width:0 padding:Inset{left:10. right:10. top:0. bottom:0.}
            label_walk:Walk{width:Fill height:Fit}
            draw_text+:{
                max_lines:1 text_overflow:Ellipsis
                get_color:fn(){
                    let idle=mix(#xD8DEE9,#x20242A,self.light)
                    return mix(idle,#xFFFFFF,self.on)
                }
            }
            draw_bg+:{
                pixel:fn(){
                    let sdf=Sdf2d.viewport(self.pos*self.rect_size)
                    sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,6.0)
                    let idle_bg=mix(#x282C34,#xF2F4F7,self.light)
                    let hov_bg=mix(#x343B46,#xE4E8EF,self.light)
                    let active_green=mix(#x238636,#x1F883D,self.light)
                    sdf.fill_keep(mix(mix(idle_bg,hov_bg,max(self.hover*0.7,self.down)),active_green,self.on))
                    let idle_edge=mix(#x3A4150,#xD9DEE7,self.light)
                    let active_edge=mix(#x2EA043,#x1A7434,self.light)
                    let edge=mix(idle_edge,active_edge,self.on)
                    let focus_edge=mix(#xF29D52,#xA6531C,self.light)
                    sdf.stroke(mix(edge,focus_edge,self.focus),mix(1.0,1.5,max(self.on,self.focus)))
                    return sdf.result
                }
            }
        }
        mod.widgets.robotmanager.Input=mod.widgets.robotics.Input{text:"" empty_text:""}
        mod.widgets.robotmanager.Pick=mod.widgets.robotics.Pick{}
    }
}
/// Self-contained even when Training and Assembly plugins are disabled.
pub fn script_mod(vm: &mut ScriptVm) {
    dorobot_robotics_ui::register(vm);
    components::script_mod(vm);
}

pub fn set_toggle_active(cx: &mut Cx, widget: &WidgetRef, active: bool) {
    let mut w = widget.clone();
    let on = if active { 1.0_f64 } else { 0.0_f64 };
    script_apply_eval!(cx, w, { draw_bg+:{ on:#(on) } draw_text+:{ on:#(on) } });
}

pub fn apply_toast_theme(cx: &mut Cx, root: &WidgetRef, light: bool, is_error: bool) {
    let mut toast = root.widget(cx, ids!(rm_toast.content));
    if toast.is_empty() {
        return;
    }
    let mut label = toast.widget(cx, ids!(tooltip_label));
    match (is_error, light) {
        (false, true) => {
            script_apply_eval!(cx, toast, { draw_bg +: { color: #xECFDF5 border_color: #x22C55E } });
            if !label.is_empty() {
                script_apply_eval!(cx, label, { draw_text +: { color: #x14532D } });
            }
        }
        (false, false) => {
            script_apply_eval!(cx, toast, { draw_bg +: { color: #x143326 border_color: #x2E8B57 } });
            if !label.is_empty() {
                script_apply_eval!(cx, label, { draw_text +: { color: #xDCFCE7 } });
            }
        }
        (true, true) => {
            script_apply_eval!(cx, toast, { draw_bg +: { color: #xFEF2F2 border_color: #xEF4444 } });
            if !label.is_empty() {
                script_apply_eval!(cx, label, { draw_text +: { color: #x991B1B } });
            }
        }
        (true, false) => {
            script_apply_eval!(cx, toast, { draw_bg +: { color: #x3B1619 border_color: #xDC2626 } });
            if !label.is_empty() {
                script_apply_eval!(cx, label, { draw_text +: { color: #xFEE2E2 } });
            }
        }
    }
    toast.redraw(cx);
}

#[cfg(test)]
pub fn theme(cx: &mut Cx, root: &WidgetRef, last: &mut Option<(bool, u64)>) {
    theme_with_toast(cx, root, last, false);
}

pub fn theme_with_toast(
    cx: &mut Cx,
    root: &WidgetRef,
    last: &mut Option<(bool, u64)>,
    toast_is_error: bool,
) {
    let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
    let generation = root
        .borrow::<RobotManagerPage>()
        .map(|v| v.generation)
        .unwrap_or(0);
    if *last == Some((light, generation)) {
        return;
    }
    let value = if light { 1. } else { 0. };
    let mut page = root.clone();
    script_apply_eval!(cx,page,{draw_bg+:{light:#(value)}});
    let mut inspector = root.widget(cx, ids!(rm_inspector));
    if !inspector.is_empty() {
        script_apply_eval!(cx,inspector,{draw_bg+:{light:#(value)}});
    }
    // Theme each subtree individually while leaving `rm_cfg_name` as the stylesheet's
    // untouched plain `TextInput` (matching `dviz` commit 07c50650 so desktop input
    // focus & IME are never broken by `script_apply_eval!` patches).
    for path in [
        ids!(rm_sub_bar) as &[LiveId],
        ids!(rm_list_page),
        ids!(rm_physical_page),
        ids!(rm_teleop_page),
        ids!(rm_hw_page),
        ids!(rm_left_col),
        ids!(rm_split_left),
        ids!(rm_center_col),
        ids!(rm_split_right),
        ids!(rm_context),
        ids!(rm_cfg_header),
        ids!(rm_base_lbl),
        ids!(rm_base_pick),
        ids!(rm_scene_title),
        ids!(rm_scenes),
        ids!(rm_new_scene_lbl),
        ids!(rm_cfg_name_lbl),
        ids!(rm_configure),
        ids!(rm_detail_header),
        ids!(rm_detail_body),
        ids!(rm_footer_box),
    ] {
        let sub = root.widget(cx, path);
        if !sub.is_empty() {
            dorobot_robotics_ui::apply_page_theme(cx, &sub, light);
        }
    }
    let mut modal = root.widget(cx, ids!(rm_confirm.content));
    dorobot_robotics_ui::apply_page_theme(cx, &modal, light);
    let mut wizard = root.widget(cx, ids!(rm_wizard_modal.content));
    if !wizard.is_empty() {
        dorobot_robotics_ui::apply_page_theme(cx, &wizard, light);
    }
    let mut confirm_title = root.widget(cx, ids!(rm_confirm_title));
    let mut confirmation = root.widget(cx, ids!(rm_confirmation));
    let mut help_tip = root.widget(cx, ids!(rm_help_tip.content));
    let mut help_label = help_tip.widget(cx, ids!(tooltip_label));
    if light {
        script_apply_eval!(cx,modal,{draw_bg+:{color:#xFFFFFF border_color:#xCBD5E1}});
        if !wizard.is_empty() {
            script_apply_eval!(cx,wizard,{draw_bg+:{color:#xFFFFFF border_color:#xCBD5E1}});
        }
        script_apply_eval!(cx,confirm_title,{draw_text+:{light:1.0 color:#x1B202B}});
        script_apply_eval!(cx,confirmation,{draw_text+:{light:1.0 color:#x2D3440}});
        script_apply_eval!(cx,help_tip,{draw_bg+:{color:#xF7F8FA}});
        if !help_label.is_empty() {
            script_apply_eval!(cx,help_label,{draw_text+:{color:#x20242A}});
        }
    } else {
        script_apply_eval!(cx,modal,{draw_bg+:{color:#x1E232B border_color:#x3B4454}});
        if !wizard.is_empty() {
            script_apply_eval!(cx,wizard,{draw_bg+:{color:#x1E232B border_color:#x3B4454}});
        }
        script_apply_eval!(cx,confirm_title,{draw_text+:{light:0.0 color:#xF0F3F8}});
        script_apply_eval!(cx,confirmation,{draw_text+:{light:0.0 color:#xD5DCE6}});
        script_apply_eval!(cx,help_tip,{draw_bg+:{color:#x323740}});
        if !help_label.is_empty() {
            script_apply_eval!(cx,help_label,{draw_text+:{color:#xECEFF4}});
        }
    }
    apply_toast_theme(cx, root, light, toast_is_error);
    *last = Some((
        light,
        root.borrow::<RobotManagerPage>()
            .map(|v| v.generation)
            .unwrap_or(0),
    ));
}
