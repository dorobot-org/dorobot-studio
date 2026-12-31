use std::time::{Duration, Instant};

use super::*;
use editor::{Brush, BrushAction, EditDraft};
use service::{Reply, Service};

const POLL_INTERVAL: Duration = Duration::from_millis(600);
const OFFLINE_STATUS: &str = "Saved-map catalogue and editing are unavailable in Studio.";
const BRUSHES: [(&[LiveId], Option<Brush>); 4] = [
    (ids!(edit_pan), None),
    (ids!(paint_occupied), Some(Brush::Occupied)),
    (ids!(paint_free), Some(Brush::Free)),
    (ids!(paint_unknown), Some(Brush::Unknown)),
];

const WRITE_ACTIONS: &[&[LiveId]] = &[
    ids!(import_map),
    ids!(map_trash),
    ids!(delete_map),
    ids!(edit_grid),
    ids!(regenerate_grid),
];

impl MapsPage {
    pub(crate) fn set_local_language(&mut self, cx: &mut Cx, language: Language) {
        if self.local_language != Some(language) {
            self.local_language = Some(language);
            if !self.service.maps.is_empty() {
                let picker = self.root.drop_down(cx, ids!(catalog_picker));
                let index = picker.selected_item();
                picker.set_labels(cx, self.catalog_labels());
                picker.set_selected_item(cx, index);
            }
        }
    }

    fn catalog_labels(&self) -> Vec<String> {
        self.service
            .maps
            .iter()
            .map(|map| match self.local_language {
                Some(language) => crate::service_navigation::local_map_label(
                    &map.name,
                    map.source.as_deref(),
                    language == Language::Chinese,
                ),
                None => map.name.clone(),
            })
            .collect()
    }

    pub(crate) fn show_offline(&self, cx: &mut Cx, zh: bool) {
        for path in WRITE_ACTIONS {
            self.root.widget(cx, path).set_visible(cx, false);
        }
        update_label(
            cx,
            &self.root,
            ids!(saved_maps_title),
            match (self.local_language.is_some(), zh) {
                (true, true) => "本机地图 · 只读预览",
                (true, false) => "Local maps · read only",
                (false, true) => "离线地图 · 只读预览",
                (false, false) => "Offline maps · read only",
            },
        );
        for (id, en, cn) in [
            (
                ids!(grid_title) as &[LiveId],
                "2D occupancy grid",
                "二维占据栅格",
            ),
            (ids!(cloud_preview.title), "3D point cloud", "三维点云"),
            (ids!(current_map_title), "Selected map", "当前地图"),
            (ids!(details_title), "Map details", "地图详情"),
        ] {
            update_label(cx, &self.root, id, if zh { cn } else { en });
        }
        for (id, en, cn) in [
            (ids!(grid_fit), "Fit", "适应视图"),
            (ids!(camera_orbit), "Orbit", "环绕"),
            (ids!(camera_top), "Top", "俯视"),
            (ids!(camera_fit), "Fit", "适应视图"),
            (ids!(refresh_maps), "Refresh", "刷新"),
            if self.local_language.is_some() {
                (
                    ids!(open_navigation),
                    "Localization & sim",
                    "打开定位与仿真",
                )
            } else {
                (ids!(open_navigation), "Open simulation", "打开仿真导航")
            },
        ] {
            let button = self.root.button(cx, id);
            let text = if zh { cn } else { en };
            if button.text() != text {
                button.set_text(cx, text);
            }
        }
    }

    pub(crate) fn selected_saved_map(&self, api: &Api) -> Option<&str> {
        if self.service.attachment_id != Some(api.id()) {
            return None;
        }
        self.ready_saved_map()
    }

    fn ready_saved_map(&self) -> Option<&str> {
        let live = &self.service;
        live.preview.as_ref().and_then(|preview| {
            let entry = &preview.detail.entry;
            // A grid can be localizable without enough room for a sim start.
            let localizable = self.local_language.is_some()
                && crate::service_navigation::localizable(
                    entry.source.as_deref(),
                    entry.algorithm.as_deref(),
                );
            ((entry.navigable || localizable)
                && (!self.read_only || preview.grid.is_some())
                && !live.task.busy()
                && !live.show_import
                && !live.show_trash
                && live.projection_job.is_none()
                && live.editor.is_none()
                && live.projection.is_none())
            .then_some(entry.name.as_str())
        })
    }

    pub(crate) fn sync_nav(&mut self, cx: &mut Cx, api: Option<&Api>) {
        self.theme(cx);
        let attachment_id = api.map(Api::id);
        if self.service.attachment_id != attachment_id {
            self.clear_edit_stroke(cx);
            self.service = Service {
                attachment_id,
                ..Service::default()
            };
            self.clear_import_fields(cx);
            self.root
                .check_box(cx, ids!(import_auto_grid))
                .set_active(cx, true, Animate::No);
            self.replace_saved_preview(cx);
            for path in [ids!(refresh_maps), ids!(catalog_picker)] {
                self.root.widget(cx, path).set_visible(cx, api.is_some());
            }
            self.root
                .button(cx, ids!(open_navigation))
                .set_text(cx, "Open Navigation");
            self.root.button(cx, ids!(delete_map)).set_text(
                cx,
                if api.is_some() {
                    "Move to recycle bin"
                } else {
                    "Delete map"
                },
            );
            self.root
                .button(cx, ids!(map_trash))
                .set_text(cx, "Recycle bin");
            if let Some(api) = api {
                self.load_catalogue(api);
            }
            self.render_saved_catalogue(cx);
        }
        let Some(api) = api else {
            return;
        };

        if let Some(result) = self.service.task.poll() {
            self.receive_saved_reply(cx, api, result);
            self.render_saved_catalogue(cx);
        }
        if self
            .service
            .next_poll
            .is_some_and(|next| Instant::now() >= next)
            && !self.service.task.busy()
        {
            self.poll_projection(api);
        }
        if self.service.refresh_on_resume
            && !self.service.task.busy()
            && !self.service.show_import
            && self.service.projection_job.is_none()
            && self.service.editor.is_none()
            && self.service.projection.is_none()
        {
            self.service.refresh_on_resume = false;
            if self.service.show_trash {
                self.load_trash(api);
            } else {
                self.load_catalogue(api);
            }
            self.render_saved_catalogue(cx);
        }
        self.update_edit_preview(cx, false);
    }

    pub(crate) fn nav_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        api: Option<&Api>,
    ) -> bool {
        let Some(api) = api else {
            return false;
        };
        if self.service.attachment_id != Some(api.id()) {
            return false;
        }
        if self.read_only
            && WRITE_ACTIONS
                .iter()
                .any(|path| self.root.button(cx, path).clicked(actions))
        {
            return false;
        }
        if self.service.editor.is_some() {
            return self.edit_actions(cx, actions, api);
        }
        let clicked = |path| self.root.button(cx, path).clicked(actions);
        if self.service.task.busy() {
            return self.handle_actions(cx, actions);
        }
        if self.service.show_import {
            if clicked(ids!(cancel_import_map)) {
                self.service.show_import = false;
                self.service.message.clear();
            } else if clicked(ids!(submit_import_map)) {
                let text = |path| self.root.text_input(cx, path).text();
                match service::ImportMap::new(
                    &text(ids!(import_name)),
                    &text(ids!(import_yaml)),
                    &text(ids!(import_image)),
                    &text(ids!(import_cloud)),
                    self.root.check_box(cx, ids!(import_auto_grid)).active(cx),
                ) {
                    Ok(import) => self.start_saved_action(api, "Importing map…", move |api| {
                        import.publish(api)
                    }),
                    Err(error) => self.service.message = error,
                }
            } else {
                return self.handle_actions(cx, actions);
            }
        } else if clicked(ids!(import_map))
            && !self.service.show_trash
            && self.service.projection.is_none()
            && self.service.projection_job.is_none()
        {
            self.service.show_import = true;
            self.service.message.clear();
        } else if clicked(ids!(refresh_maps)) {
            if self.service.projection_job.is_some() {
                self.poll_projection(api);
            } else if self.service.show_trash {
                self.load_trash(api);
            } else {
                self.load_catalogue(api);
            }
        } else if clicked(ids!(map_trash))
            && self.service.projection.is_none()
            && self.service.projection_job.is_none()
        {
            self.service.show_trash = !self.service.show_trash;
            if self.service.show_trash {
                self.load_trash(api);
            } else {
                self.load_catalogue(api);
            }
        } else if clicked(ids!(restore_map)) && self.service.show_trash {
            let index = self.root.drop_down(cx, ids!(trash_picker)).selected_item();
            let Some(row) = self.service.trash.get(index) else {
                return false;
            };
            let (id, name) = (row.id.clone(), row.name.clone());
            self.start_saved_action(api, "Restoring map…", move |api| {
                service::restore(api, &id, name)
            });
        } else if let Some(projection) = self.service.projection.as_ref() {
            let token = projection.info.token.clone();
            if clicked(ids!(discard_projection)) {
                self.start_saved_action(api, "Discarding preview…", move |api| {
                    service::finish_projection(api, &token, None)
                });
            } else if clicked(ids!(save_projection)) && projection.grid.is_ok() {
                let name = self
                    .root
                    .text_input(cx, ids!(projection_name))
                    .text()
                    .trim()
                    .to_owned();
                if !service::valid_name(&name, 64) {
                    self.service.message =
                        "Enter 1–64 letters, digits, underscores or hyphens for the new map."
                            .into();
                } else {
                    self.start_saved_action(api, "Saving map…", move |api| {
                        service::finish_projection(api, &token, Some(name))
                    });
                }
            } else {
                return self.handle_actions(cx, actions);
            }
        } else if self.service.projection_job.is_some() || self.service.show_trash {
            return self.handle_actions(cx, actions);
        } else if let Some(index) = self
            .root
            .drop_down(cx, ids!(catalog_picker))
            .selected(actions)
        {
            let Some(entry) = self.service.maps.get(index) else {
                return false;
            };
            if self.service.selected.as_deref() == Some(entry.name.as_str())
                && self.service.preview.is_some()
            {
                return true;
            }
            self.service.selected = Some(entry.name.clone());
            self.load_saved_preview(cx, api);
        } else if clicked(ids!(edit_grid)) {
            let Some(entry) = self
                .service
                .preview
                .as_ref()
                .map(|preview| &preview.detail.entry)
            else {
                return false;
            };
            let Some(grid) = entry.grid.clone() else {
                return false;
            };
            let source = entry.name.clone();
            self.start_saved_action(api, "Loading editable occupancy grid…", move |api| {
                EditDraft::load(api, source, &grid)
                    .map(Box::new)
                    .map(Reply::Editing)
            });
        } else if clicked(ids!(regenerate_grid)) {
            let Some(preview) = self
                .service
                .preview
                .as_ref()
                .filter(|preview| preview.detail.can_regrid())
            else {
                return false;
            };
            let name = preview.detail.entry.name.clone();
            self.start_saved_action(api, "Starting 2D projection…", move |api| {
                service::start_projection(api, &name)
            });
        } else if clicked(ids!(delete_map)) {
            let Some(preview) = self
                .service
                .preview
                .as_ref()
                .filter(|preview| preview.detail.entry.kind == "folder")
            else {
                return false;
            };
            let name = preview.detail.entry.name.clone();
            self.start_saved_action(api, "Moving map to recycle bin…", move |api| {
                service::move_to_trash(api, &name)
            });
        } else {
            return self.handle_actions(cx, actions);
        }
        self.render_saved_catalogue(cx);
        true
    }

    fn receive_saved_reply(&mut self, cx: &mut Cx, api: &Api, result: Result<Reply, String>) {
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                if self.service.projection_job.is_some()
                    && (error.starts_with("Nav connection:")
                        || error.starts_with("Reading Nav response:"))
                {
                    self.service.next_poll = Some(Instant::now() + POLL_INTERVAL);
                }
                self.service.message = error;
                return;
            }
        };
        match reply {
            Reply::Catalogue(maps) => {
                self.service.maps = maps;
                let index = self
                    .service
                    .maps
                    .iter()
                    .position(|map| Some(map.name.as_str()) == self.service.selected.as_deref())
                    .unwrap_or(0);
                let picker = self.root.drop_down(cx, ids!(catalog_picker));
                picker.set_labels(cx, self.catalog_labels());
                picker.set_selected_item(cx, index);
                self.service.selected = self.service.maps.get(index).map(|map| map.name.clone());
                self.load_saved_preview(cx, api);
            }
            Reply::Map(preview) => {
                self.service.message = preview.asset_error.clone();
                self.service.preview = Some(preview);
                self.replace_saved_preview(cx);
            }
            Reply::Trash(trash) => {
                self.service.trash = trash;
                self.service.message = if self.service.trash.is_empty() {
                    "The recycle bin is empty.".into()
                } else {
                    String::new()
                };
                let picker = self.root.drop_down(cx, ids!(trash_picker));
                picker.set_labels(
                    cx,
                    self.service
                        .trash
                        .iter()
                        .map(|row| {
                            format!(
                                "{} · {}",
                                row.name,
                                row.deleted.split('T').next().unwrap_or(&row.deleted)
                            )
                        })
                        .collect(),
                );
                picker.set_selected_item(cx, 0);
            }
            Reply::Changed { selected, message } => {
                if self.service.show_import {
                    self.clear_import_fields(cx);
                }
                self.service.projection = None;
                self.service.editor = None;
                self.service.show_trash = false;
                self.service.show_import = false;
                self.service.selected = selected;
                self.service.preview = None;
                self.replace_saved_preview(cx);
                self.load_catalogue(api);
                self.service.message = message;
            }
            Reply::ProjectionJob(job) => {
                if matches!(job.state.as_str(), "queued" | "running") {
                    self.service.message =
                        format!("2D projection · {}", job.phase.replace('_', " "));
                    self.service.projection_job = Some(job.id);
                    self.service.next_poll = Some(Instant::now() + POLL_INTERVAL);
                } else {
                    self.service.projection_job = None;
                    self.service.message = format!(
                        "2D projection · {}",
                        service::task_error(job.error.as_ref(), &job.state)
                    );
                }
            }
            Reply::Projected(projection) => {
                self.service.projection_job = None;
                self.service.message = match &projection.grid {
                    Ok(_) if projection.info.warnings.is_empty() => "2D projection preview".into(),
                    Ok(_) => format!(
                        "2D projection preview · {}",
                        projection.info.warnings.join(" · ")
                    ),
                    Err(error) => format!("Could not load projection preview · {error}"),
                };
                if let Some(name) = self.service.selected.as_deref() {
                    let base: String = name.chars().take(58).collect();
                    self.root
                        .text_input(cx, ids!(projection_name))
                        .set_text(cx, &format!("{base}-2d"));
                }
                self.service.projection = Some(projection);
                self.replace_saved_preview(cx);
            }
            Reply::Editing(editor) => {
                let base: String = editor.source.chars().take(57).collect();
                self.root
                    .text_input(cx, ids!(edited_map_name))
                    .set_text(cx, &format!("{base}-edited"));
                self.root
                    .drop_down(cx, ids!(edit_brush_size))
                    .set_selected_item(cx, 0);
                self.service.editor = Some(editor);
                self.service.message = "Drag to paint. Select Pan to move the map.".into();
                self.replace_saved_preview(cx);
                self.cloud.suspend(cx);
                self.style_edit_brush(cx, frame::light_mode());
            }
            Reply::Discarded => {
                self.service.projection = None;
                self.service.message = String::new();
                self.replace_saved_preview(cx);
            }
        }
    }

    fn load_catalogue(&mut self, api: &Api) {
        self.start_saved_action(api, "Loading saved maps…", service::catalogue);
    }

    fn clear_import_fields(&self, cx: &mut Cx) {
        for path in [
            ids!(import_name),
            ids!(import_yaml),
            ids!(import_image),
            ids!(import_cloud),
        ] {
            self.root.text_input(cx, path).set_text(cx, "");
        }
    }

    fn load_trash(&mut self, api: &Api) {
        self.start_saved_action(api, "Loading recycle bin…", service::trash);
    }

    fn poll_projection(&mut self, api: &Api) {
        self.service.next_poll = None;
        if let Some(id) = self.service.projection_job.clone() {
            let api = api.clone();
            self.service
                .task
                .spawn(move || service::poll_projection(&api, &id));
        }
    }

    fn load_saved_preview(&mut self, cx: &mut Cx, api: &Api) {
        self.service.preview = None;
        self.replace_saved_preview(cx);
        if let Some(name) = self.service.selected.clone() {
            let pending = format!("Loading {name}…");
            self.start_saved_action(api, &pending, move |api| {
                service::load_preview(api, &name)
                    .map(Box::new)
                    .map(Reply::Map)
            });
        } else {
            self.service.message.clear();
        }
    }

    fn start_saved_action(
        &mut self,
        api: &Api,
        pending: &str,
        action: impl FnOnce(&Api) -> Result<Reply, String> + Send + 'static,
    ) {
        let api = api.clone();
        if self.service.task.spawn(move || action(&api)) {
            self.service.message = pending.to_owned();
        }
    }

    fn replace_saved_preview(&mut self, cx: &mut Cx) {
        let grid = self
            .service
            .editor
            .as_mut()
            .and_then(|editor| editor.preview_if_changed(true))
            .or_else(|| match self.service.projection.as_ref() {
                Some(projection) => projection.grid.as_ref().ok().cloned(),
                None => self
                    .service
                    .preview
                    .as_ref()
                    .and_then(|preview| preview.grid.clone()),
            });
        let points = self
            .service
            .preview
            .as_ref()
            .map(|preview| preview.cloud.clone())
            .unwrap_or_default();
        let map = self.root.dviz_map2_d(cx, ids!(map_preview));
        map.set_scene(
            cx,
            &NavScene {
                grid: grid.clone(),
                ..NavScene::default()
            },
        );
        map.fit(cx);
        self.cloud.show(cx, CloudScene::default());
        self.cloud.show(
            cx,
            CloudScene {
                floor: grid.clone(),
                map: points.clone(),
                ..CloudScene::default()
            },
        );
        self.preview = self.service.preview.as_ref().map(|_| MapPreview {
            generation: 0,
            robot: None,
            grid,
            points,
        });
        self.refresh_details(cx);
    }

    fn render_saved_catalogue(&self, cx: &mut Cx) {
        let live = &self.service;
        let online = live.attachment_id.is_some();
        let busy = live.task.busy();
        let projecting = live.projection_job.is_some();
        let staged = live.projection.is_some();
        let editing = live.editor.is_some();
        let editable = online
            && !busy
            && !projecting
            && !staged
            && !editing
            && !live.show_trash
            && !live.show_import;
        let detail = live.preview.as_ref().map(|preview| &preview.detail);
        let state = if !online {
            OFFLINE_STATUS.to_owned()
        } else if !live.message.is_empty() {
            live.message.clone()
        } else if live.maps.is_empty() {
            "No saved maps.".into()
        } else {
            format!(
                "{} {}",
                live.maps.len(),
                if live.maps.len() == 1 {
                    "saved map"
                } else {
                    "saved maps"
                }
            )
        };
        update_label(cx, &self.root, ids!(catalog_status), &state);
        for (path, visible) in [
            (
                ids!(catalog_picker),
                online
                    && !live.show_trash
                    && !live.show_import
                    && !editing
                    && !live.maps.is_empty(),
            ),
            (ids!(import_map_form), online && live.show_import),
            (ids!(recycle_panel), online && live.show_trash),
            (ids!(trash_picker), !live.trash.is_empty()),
            (ids!(projection_controls), online && staged),
            (ids!(preview_both), !editing),
            (ids!(preview_2d), !editing),
            (ids!(preview_3d), !editing),
            (
                ids!(grid_preview),
                editing || self.mode != PreviewMode::Cloud,
            ),
            (
                ids!(cloud_preview),
                !editing && self.mode != PreviewMode::Grid,
            ),
            (ids!(saved_map_metadata), detail.is_some()),
            (
                ids!(saved_map_issues),
                detail.is_some_and(|map| !map.issues.is_empty()),
            ),
        ] {
            self.root.widget(cx, path).set_visible(cx, visible);
        }
        for (path, enabled) in [
            (
                ids!(refresh_maps),
                online && !busy && !staged && !editing && !live.show_import,
            ),
            (
                ids!(map_trash),
                online && !busy && !projecting && !staged && !editing && !live.show_import,
            ),
            (ids!(import_map), editable),
            (
                ids!(edit_grid),
                editable && detail.is_some_and(|map| map.entry.grid.is_some()),
            ),
            (ids!(cancel_import_map), live.show_import && !busy),
            (ids!(submit_import_map), live.show_import && !busy),
            (
                ids!(restore_map),
                online && !busy && live.show_trash && !live.trash.is_empty(),
            ),
            (
                ids!(regenerate_grid),
                editable && detail.is_some_and(|map| map.can_regrid()),
            ),
            (
                ids!(delete_map),
                editable && detail.is_some_and(|map| map.entry.kind == "folder"),
            ),
            (
                ids!(save_projection),
                !busy
                    && live
                        .projection
                        .as_ref()
                        .is_some_and(|projection| projection.grid.is_ok()),
            ),
            (ids!(discard_projection), !busy && staged),
            (ids!(open_navigation), self.ready_saved_map().is_some()),
        ] {
            self.root.button(cx, path).set_enabled(cx, enabled);
            self.root.widget(cx, path).set_disabled(cx, !enabled);
        }
        self.root
            .widget(cx, ids!(catalog_picker))
            .set_disabled(cx, !editable);
        self.root
            .widget(cx, ids!(trash_picker))
            .set_disabled(cx, busy);
        for path in [
            ids!(import_name),
            ids!(import_yaml),
            ids!(import_image),
            ids!(import_cloud),
            ids!(import_auto_grid),
        ] {
            self.root.widget(cx, path).set_disabled(cx, busy);
        }
        self.root.button(cx, ids!(map_trash)).set_text(
            cx,
            if live.show_trash {
                "Back to saved maps"
            } else {
                "Recycle bin"
            },
        );
        if online {
            update_label(cx, &self.root, ids!(current_map_title), "Selected map");
            update_label(
                cx,
                &self.root,
                ids!(map_source),
                live.selected.as_deref().unwrap_or("Select a saved map"),
            );
        } else {
            update_label(
                cx,
                &self.root,
                ids!(current_map_title),
                "Current navigation map",
            );
        }
        if let Some(map) = detail {
            let entry = &map.entry;
            let mut metadata = Vec::new();
            for value in [
                Some(entry.created.as_str()),
                entry.source.as_deref(),
                entry.algorithm.as_deref(),
                entry.bag.as_deref(),
                entry.preset.as_deref(),
                map.frame.as_deref(),
            ] {
                if let Some(value) = value.filter(|value| !value.is_empty()) {
                    metadata.push(value.to_owned());
                }
            }
            metadata.push(format!("{} files", map.files.len()));
            if let Some(bytes) = map.total_size {
                metadata.push(format!("{:.1} MB", bytes as f64 / 1_000_000.0));
            }
            metadata.extend(map.location.iter().cloned());
            update_label(
                cx,
                &self.root,
                ids!(saved_map_metadata),
                &metadata.join(" · "),
            );
            let issues: Vec<_> = map.issues.iter().map(|issue| issue.label()).collect();
            update_label(cx, &self.root, ids!(saved_map_issues), &issues.join(" · "));
            if let Some(total) = entry.points {
                let count = live
                    .preview
                    .as_ref()
                    .map_or(0, |preview| preview.cloud.len());
                let points = if total == 1 {
                    "cloud point"
                } else {
                    "cloud points"
                };
                let text = if count == 0 {
                    format!("{total} {points} · Preview unavailable")
                } else if usize::try_from(total).ok() == Some(count) {
                    format!("{total} {points}")
                } else {
                    format!("{total} {points} · {count} shown")
                };
                update_label(cx, &self.root, ids!(map_cloud_points), &text);
            }
        }
        self.render_edit_controls(cx);
        self.root.redraw(cx);
    }
}

impl MapsPage {
    pub(super) fn style_edit_brush(&self, cx: &mut Cx, light: f64) {
        let brush = self.service.editor.as_ref().and_then(|draft| draft.brush);
        for (path, mode) in BRUSHES {
            frame::sync_nav_button(cx, &self.root.widget(cx, path), brush == mode, light);
        }
    }

    pub(super) fn clear_edit_stroke(&mut self, cx: &Cx) {
        if let Some(draft) = self.service.editor.as_mut() {
            draft.previous = None;
        }
        if let Some(mut surface) = self
            .root
            .widget(cx, ids!(grid_brush_surface))
            .borrow_mut::<GridBrushSurface>()
        {
            surface.reset_stroke();
        }
    }

    fn edit_actions(&mut self, cx: &mut Cx, actions: &Actions, api: &Api) -> bool {
        if self.service.task.busy() {
            return false;
        }
        let root = &self.root;
        if root.button(cx, ids!(discard_grid_edit)).clicked(actions) {
            self.clear_edit_stroke(cx);
            self.service.editor = None;
            self.service.message.clear();
            self.replace_saved_preview(cx);
            self.render_saved_catalogue(cx);
        } else if root.button(cx, ids!(save_grid_edit)).clicked(actions) {
            let name = root.text_input(cx, ids!(edited_map_name)).text();
            let Some(draft) = self.service.editor.as_ref() else {
                return false;
            };
            match draft.save_request(name.trim()) {
                Ok(request) => {
                    self.clear_edit_stroke(cx);
                    self.start_saved_action(api, "Saving edited map…", move |api| {
                        let name = request.publish(api)?;
                        Ok(Reply::Changed {
                            message: format!("Saved {name}"),
                            selected: Some(name),
                        })
                    });
                }
                Err(error) => self.service.message = error,
            }
            self.render_saved_catalogue(cx);
        } else if root.button(cx, ids!(grid_fit)).clicked(actions) {
            self.root.dviz_map2_d(cx, ids!(map_preview)).fit(cx);
        } else if let Some((_, mode)) = BRUSHES
            .iter()
            .find(|(path, _)| root.button(cx, path).clicked(actions))
        {
            self.clear_edit_stroke(cx);
            if let Some(draft) = self.service.editor.as_mut() {
                draft.brush = *mode;
            }
            self.update_edit_preview(cx, true);
            self.style_edit_brush(cx, frame::light_mode());
            self.render_edit_controls(cx);
        } else {
            let surface = root.widget(cx, ids!(grid_brush_surface));
            let action = actions
                .find_widget_action(surface.widget_uid())
                .map_or(BrushAction::None, |action| action.cast());
            if matches!(action, BrushAction::None) {
                return false;
            }
            self.paint_edit(cx, action);
        }
        true
    }

    fn paint_edit(&mut self, cx: &mut Cx, action: BrushAction) {
        let (position, starts, ends) = match action {
            BrushAction::None => return,
            BrushAction::Start(at) => (Some(at), true, false),
            BrushAction::Move(at) => (Some(at), false, false),
            BrushAction::End(at) => (at, false, true),
        };
        let Some(draft) = self.service.editor.as_mut() else {
            return;
        };
        let Some(brush) = draft.brush else { return };
        let preview = self.root.dviz_map2_d(cx, ids!(map_preview));
        let origin = preview.area().rect(cx).pos;
        let view = preview.view();
        let cell = position
            .and_then(|at| draft.cell_at(view.screen_to_world([at.x - origin.x, at.y - origin.y])));
        let size = self
            .root
            .drop_down(cx, ids!(edit_brush_size))
            .selected_item();
        let radius = [0, 1, 2, 4].get(size).copied().unwrap_or_default();
        if starts {
            draft.previous = None;
        }
        if let Some(cell) = cell {
            draft.paint(draft.previous.unwrap_or(cell), cell, brush, radius);
        }
        draft.previous = if ends { None } else { cell };
        self.update_edit_preview(cx, starts || ends);
        self.render_edit_controls(cx);
    }

    fn update_edit_preview(&mut self, cx: &mut Cx, force: bool) {
        if let Some(grid) = self
            .service
            .editor
            .as_mut()
            .and_then(|editor| editor.preview_if_changed(force))
        {
            self.root.dviz_map2_d(cx, ids!(map_preview)).set_scene(
                cx,
                &NavScene {
                    grid: Some(grid),
                    ..NavScene::default()
                },
            );
        }
    }

    fn render_edit_controls(&self, cx: &mut Cx) {
        let draft = self.service.editor.as_ref();
        let busy = self.service.task.busy();
        let changed = draft.map_or(0, |draft| draft.changed());
        let brush_enabled = draft.is_some_and(|draft| draft.brush.is_some()) && !busy;
        self.root
            .widget(cx, ids!(edit_controls))
            .set_visible(cx, draft.is_some());
        self.root
            .widget(cx, ids!(grid_brush_surface))
            .set_visible(cx, brush_enabled);
        for path in [ids!(edited_map_name), ids!(edit_brush_size)] {
            self.root.widget(cx, path).set_disabled(cx, busy);
        }
        let edit_buttons: [(&[LiveId], bool); 2] = [
            (ids!(save_grid_edit), changed > 0 && !busy),
            (ids!(discard_grid_edit), !busy),
        ];
        for (path, enabled) in edit_buttons
            .into_iter()
            .chain(BRUSHES.map(|(path, _)| (path, !busy)))
        {
            self.root.button(cx, path).set_enabled(cx, enabled);
            self.root.widget(cx, path).set_disabled(cx, !enabled);
        }
        if draft.is_some() {
            let count = if changed == 1 {
                "1 changed cell".to_owned()
            } else {
                format!("{changed} changed cells")
            };
            update_label(cx, &self.root, ids!(edit_cell_count), &count);
        }
    }
}
