use dorobot_studio_plugin::*;

#[derive(Script, Widget)]
pub struct RobotManagerPage {
    #[deref]
    view: View,
    #[rust]
    generation: u64,
}
impl ScriptHook for RobotManagerPage {
    fn on_after_apply(&mut self, _: &mut ScriptVm, _: &Apply, _: &mut Scope, _: ScriptValue) {
        self.generation = self.generation.wrapping_add(1);
    }
}
impl Widget for RobotManagerPage {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let modal = self.view.widget(cx, ids!(rm_confirm));
        if modal.as_modal().is_open() {
            modal.handle_event(cx, event, scope);
        } else {
            self.view.handle_event(cx, event, scope);
        }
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
        mod.widgets.robotmanager.Page=#(RobotManagerPage::register_widget(vm)) {width:Fill height:Fill flow:Down show_bg:true draw_bg+:{light:instance(1.) pixel:fn(){return mix(#x1D2026,#xE1E3E6,self.light)}}}
        mod.widgets.robotmanager.Text=mod.widgets.robotics.Text
        mod.widgets.robotmanager.Body=mod.widgets.robotics.Body{text:"" max_lines:8}
        mod.widgets.robotmanager.Title=mod.widgets.robotics.Title{text:""}
        mod.widgets.robotmanager.Caption=mod.widgets.robotics.Caption{text:""}
        mod.widgets.robotmanager.Action=mod.widgets.robotics.Action{text:""}
        mod.widgets.robotmanager.Primary=mod.widgets.robotics.Primary{text:""}
        mod.widgets.robotmanager.ResourceRow=mod.widgets.robotics.ResourceRow{text:""}
        mod.widgets.robotmanager.Input=mod.widgets.robotics.Input{text:"" empty_text:""}
        mod.widgets.robotmanager.Pick=mod.widgets.robotics.Pick{}
    }
}
/// Self-contained even when Training and Assembly plugins are disabled.
pub fn script_mod(vm: &mut ScriptVm) {
    dorobot_robotics_ui::register(vm);
    components::script_mod(vm);
}

pub fn theme(cx: &mut Cx, root: &WidgetRef, last: &mut Option<(bool, u64)>) {
    let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
    let generation = root
        .borrow::<RobotManagerPage>()
        .map(|v| v.generation)
        .unwrap_or(0);
    if *last == Some((light, generation)) {
        return;
    }
    dorobot_robotics_ui::apply_page_theme(cx, root, light);
    let value = if light { 1. } else { 0. };
    let mut page = root.clone();
    script_apply_eval!(cx,page,{draw_bg+:{light:#(value)}});
    let mut modal = root.widget(cx, ids!(rm_confirm.content));
    let mut toast = root.widget(cx, ids!(rm_toast.content));
    if light {
        script_apply_eval!(cx,modal,{draw_bg+:{color:#xE1E3E6}});
        script_apply_eval!(cx,toast,{draw_bg+:{color:#xF0F1F3} tooltip_label+:{draw_text+:{color:#x20242A}}});
    } else {
        script_apply_eval!(cx,modal,{draw_bg+:{color:#x2B2F36}});
        script_apply_eval!(cx,toast,{draw_bg+:{color:#x323740} tooltip_label+:{draw_text+:{color:#xECEFF4}}});
    }
    *last = Some((
        light,
        root.borrow::<RobotManagerPage>()
            .map(|v| v.generation)
            .unwrap_or(0),
    ));
}
