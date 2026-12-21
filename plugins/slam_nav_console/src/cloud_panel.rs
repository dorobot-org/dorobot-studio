use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;

use crate::viewport::{CameraMode, CloudLayers, CloudScene, SlamCloudView};

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    mod.widgets.SlamCloudPanel = mod.widgets.ux.Card{
        width: Fill height: Fill flow: Down spacing: 8.0 padding: 10.0
        View{width: Fill height: Fit flow: Right spacing: 5.0 align: Align{y: 0.5}
            title := mod.widgets.DvizLabel{text: "3D point cloud"}
            View{width: Fill height: 1.0}
            camera_follow := mod.widgets.ux.SegmentButton{text: "Follow"}
            camera_orbit := mod.widgets.ux.SegmentButton{text: "Orbit"}
            camera_top := mod.widgets.ux.SegmentButton{text: "Top"}
            camera_fit := mod.widgets.ux.ToolButton{text: "Fit"}
        }
        cloud := mod.widgets.SlamCloudView{width: Fill height: Fill}
        View{width: Fill height: Fit flow: Right spacing: 7.0 align: Align{y: 0.5}
            show_map := mod.widgets.DvizCheckBox{text: "Map" active: true}
            show_scan := mod.widgets.DvizCheckBox{text: "Scan" active: true}
            show_path := mod.widgets.DvizCheckBox{text: "Path" active: true}
            show_grid := mod.widgets.DvizCheckBox{text: "Grid" active: true}
            View{width: Fill height: 1.0}
            point_size := Slider{width: 115.0 min: 1.0 max: 7.0 default: 2.5 step: 0.5 text: "Point size"}
        }
    }

    let TinyButton = mod.widgets.ux.ToolButton{height: 24.0 min_height: 24.0
        padding: Inset{left: 2.0 right: 2.0 top: 0.0 bottom: 0.0}
        draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{font_size: 9.0}}}
    let TinySegment = mod.widgets.ux.SegmentButton{height: 24.0 min_height: 24.0
        draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{font_size: 10.0}}}
    let TinyCheck = mod.widgets.DvizCheckBox{padding: 0.0 spacing: 3.0
        draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{font_size: 9.0}}}
    mod.widgets.SlamNavigationCloudPanel = mod.widgets.ux.Card{
        width: Fill height: Fill flow: Down spacing: 5.0 padding: 9.0
        draw_bg +: {border_radius: 13.0}
        view_tools := mod.widgets.ux.Card{width: Fill height: Fit flow: Flow.Right{wrap: true} spacing: 3.0 padding: 5.0 align: Align{y: 0.5}
            draw_bg +: {border_radius: 9.0}
            title := mod.widgets.DvizLabel{text: "3D point cloud model" padding: 0.0
                draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{font_size: 9.25}}}
            mod.widgets.SolidView{width: Fit height: Fit padding: Inset{left: 3.0 right: 3.0 top: 3.0 bottom: 3.0}
                draw_bg +: {color: #x0891AE}
                Label{text: "Point cloud" padding: 0.0
                    draw_text +: {get_color: fn() {return #xFFFFFF} text_style: mod.widgets.ux.TEXT_BODY{font_size: 9.0}}}
            }
            solid_model := TinyButton{text: "Solid model" enabled: false
                draw_text +: {get_color: fn() {return mix(#x98A5B7, #x738094, self.light)}}}
            show_map := TinyCheck{text: "Cloud" active: true}
            show_grid := TinyCheck{text: "Grid floor" active: true}
            camera_fit := TinyButton{text: "Fit"}
        }
        cloud := mod.widgets.SlamCloudView{width: Fill height: Fill reference_style: true}
        View{width: Fill height: Fit flow: Flow.Right{wrap: true} spacing: 5.0 align: Align{y: 0.5}
            camera_follow := TinySegment{text: "Follow"}
            camera_orbit := TinySegment{text: "Orbit"}
            camera_top := TinySegment{text: "Top"}
            show_scan := TinyCheck{text: "Scan" active: true}
            show_path := TinyCheck{text: "Path" active: true}
            point_size := Slider{width: 92.0 min: 1.0 max: 7.0 default: 2.5 step: 0.5 text: "Size"}
        }
    }
}

const CAMERAS: [(&[LiveId], CameraMode); 3] = [
    (ids!(camera_follow), CameraMode::Follow),
    (ids!(camera_orbit), CameraMode::Orbit),
    (ids!(camera_top), CameraMode::Top),
];

struct LayerControl {
    path: &'static [LiveId],
    apply: fn(&mut CloudLayers, bool),
}

const LAYERS: [LayerControl; 4] = [
    LayerControl {
        path: ids!(show_map),
        apply: |layers, on| layers.map = on,
    },
    LayerControl {
        path: ids!(show_scan),
        apply: |layers, on| layers.scan = on,
    },
    LayerControl {
        path: ids!(show_path),
        apply: |layers, on| {
            layers.trajectory = on;
            layers.plan = on;
        },
    },
    LayerControl {
        path: ids!(show_grid),
        apply: |layers, on| layers.grid = on,
    },
];

pub(crate) struct CloudPanel {
    root: WidgetRef,
    layers: CloudLayers,
    camera: CameraMode,
    themed: Option<(f64, u64)>,
}

impl CloudPanel {
    pub(crate) fn new(root: WidgetRef) -> Self {
        Self {
            root,
            layers: CloudLayers::default(),
            camera: CameraMode::Orbit,
            themed: None,
        }
    }

    pub(crate) fn reapply(&self, vm: &mut ScriptVm, source: ScriptValue) {
        let mut root = self.root.clone();
        root.script_apply(vm, &Apply::ScriptReapply, &mut Scope::empty(), source);
    }

    pub(crate) fn theme(&mut self, cx: &mut Cx, light: f64) {
        let style = (light, cx.reload_generation);
        if self.themed == Some(style) {
            return;
        }
        self.themed = Some(style);
        let mut card = self.root.clone();
        script_apply_eval!(cx, card, {draw_bg +: {light: #(light)}});
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(title), Themed::Text),
                (ids!(view_tools), Themed::Bg),
                (ids!(solid_model), Themed::Both),
                (ids!(camera_fit), Themed::Both),
                (ids!(show_map), Themed::Both),
                (ids!(show_scan), Themed::Both),
                (ids!(show_path), Themed::Both),
                (ids!(show_grid), Themed::Both),
            ],
            light,
        );
        self.style_camera(cx, light);
    }

    pub(crate) fn show(&self, cx: &mut Cx, scene: CloudScene) {
        if let Some(mut view) = self
            .root
            .widget(cx, ids!(cloud))
            .borrow_mut::<SlamCloudView>()
        {
            view.set_scene(cx, scene);
        }
    }

    pub(crate) fn suspend(&self, cx: &mut Cx) {
        if let Some(mut view) = self
            .root
            .widget(cx, ids!(cloud))
            .borrow_mut::<SlamCloudView>()
        {
            view.suspend(cx);
        }
    }

    pub(crate) fn set_camera_mode(&mut self, cx: &mut Cx, mode: CameraMode) {
        self.camera = mode;
        self.style_camera(cx, frame::light_mode());
        if let Some(mut view) = self
            .root
            .widget(cx, ids!(cloud))
            .borrow_mut::<SlamCloudView>()
        {
            view.set_camera_mode(cx, mode);
        }
    }

    fn style_camera(&self, cx: &mut Cx, light: f64) {
        for (path, camera) in CAMERAS {
            let button = self.root.widget(cx, path);
            frame::sync_nav_button(cx, &button, self.camera == camera, light);
        }
    }

    pub(crate) fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        let camera = CAMERAS.iter().find_map(|(path, camera)| {
            self.root
                .button(cx, path)
                .clicked(actions)
                .then_some(*camera)
        });
        let fit = self.root.button(cx, ids!(camera_fit)).clicked(actions);
        let point_size = self.root.slider(cx, ids!(point_size)).slided(actions);
        let mut layer_changed = false;
        for control in &LAYERS {
            if let Some(on) = self.root.check_box(cx, control.path).changed(actions) {
                (control.apply)(&mut self.layers, on);
                layer_changed = true;
            }
        }
        if let Some(mode) = camera {
            self.set_camera_mode(cx, mode);
        }
        if let Some(mut view) = self
            .root
            .widget(cx, ids!(cloud))
            .borrow_mut::<SlamCloudView>()
        {
            if let Some(size) = point_size {
                view.set_point_size(cx, size as f32);
            }
            if layer_changed {
                view.set_layers(cx, self.layers);
            }
            if fit {
                view.fit(cx);
            }
        }
        camera.is_some() || fit || point_size.is_some() || layer_changed
    }
}
