//! Page-local desktop controls. The host's theme and application chrome stay untouched.
use makepad_widgets::*;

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
        draw_bg +:{light:instance(1.0) pixel:fn(){return mix(#x1D2026,#xE1E3E6,self.light)}}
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
    mod.widgets.robotics.Card=mod.widgets.robotics.Page{width:Fill height:Fit flow:Down padding:8.0 spacing:8.0 show_bg:true draw_bg +:{pixel:fn(){
        let sdf=Sdf2d.viewport(self.pos*self.rect_size)
        sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,3.0)
        sdf.fill_keep(mix(#x2B2F36,#xF0F1F3,self.light))
        sdf.stroke(mix(#x454C56,#xAAB0B8,self.light),1.0)
        return sdf.result
    }}}
    mod.widgets.robotics.FloatSurface=#(RoboticsFloatSurface::register_widget(vm)){
        width:Fit height:Fit flow:Right padding:4 spacing:4 cursor:MouseCursor.Default show_bg:true
        draw_bg +:{light:instance(1.0) pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,4.0)
            sdf.fill_keep(mix(#x2B2F36F0,#xF0F1F3F0,self.light))
            sdf.stroke(mix(#x454C56,#xAAB0B8,self.light),1.0)
            return sdf.result
        }}
    }
    mod.widgets.robotics.Action=mod.widgets.nx.NxBtn{height:30 min_height:30 min_width:32 margin:0.0 align:Align{x:0.5 y:0.5} padding:Inset{left:8 right:8 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Text{font_size:12.0} get_color:fn(){return mix(mix(mix(#xECEFF4,#x20242A,self.light),#xFFFFFF,self.on),mix(#x8993A1,#x667180,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,3.0)
            let base=mix(#x3B414B,#xE6E8EB,self.light)
            let hovered=mix(#x4B5665,#xCDD7E5,self.light)
            let pressed=mix(#x252B34,#xBECBDD,self.light)
            let fill=mix(mix(base,hovered,self.hover),pressed,self.down)
            sdf.fill_keep(mix(mix(fill,#x315F98,self.on),mix(#x2C3037,#xD4D7DB,self.light),self.disabled))
            let selected_edge=mix(#x6093D0,#x4779B8,self.light)
            let edge=mix(mix(#x454C56,#xAAB0B8,self.light),selected_edge,self.on)
            let focus_color=mix(mix(#xF29D52,#xA6531C,self.light),#xF29D52,self.on)
            sdf.stroke(mix(edge,focus_color,self.focus),1.0+0.5*self.focus)
            return sdf.result
        }}
        animator +:{hover +:{
            off +:{from:{all:Forward{duration:0.12}}}
            on +:{from:{all:Forward{duration:0.12}} apply:{draw_bg:{down:0.0 hover:1.0} draw_text:{down:0.0 hover:1.0}}}
            down +:{from:{all:Forward{duration:0.08}}}
        }}
    }
    mod.widgets.robotics.Primary=mod.widgets.robotics.Action{height:30 min_height:30 padding:Inset{left:12 right:12 top:0 bottom:0}
        draw_text +:{text_style:mod.widgets.robotics.Text{font_size:12.0} get_color:fn(){return mix(#xFFFFFF,mix(#x8993A1,#x667180,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,3.0)
            let fill=mix(#x315F98,#x244D7A,max(self.down,self.hover*0.5))
            sdf.fill_keep(mix(fill,mix(#x2C3037,#xD4D7DB,self.light),self.disabled))
            sdf.stroke(mix(#x00000000,#xF29D52,self.focus),1.5)
            return sdf.result
        }}
    }
    mod.widgets.robotics.Quiet=mod.widgets.robotics.Action{height:30 min_height:30}
    mod.widgets.robotics.Tab=mod.widgets.robotics.Action{width:Fill height:30 min_height:30}
    // Navigation and resource selection are flat editor surfaces. Raised
    // controls remain reserved for commands and editable values.
    mod.widgets.robotics.WorkspaceTab=mod.widgets.robotics.Action{
        draw_text +:{get_color:fn(){return mix(mix(mix(#xECEFF4,#x20242A,self.light),mix(#x93B9E8,#x244D7A,self.light),self.on),mix(#x8993A1,#x667180,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.0,0.0,self.rect_size.x,self.rect_size.y,0.0)
            let panel=mix(#x24272D,#xD4D7DB,self.light)
            let hovered=mix(#x4B5665,#xCDD7E5,self.light)
            sdf.fill(mix(mix(panel,hovered,max(self.hover*0.6,self.down)),mix(#x344A64,#xBDD0E7,self.light),self.on))
            sdf.rect(0.0,self.rect_size.y-2.0,self.rect_size.x,2.0)
            sdf.fill(mix(#x315F9800,#x4779B8,self.on))
            sdf.box(1.0,1.0,self.rect_size.x-2.0,self.rect_size.y-2.0,2.0)
            sdf.stroke(mix(#xF29D5200,mix(#xF29D52,#xA6531C,self.light),self.focus),1.5)
            return sdf.result
        }}
    }
    mod.widgets.robotics.Disclosure=mod.widgets.robotics.Action{width:Fill align:Align{x:0.0 y:0.5}
        draw_text +:{get_color:fn(){return mix(mix(mix(#xECEFF4,#x20242A,self.light),mix(#x93B9E8,#x244D7A,self.light),self.on),mix(#x8993A1,#x667180,self.light),self.disabled)}}
        draw_bg +:{pixel:fn(){
            let sdf=Sdf2d.viewport(self.pos*self.rect_size)
            sdf.box(0.5,0.5,self.rect_size.x-1.0,self.rect_size.y-1.0,3.0)
            let base=mix(#x24272D,#xD4D7DB,self.light)
            let hover=mix(#x3B414B,#xCDD7E5,self.light)
            sdf.fill_keep(mix(mix(base,hover,max(self.hover*0.6,self.down)),mix(#x344A64,#xBDD0E7,self.light),self.on*0.5))
            sdf.stroke(mix(mix(#x454C56,#xAAB0B8,self.light),mix(#xF29D52,#xA6531C,self.light),self.focus),1.0)
            return sdf.result
        }}
    }
    mod.widgets.robotics.ResourceRow=mod.widgets.robotics.Action{width:Fill align:Align{x:0.0 y:0.5}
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
    mod.widgets.robotics.Input=TextInput{text:"" empty_text:"" width:Fill height:30 margin:0 padding:Inset{left:8 right:8 top:6 bottom:6} draw_bg +:{border_radius:3.0 border_size:1.0 border_color:#x7B8491 border_color_hover:#x697482 border_color_down:#xA6531C border_color_empty:#x7B8491 border_color_focus:#xA6531C} draw_text +:{text_style:mod.widgets.robotics.Text{font_size:12.0}}}
    mod.widgets.robotics.Pick=DropDown{popup_menu:PopupMenu{width:430 menu_item:PopupMenuItem{draw_text +:{text_style:mod.widgets.robotics.Text{font_size:12.0}}}} popup_max_height:480 width:Fill height:30 margin:0 padding:Inset{left:8 right:24 top:0 bottom:0} draw_bg +:{border_radius:3.0 border_size:1.0 border_color:#x7B8491 border_color_hover:#x697482 border_color_down:#xA6531C border_color_focus:#xA6531C} draw_text +:{text_style:mod.widgets.robotics.Text{font_size:12.0}}}
    mod.widgets.robotics.TextLabel=Label{draw_text +:{light:instance(1.0) muted:instance(0.0) get_color:fn(){return mix(mix(#xECEFF4,#x20242A,self.light),mix(#xABB3BF,#x555E69,self.light),self.muted)}}}
    mod.widgets.robotics.Title=mod.widgets.robotics.TextLabel{width:Fill max_lines:1 text_overflow:Ellipsis draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:14.0}}}
    mod.widgets.robotics.Section=mod.widgets.robotics.TextLabel{width:Fill max_lines:1 text_overflow:Ellipsis draw_text +:{text_style:mod.widgets.robotics.Heading{font_size:14.0}}}
    mod.widgets.robotics.Body=mod.widgets.robotics.TextLabel{width:Fill max_lines:4 draw_text +:{text_style:mod.widgets.robotics.Text{font_size:12.0}}}
    mod.widgets.robotics.FieldLabel=mod.widgets.robotics.TextLabel{width:Fill max_lines:2 draw_text +:{text_style:mod.widgets.robotics.Text{font_size:12.0}}}
    mod.widgets.robotics.Caption=mod.widgets.robotics.TextLabel{width:Fill max_lines:3 draw_text +:{muted:1.0 text_style:mod.widgets.robotics.Text{font_size:11.0}}}
    mod.widgets.robotics.Notice=Label{width:Fill max_lines:4 draw_text +:{
        light:instance(1.0) error:instance(0.0)
        text_style:mod.widgets.robotics.Text{font_size:12.0}
        get_color:fn(){return mix(mix(#xECEFF4,#x20242A,self.light),mix(#xFF6961,#xB42318,self.light),self.error)}
    }}
    mod.widgets.robotics.Menu=MenuLayer{width:0 height:0 draw_bg+:{radius:3.0}
        draw_label+:{text_style:mod.widgets.robotics.Text{font_size:12.0} ink_centered:true}
        draw_section+:{text_style:mod.widgets.robotics.Text{font_size:11.0} ink_centered:true}
        draw_shortcut+:{text_style:mod.widgets.robotics.Text{font_size:11.0} ink_centered:true}
    }
}

pub fn light(_cx: &mut Cx) -> bool {
    dorobot_studio_core::ui::frame::light_mode() > 0.5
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

fn paint_theme(cx: &mut Cx, root: &WidgetRef, current: bool) {
    let value = if current { 1.0 } else { 0.0 };
    let fields = FormSnapshot::capture(root);
    for mut widget in descendants(root) {
        if widget.borrow::<RoboticsPage>().is_some()
            || widget.borrow::<RoboticsFloatSurface>().is_some()
        {
            script_apply_eval!(cx, widget, {draw_bg +:{light:#(value)}});
        }
        if widget.borrow::<Button>().is_some() {
            script_apply_eval!(cx, widget, {draw_bg +:{light:#(value)} draw_text +:{light:#(value)}});
        }
        if widget.borrow::<Label>().is_some() {
            script_apply_eval!(cx, widget, {draw_text +:{light:#(value)}});
        }
        let input = widget.borrow::<TextInput>().is_some();
        let picker = widget.borrow::<DropDown>().is_some();
        if !(input || picker) {
            continue;
        }
        // The host's mobile stylesheet can reapply a 44px walk after startup.
        // Restore desktop density without collapsing explicitly multiline fields.
        if picker {
            script_apply_eval!(cx,widget,{height:30 min_height:30 padding:mod.turtle.Inset{left:8 right:24 top:0 bottom:0}});
        } else if widget
            .borrow::<TextInput>()
            .is_some_and(|input| !input.is_multiline())
        {
            script_apply_eval!(cx,widget,{height:30 min_height:30 padding:mod.turtle.Inset{left:8 right:8 top:6 bottom:6}});
        }
        if current {
            script_apply_eval!(cx,widget,{
                draw_bg +:{color:#xE6E8EB color_hover:#xCDD7E5 color_focus:#xE6E8EB color_down:#xBECBDD color_disabled:#xD4D7DB border_color:#x7B8491 border_color_hover:#x697482 border_color_focus:#xA6531C border_color_down:#xA6531C}
                draw_text +:{color:#x20242A color_hover:#x20242A color_focus:#x20242A color_down:#x20242A color_disabled:#x667180}
            });
        } else {
            script_apply_eval!(cx,widget,{
                draw_bg +:{color:#x3B414B color_hover:#x4B5665 color_focus:#x3B414B color_down:#x252B34 color_disabled:#x2C3037 border_color:#x8390A0 border_color_hover:#xABB3BF border_color_focus:#xF29D52 border_color_down:#xF29D52}
                draw_text +:{color:#xECEFF4 color_hover:#xECEFF4 color_focus:#xECEFF4 color_down:#xECEFF4 color_disabled:#x8993A1}
            });
        }
        if input {
            if current {
                script_apply_eval!(cx,widget,{draw_bg +:{color_empty:#xE6E8EB border_color_empty:#x7B8491} draw_text +:{color_empty:#x555E69 color_empty_hover:#x555E69 color_empty_focus:#x20242A} draw_cursor +:{color:#x20242A}});
            } else {
                script_apply_eval!(cx,widget,{draw_bg +:{color_empty:#x3B414B border_color_empty:#x8390A0} draw_text +:{color_empty:#xABB3BF color_empty_hover:#xECEFF4 color_empty_focus:#xECEFF4} draw_cursor +:{color:#xECEFF4}});
            }
        }
        if picker {
            if current {
                script_apply_eval!(cx,widget,{popup_menu +:{draw_bg +:{color:#xF0F1F3} menu_item +:{draw_text +:{color:#x20242A color_hover:#xFFFFFF color_active:#xFFFFFF} draw_bg +:{color:#xF0F1F3 color_hover:#x315F98 color_active:#x315F98}}}});
            } else {
                script_apply_eval!(cx,widget,{popup_menu +:{draw_bg +:{color:#x2B2F36} menu_item +:{draw_text +:{color:#xECEFF4 color_hover:#xFFFFFF color_active:#xFFFFFF} draw_bg +:{color:#x2B2F36 color_hover:#x315F98 color_active:#x315F98}}}});
            }
        }
    }
    let mut content = root.widget(cx, ids!(robotics_confirm.content));
    let mut menu = root.widget(cx, ids!(robotics_actions_menu));
    if current {
        if !content.is_empty() { script_apply_eval!(cx,content,{draw_bg+:{color:#xF0F1F3 border_color:#xAAB0B8}}); }
        if !menu.is_empty() { script_apply_eval!(cx,menu,{draw_bg+:{color:#xF0F1F3 border_color:#x7B8491} draw_row+:{color_hover:#xCDD7E5 color_down:#xBECBDD color_mark:#x20242A color_arrow:#x555E69} draw_label+:{color:#x20242A} draw_section+:{color:#x555E69} draw_shortcut+:{color:#x555E69} draw_sep+:{color:#xAAB0B8} color_danger:#x9D1C13 color_disabled:#x667180}); }
    } else {
        if !content.is_empty() { script_apply_eval!(cx,content,{draw_bg+:{color:#x2B2F36 border_color:#x454C56}}); }
        if !menu.is_empty() { script_apply_eval!(cx,menu,{draw_bg+:{color:#x2B2F36 border_color:#x8390A0} draw_row+:{color_hover:#x4B5665 color_down:#x252B34 color_mark:#xECEFF4 color_arrow:#xABB3BF} draw_label+:{color:#xECEFF4} draw_section+:{color:#xABB3BF} draw_shortcut+:{color:#xABB3BF} draw_sep+:{color:#x454C56} color_danger:#xFFC3BF color_disabled:#x8993A1}); }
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
}
impl FormSnapshot {
    pub fn capture(root: &WidgetRef) -> Self {
        let mut snapshot = Self {
            inputs: Vec::new(),
            picks: Vec::new(),
            buttons: Vec::new(),
        };
        for node in descendants(root) {
            if node.borrow::<Button>().is_some() {snapshot.buttons.push((node.clone(),node.text()));}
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

pub const STATUS_LIGHT_BG: [u32; 4] = [0xE6E8EB, 0xE3F5EC, 0xFFF3D6, 0xFDE7EA];
pub const STATUS_LIGHT_FG: [u32; 4] = [0x20242A, 0x115230, 0x7A4B00, 0x8F1821];
pub const STATUS_DARK_BG: [u32; 4] = [0x323842, 0x183828, 0x3D2E14, 0x4A1D22];
pub const STATUS_DARK_FG: [u32; 4] = [0xECEFF4, 0x7FE0AA, 0xFFD080, 0xFFA3AB];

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
