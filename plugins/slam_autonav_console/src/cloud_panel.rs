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
    themed: Option<f64>,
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

    pub(crate) fn theme(&mut self, cx: &mut Cx, light: f64) {
        if self.themed == Some(light) {
            return;
        }
        self.themed = Some(light);
        let mut card = self.root.clone();
        script_apply_eval!(cx, card, {draw_bg +: {light: #(light)}});
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(title), Themed::Text),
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
            self.camera = mode;
            self.style_camera(cx, frame::light_mode());
        }
        if let Some(mut view) = self
            .root
            .widget(cx, ids!(cloud))
            .borrow_mut::<SlamCloudView>()
        {
            if let Some(mode) = camera {
                view.set_camera_mode(cx, mode);
            }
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
