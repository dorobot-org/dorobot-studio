mod editor;
mod live;
mod service;

use std::sync::Arc;

use dorobot_plugin_dviz::{DvizMap2DWidgetRefExt, GridLayer, NavScene, SessionSnapshot};
use dorobot_studio_core::i18n::Language;
use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;

use crate::{
    nav_service::Api, cloud_panel::CloudPanel, mapping_panel::update_label, viewport::CloudScene,
};
use editor::GridBrushSurface;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Heading = mod.widgets.DvizLabel{
        draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}
    }
    let Meta = mod.widgets.DvizLabel{
        draw_text +: {text_style: mod.widgets.ux.TEXT_META{}
            get_color: fn() {return mix(#xAEAEB2, #x636366, self.light)}}
    }
    let Tool = mod.widgets.ux.ToolButton{height: 27.0 min_height: 27.0
        padding: Inset{left: 7.0 right: 7.0 top: 0.0 bottom: 0.0}}
    let Segment = mod.widgets.ux.SegmentButton{height: 27.0 min_height: 27.0
        padding: Inset{left: 7.0 right: 7.0 top: 0.0 bottom: 0.0}}
    let Placeholder = View{width: Fill height: Fill align: Align{x: 0.5 y: 0.5}}

    mod.widgets.SlamGridBrushSurface = #(GridBrushSurface::register_widget(vm))

    mod.widgets.SlamMapsPage = View{width: Fill height: Fill flow: Down spacing: 8.0
        map_catalog := mod.widgets.ux.Card{width: Fill height: Fit flow: Down spacing: 7.0 padding: 10.0
            View{width: Fill height: Fit flow: Right spacing: 6.0 align: Align{y: 0.5}
                saved_maps_title := Heading{text: "Saved maps"}
                View{width: Fill height: 1.0}
                refresh_maps := Tool{text: "Refresh" visible: false}
                import_map := Tool{text: "Import map" enabled: false}
                map_trash := Tool{text: "Recycle bin" enabled: false}
            }
            catalog_status := Meta{width: Fill text: "Saved-map catalogue and editing are unavailable in Studio."}
            catalog_picker := DropDown{width: Fill height: 30.0 visible: false}
            import_map_form := View{width: Fill height: Fit flow: Down spacing: 5.0 visible: false
                import_assets_note := Meta{width: Fill text: "Enter local file paths for a YAML and image pair or a PCD point cloud."}
                View{width: Fill height: Fit flow: Right spacing: 6.0
                    import_name := TextInput{width: Fill height: 29.0 empty_text: "Map name"}
                    import_cloud := TextInput{width: Fill height: 29.0 empty_text: "PCD point cloud path"}
                }
                View{width: Fill height: Fit flow: Right spacing: 6.0
                    import_yaml := TextInput{width: Fill height: 29.0 empty_text: "Map YAML path"}
                    import_image := TextInput{width: Fill height: 29.0 empty_text: "PGM or PNG image path"}
                }
                View{width: Fill height: Fit flow: Right spacing: 5.0 align: Align{y: 0.5}
                    import_auto_grid := mod.widgets.DvizCheckBox{text: "Generate 2D grid for cloud-only import" active: true}
                    Filler{}
                    cancel_import_map := Tool{text: "Cancel"}
                    submit_import_map := mod.widgets.ux.PrimaryButton{
                        height: 27.0 min_height: 27.0 text: "Upload and import"}
                }
            }
            recycle_panel := View{width: Fill height: Fit flow: Right spacing: 7.0 visible: false
                trash_picker := DropDown{width: Fill height: 30.0}
                restore_map := Tool{text: "Restore map" enabled: false}
            }
            current_map := mod.widgets.ux.Card{width: Fill height: Fit flow: Right spacing: 6.0 padding: 7.0 align: Align{y: 0.5}
                View{width: Fill height: Fit flow: Down spacing: 2.0
                    current_map_title := Heading{text: "Current navigation map"}
                    map_source := Meta{width: Fill text: "Waiting for navigation connection"}
                }
                open_navigation := mod.widgets.ux.PrimaryButton{height: 27.0 min_height: 27.0 text: "Open Navigation" enabled: false}
            }
        }
        View{width: Fill height: Fit flow: Right spacing: 5.0 align: Align{y: 0.5}
            preview_both := Segment{text: "2D + 3D"}
            preview_2d := Segment{text: "2D"}
            preview_3d := Segment{text: "3D"}
            View{width: Fill height: 1.0}
            regenerate_grid := Tool{text: "Regenerate 2D" enabled: false}
            edit_grid := Tool{text: "Edit 2D map" enabled: false}
            delete_map := Tool{text: "Delete map" enabled: false}
        }
        projection_controls := View{width: Fill height: Fit flow: Right spacing: 5.0 visible: false
            projection_name := TextInput{width: Fill height: 29.0 empty_text: "New map name"}
            save_projection := Tool{text: "Save as new map"}
            discard_projection := Tool{text: "Discard preview"}
        }
        edit_controls := View{width: Fill height: Fit flow: Down spacing: 5.0 visible: false
            View{width: Fill height: Fit flow: Right spacing: 5.0 align: Align{y: 0.5}
                edit_pan := Segment{text: "Pan"}
                paint_occupied := Segment{text: "Occupied"}
                paint_free := Segment{text: "Free"}
                paint_unknown := Segment{text: "Unknown"}
                edit_brush_size := DropDown{width: 105.0 height: 27.0 labels: ["1 cell", "3 cells", "5 cells", "9 cells"]}
                edit_cell_count := Meta{width: Fill}
            }
            View{width: Fill height: Fit flow: Right spacing: 5.0
                edited_map_name := TextInput{width: Fill height: 29.0 empty_text: "New map name"}
                save_grid_edit := mod.widgets.ux.PrimaryButton{
                    height: 27.0 min_height: 27.0 text: "Save as new map" enabled: false}
                discard_grid_edit := Tool{text: "Discard edits"}
            }
        }
        View{width: Fill height: Fill flow: Right spacing: 8.0
            grid_preview := mod.widgets.ux.Card{width: Fill height: Fill flow: Down spacing: 6.0 padding: 8.0
                View{width: Fill height: Fit flow: Right spacing: 5.0 align: Align{y: 0.5}
                    grid_title := Heading{text: "2D occupancy grid"}
                    View{width: Fill height: 1.0}
                    grid_fit := Tool{text: "Fit" enabled: false}
                }
                View{width: Fill height: Fill flow: Overlay
                    map_preview := mod.widgets.DvizMap2D{width: Fill height: Fill reference_style: true visible: false}
                    grid_empty := Placeholder{
                        grid_empty_text := Meta{text: "No occupancy grid received"}
                    }
                    grid_brush_surface := mod.widgets.SlamGridBrushSurface{width: Fill height: Fill visible: false}
                }
            }
            cloud_preview := mod.widgets.ux.Card{width: Fill height: Fill flow: Down spacing: 6.0 padding: 8.0
                View{width: Fill height: Fit flow: Right spacing: 4.0 align: Align{y: 0.5}
                    title := Heading{text: "3D point cloud"}
                    View{width: Fill height: 1.0}
                    camera_orbit := Segment{text: "Orbit"}
                    camera_top := Segment{text: "Top"}
                    camera_fit := Tool{text: "Fit" enabled: false}
                }
                View{width: Fill height: Fill flow: Overlay
                    cloud := mod.widgets.SlamCloudView{reference_style: true visible: false}
                    cloud_empty := Placeholder{
                        cloud_empty_text := Meta{text: "No map point cloud received"}
                    }
                }
                View{width: Fill height: Fit flow: Right spacing: 5.0 align: Align{y: 0.5}
                    show_map := mod.widgets.DvizCheckBox{text: "Cloud" active: true}
                    show_grid := mod.widgets.DvizCheckBox{text: "Grid floor" active: true}
                    View{width: Fill height: 1.0}
                    point_size := Slider{width: 92.0 min: 1.0 max: 7.0 default: 2.5 step: 0.5 text: "Size"}
                }
            }
        }
        map_details := mod.widgets.ux.Card{width: Fill height: Fit flow: Down spacing: 4.0 padding: 10.0
            details_title := Heading{text: "Map details"}
            View{width: Fill height: Fit flow: Right spacing: 8.0
                map_grid_dimensions := Meta{width: Fill text: "Grid unavailable"}
                map_cloud_points := Meta{width: Fill text: "Cloud unavailable"}
            }
            map_grid_origin := Meta{width: Fill visible: false}
            saved_map_metadata := Meta{width: Fill max_lines: 2 visible: false draw_text +: {wrap: Words}}
            saved_map_issues := Meta{width: Fill max_lines: 2 visible: false draw_text +: {wrap: Words}}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewMode {
    Both,
    Grid,
    Cloud,
}

const PREVIEW_MODES: [(&[LiveId], PreviewMode); 3] = [
    (ids!(preview_both), PreviewMode::Both),
    (ids!(preview_2d), PreviewMode::Grid),
    (ids!(preview_3d), PreviewMode::Cloud),
];

struct MapPreview {
    generation: u64,
    robot: Option<String>,
    grid: Option<GridLayer>,
    points: Arc<[[f32; 3]]>,
}

pub(crate) struct MapsPage {
    pub(crate) read_only: bool,
    local_language: Option<Language>,
    root: WidgetRef,
    cloud: CloudPanel,
    preview: Option<MapPreview>,
    mode: PreviewMode,
    themed: Option<(f64, u64)>,
    service: service::Service,
}

impl MapsPage {
    pub(crate) fn new(cx: &Cx, root: WidgetRef) -> Self {
        let cloud = CloudPanel::new(root.widget(cx, ids!(cloud_preview)));
        Self {
            read_only: false,
            local_language: None,
            root,
            cloud,
            preview: None,
            mode: PreviewMode::Both,
            themed: None,
            service: service::Service::default(),
        }
    }

    pub(crate) fn sync(&mut self, cx: &mut Cx, snapshot: &SessionSnapshot) {
        self.theme(cx);
        let selection = snapshot.navigation_source();
        let source_status = match selection {
            Some((Some(robot), _)) => format!("Robot {robot}"),
            Some((None, _)) => "Unscoped navigation source".to_owned(),
            None if !snapshot.connected => "Waiting for navigation connection".to_owned(),
            None if snapshot.robot_nav.len() + usize::from(snapshot.unscoped_nav.is_some()) > 1 => {
                "Multiple navigation sources".to_owned()
            }
            None => "Waiting for navigation map data".to_owned(),
        };
        update_label(cx, &self.root, ids!(map_source), &source_status);

        let selection =
            selection.filter(|(_, nav)| nav.grid.is_some() || !nav.map_cloud.is_empty());
        let source_changed = match (&self.preview, selection) {
            (None, None) => false,
            (Some(previous), Some((robot, _))) => {
                snapshot.generation != previous.generation || robot != previous.robot.as_deref()
            }
            _ => true,
        };
        let grid = selection.and_then(|(_, nav)| nav.grid.as_ref());
        let points = selection.map(|(_, nav)| &nav.map_cloud);
        let previous_grid = self
            .preview
            .as_ref()
            .and_then(|preview| preview.grid.as_ref());
        let grid_changed = match (previous_grid, grid) {
            (Some(a), Some(b)) => a.generation != b.generation || !Arc::ptr_eq(&a.cells, &b.cells),
            (None, None) => false,
            _ => true,
        };
        let cloud_changed = match (&self.preview, points) {
            (Some(preview), Some(points)) => !Arc::ptr_eq(&preview.points, points),
            (None, None) => false,
            _ => true,
        };
        if !source_changed && !grid_changed && !cloud_changed {
            return;
        }

        let map = self.root.dviz_map2_d(cx, ids!(map_preview));
        if grid_changed || source_changed {
            let bounds_changed =
                previous_grid.map(|grid| &grid.header) != grid.map(|grid| &grid.header);
            map.set_scene(
                cx,
                &NavScene {
                    grid: grid.cloned(),
                    ..NavScene::default()
                },
            );
            if source_changed || bounds_changed {
                map.fit(cx);
            }
        }
        if source_changed {
            self.cloud.show(cx, CloudScene::default());
        }
        self.cloud.show(
            cx,
            CloudScene {
                floor: grid.cloned(),
                map: points.cloned().unwrap_or_default(),
                ..CloudScene::default()
            },
        );
        self.preview = selection.map(|(robot, nav)| MapPreview {
            generation: snapshot.generation,
            robot: robot.map(str::to_owned),
            grid: nav.grid.clone(),
            points: nav.map_cloud.clone(),
        });
        self.refresh_details(cx);
    }

    fn refresh_details(&self, cx: &mut Cx) {
        let grid = self
            .preview
            .as_ref()
            .and_then(|preview| preview.grid.as_ref());
        let point_count = self
            .preview
            .as_ref()
            .map_or(0, |preview| preview.points.len());
        let has_grid = grid.is_some();
        let has_cloud = point_count > 0;
        for (path, visible) in [
            (ids!(map_preview), has_grid),
            (ids!(grid_empty), !has_grid),
            (ids!(cloud), has_cloud),
            (ids!(cloud_empty), !has_cloud),
            (ids!(map_grid_origin), has_grid),
        ] {
            self.root.widget(cx, path).set_visible(cx, visible);
        }
        for (path, enabled) in [
            (ids!(grid_fit), has_grid),
            (ids!(camera_fit), has_cloud),
            (ids!(open_navigation), has_grid || has_cloud),
        ] {
            self.root.button(cx, path).set_enabled(cx, enabled);
            self.root.widget(cx, path).set_disabled(cx, !enabled);
        }

        let (dimensions, origin) = if let Some(grid) = grid {
            let header = &grid.header;
            let [x, y, yaw] = header.origin;
            let resolution = f64::from(header.resolution);
            let (width, height) = (header.width, header.height);
            let width_m = f64::from(width) * resolution;
            let height_m = f64::from(height) * resolution;
            (
                format!("{width} × {height} cells · {resolution:.3} m/cell · {width_m:.2} × {height_m:.2} m"),
                format!("Grid origin ({x:.2}, {y:.2}) m · yaw {yaw:.2} rad"),
            )
        } else {
            ("Grid unavailable".to_owned(), String::new())
        };
        let points = if has_cloud {
            format!("{point_count} cloud points")
        } else {
            "Cloud unavailable".to_owned()
        };
        update_label(cx, &self.root, ids!(map_grid_dimensions), &dimensions);
        update_label(cx, &self.root, ids!(map_grid_origin), &origin);
        update_label(cx, &self.root, ids!(map_cloud_points), &points);
        self.root.redraw(cx);
    }

    fn theme(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        let style = (light, cx.reload_generation);
        if self.themed == Some(style) {
            return;
        }
        if self.themed.is_none() {
            self.refresh_details(cx);
        }
        self.themed = Some(style);
        self.cloud.theme(cx, light);
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(map_catalog), Themed::Bg),
                (ids!(current_map), Themed::Bg),
                (ids!(saved_maps_title), Themed::Text),
                (ids!(catalog_status), Themed::Text),
                (ids!(current_map_title), Themed::Text),
                (ids!(map_source), Themed::Text),
                (ids!(import_map), Themed::Both),
                (ids!(import_assets_note), Themed::Text),
                (ids!(import_auto_grid), Themed::Both),
                (ids!(cancel_import_map), Themed::Both),
                (ids!(submit_import_map), Themed::Both),
                (ids!(refresh_maps), Themed::Both),
                (ids!(map_trash), Themed::Both),
                (ids!(restore_map), Themed::Both),
                (ids!(save_projection), Themed::Both),
                (ids!(discard_projection), Themed::Both),
                (ids!(edit_cell_count), Themed::Text),
                (ids!(save_grid_edit), Themed::Both),
                (ids!(discard_grid_edit), Themed::Both),
                (ids!(open_navigation), Themed::Both),
                (ids!(regenerate_grid), Themed::Both),
                (ids!(edit_grid), Themed::Both),
                (ids!(delete_map), Themed::Both),
                (ids!(grid_preview), Themed::Bg),
                (ids!(grid_title), Themed::Text),
                (ids!(grid_fit), Themed::Both),
                (ids!(grid_empty_text), Themed::Text),
                (ids!(cloud_empty_text), Themed::Text),
                (ids!(map_details), Themed::Bg),
                (ids!(details_title), Themed::Text),
                (ids!(map_grid_dimensions), Themed::Text),
                (ids!(map_grid_origin), Themed::Text),
                (ids!(map_cloud_points), Themed::Text),
                (ids!(saved_map_metadata), Themed::Text),
                (ids!(saved_map_issues), Themed::Text),
            ],
            light,
        );
        self.style_preview_modes(cx, light);
        self.style_edit_brush(cx, light);
    }

    fn style_preview_modes(&self, cx: &mut Cx, light: f64) {
        for (path, mode) in PREVIEW_MODES {
            frame::sync_nav_button(cx, &self.root.widget(cx, path), self.mode == mode, light);
        }
    }

    pub(crate) fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if let Some((_, mode)) = PREVIEW_MODES
            .iter()
            .find(|(path, _)| self.root.button(cx, path).clicked(actions))
        {
            self.mode = *mode;
            if self.mode == PreviewMode::Grid {
                self.cloud.suspend(cx);
            }
            self.root
                .widget(cx, ids!(grid_preview))
                .set_visible(cx, self.mode != PreviewMode::Cloud);
            self.root
                .widget(cx, ids!(cloud_preview))
                .set_visible(cx, self.mode != PreviewMode::Grid);
            self.style_preview_modes(cx, frame::light_mode());
            self.root.redraw(cx);
            return true;
        }
        if self.root.button(cx, ids!(grid_fit)).clicked(actions) {
            self.root.dviz_map2_d(cx, ids!(map_preview)).fit(cx);
            return true;
        }
        self.cloud.handle_actions(cx, actions)
    }

    pub(crate) fn open_navigation(&self, cx: &Cx, actions: &Actions, api: Option<&Api>) -> bool {
        let available = match api {
            Some(api) => self.selected_saved_map(api).is_some(),
            None => self.service.attachment_id.is_none() && self.preview.is_some(),
        };
        available && self.root.button(cx, ids!(open_navigation)).clicked(actions)
    }

    pub(crate) fn suspend(&mut self, cx: &mut Cx) {
        self.service.refresh_on_resume = self.service.attachment_id.is_some();
        self.clear_edit_stroke(cx);
        self.cloud.suspend(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_plugin_dviz::DvizPlugin;
    use dviz_protocol::{Grid2DHeader, GridKind};

    #[test]
    fn previews_follow_the_current_source_without_leaking_navigation_layers() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let root = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            DvizPlugin.register(vm);
            crate::viewport::script_mod(vm);
            script_mod(vm);
            let value = script_eval!(vm, {mod.widgets.SlamMapsPage{}});
            WidgetRef::script_from_value(vm, value)
        });
        let mut page = MapsPage::new(&cx, root.clone());
        let mut snapshot = SessionSnapshot::default();
        page.sync(&mut cx, &snapshot);
        let navigation = root.button(&cx, ids!(open_navigation));
        assert!(!navigation.borrow().unwrap().enabled());

        let grid = GridLayer {
            header: Grid2DHeader {
                width: 3,
                height: 2,
                resolution: 0.5,
                origin: [4.0, 2.0, 0.0],
                kind: GridKind::Occupancy,
            },
            cells: Arc::new(vec![0; 6]),
            generation: 1,
        };
        let grid_scene = NavScene {
            grid: Some(grid.clone()),
            costmap: Some(grid),
            map_cloud: Arc::from([[0.0, 1.0, 2.0]]),
            ..NavScene::default()
        };
        snapshot.connected = true;
        snapshot
            .robot_nav
            .insert("robot-a".into(), Arc::new(grid_scene));
        page.sync(&mut cx, &snapshot);
        let map = root.dviz_map2_d(&cx, ids!(map_preview));
        assert!(map.has_texture());
        assert!(!map.has_costmap_texture());
        assert!(navigation.borrow().unwrap().enabled());
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                navigation.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(page.open_navigation(&cx, &actions, None));

        let cloud_only = root.button(&cx, ids!(preview_3d));
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                cloud_only.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(page.handle_actions(&mut cx, &actions));
        assert!(!root.widget(&cx, ids!(grid_preview)).visible());
        assert!(root.widget(&cx, ids!(cloud_preview)).visible());

        snapshot.robot_nav.clear();
        snapshot.robot_nav.insert(
            "robot-b".into(),
            Arc::new(NavScene {
                map_cloud: Arc::from([[3.0, 4.0, 5.0]]),
                ..NavScene::default()
            }),
        );
        page.sync(&mut cx, &snapshot);
        assert!(!map.has_texture());
        assert_eq!(root.label(&cx, ids!(map_source)).text(), "Robot robot-b");
        assert!(root.widget(&cx, ids!(grid_empty)).visible());
        assert!(!root.widget(&cx, ids!(cloud_empty)).visible());

        snapshot.connected = false;
        page.sync(&mut cx, &snapshot);
        assert!(root.widget(&cx, ids!(cloud_empty)).visible());
        assert!(!navigation.borrow().unwrap().enabled());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }
}
